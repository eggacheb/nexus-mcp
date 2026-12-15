//! MCP 会话注册表：SQLite `history.db` 持久化恢复、30 分钟内存空闲回收、已鉴权连接池无感自愈、
//! 子代理历史留存与父会话自动锚定、网页对话元数据（含 Gemini `c_<hex>` 自动直达链接合成）与 SSE 广播。

mod lifecycle;
mod persistence;
pub mod web_meta;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::broadcast;

use crate::history_db::{HistoryDb, PersistedSessionRow};
use crate::oauth::now_ms;

use self::persistence::load_persisted_json;
pub use web_meta::{
    MAX_AGENT_ROLE_CHARS, MAX_PARENT_SID_CHARS, MAX_WEB_CHAT_ID_CHARS, MAX_WEB_TITLE_CHARS,
    MAX_WEB_URL_CHARS, SessionWebMeta, WebSessionPatch, detect_provider_and_chat_id,
    extract_gemini_chat_hex, extract_rpc_meta_web_patch, merge_web_session_meta,
    sanitize_persisted_web_url,
};

pub(super) const IDLE_SESSION_MS: u64 = 30 * 60 * 1000;
const DEFAULT_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1000;
pub(super) const RECENT_ACTIVE_MS: u64 = 5 * 60 * 1000;
pub(super) const MAX_PERSISTED_SESSIONS: usize = 800;
pub(super) const SESSION_TOUCH_PERSIST_MS: u64 = 30_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub session_id: String,
    pub active: bool,
    pub created_at: u64,
    pub last_seen: u64,
    #[serde(default)]
    pub tool_call_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_name: Option<String>,
    #[serde(flatten)]
    pub meta: SessionWebMeta,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PersistedSessionRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) created_at: Option<u64>,
    pub(super) last_seen: u64,
    #[serde(default = "default_status_dormant")]
    pub(super) status: String,
    #[serde(default = "default_true")]
    pub(super) resumable: bool,
    #[serde(default)]
    pub(super) tool_call_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) target_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) client_name: Option<String>,
    #[serde(flatten)]
    pub(super) meta: SessionWebMeta,
}

fn default_status_dormant() -> String {
    "dormant".to_string()
}

fn default_true() -> bool {
    true
}

pub(super) struct ActiveSession {
    pub(super) created_at: u64,
    pub(super) last_seen: u64,
    pub(super) tool_call_count: u64,
    pub(super) target_id: Option<String>,
    pub(super) client_name: Option<String>,
    pub(super) meta: SessionWebMeta,
    pub(super) sse_tx: broadcast::Sender<String>,
}

pub(super) struct RegistryInner {
    pub(super) ttl_ms: u64,
    pub(super) active: HashMap<String, ActiveSession>,
    pub(super) persisted: HashMap<String, PersistedSessionRecord>,
    pub(super) last_persisted_at: HashMap<String, u64>,
    pub(super) resumed_logged: HashSet<String>,
}

pub struct SessionRegistry {
    pub(super) booted_at_ms: u64,
    pub(super) store_path: Option<PathBuf>,
    pub(super) history_db: Option<Arc<HistoryDb>>,
    pub(super) inner: Mutex<RegistryInner>,
}

pub fn generate_uuid_v4() -> String {
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

fn retention_days_to_ttl_ms(days: u32) -> u64 {
    if days == 0 {
        365 * 24 * 60 * 60 * 1000
    } else {
        (days as u64).saturating_mul(24 * 60 * 60 * 1000)
    }
}

pub(super) fn has_meaningful_identity(
    meta: &SessionWebMeta,
    target_id: &Option<String>,
    tool_calls: u64,
) -> bool {
    tool_calls > 0
        || target_id.is_some()
        || meta.is_subagent == Some(true)
        || meta.agent_role.is_some()
        || meta.web_url.is_some()
        || meta.web_chat_id.is_some()
        || meta.web_title.is_some()
}

fn is_valid_session_token(sid: &str) -> bool {
    let len = sid.len();
    (8..=128).contains(&len)
        && sid
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'/' | b'\\' | b'?' | b'#'))
}

impl SessionRegistry {
    pub fn new(store_path: PathBuf) -> Self {
        let now = now_ms();
        let persisted = load_persisted_json(&store_path, now, DEFAULT_TTL_MS);
        let last_persisted_at = persisted
            .iter()
            .map(|(k, v)| (k.clone(), v.last_seen))
            .collect();
        Self {
            booted_at_ms: now,
            store_path: Some(store_path),
            history_db: None,
            inner: Mutex::new(RegistryInner {
                ttl_ms: DEFAULT_TTL_MS,
                active: HashMap::new(),
                persisted,
                last_persisted_at,
                resumed_logged: HashSet::new(),
            }),
        }
    }

    pub fn with_history(
        history_db: Arc<HistoryDb>,
        seed_rows: &[PersistedSessionRow],
        retention_days: u32,
    ) -> Self {
        let now = now_ms();
        let ttl_ms = retention_days_to_ttl_ms(retention_days);
        let mut persisted = HashMap::with_capacity(seed_rows.len());
        let mut last_persisted_at = HashMap::with_capacity(seed_rows.len());
        for row in seed_rows {
            if now.saturating_sub(row.last_seen) > ttl_ms {
                continue;
            }
            last_persisted_at.insert(row.session_id.clone(), row.last_seen);
            persisted.insert(
                row.session_id.clone(),
                PersistedSessionRecord {
                    created_at: Some(row.created_at),
                    last_seen: row.last_seen,
                    status: row.status.clone(),
                    resumable: row.resumable,
                    tool_call_count: row.tool_call_count,
                    target_id: row.target_id.clone(),
                    client_name: row.client_name.clone(),
                    meta: row.meta.clone(),
                },
            );
        }
        Self {
            booted_at_ms: now,
            store_path: None,
            history_db: Some(history_db),
            inner: Mutex::new(RegistryInner {
                ttl_ms,
                active: HashMap::new(),
                persisted,
                last_persisted_at,
                resumed_logged: HashSet::new(),
            }),
        }
    }

    pub fn set_retention_days(&self, days: u32) {
        if let Ok(mut g) = self.inner.lock() {
            g.ttl_ms = retention_days_to_ttl_ms(days);
        }
    }

    pub fn open_session(&self, client_name: Option<String>) -> String {
        let sid = generate_uuid_v4();
        let now = now_ms();
        let (sse_tx, _) = broadcast::channel(32);
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let clean_client = client_name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let mut initial_meta = SessionWebMeta::default();
        if let Some(ref cname) = clean_client {
            let lower = cname.to_ascii_lowercase();
            if lower.contains("subagent") || lower.contains("sub-agent") {
                initial_meta.is_subagent = Some(true);
            }
        }
        if initial_meta.is_subagent == Some(true) {
            Self::auto_crystallize_parent_locked(&guard, &sid, &None, &mut initial_meta);
        }
        guard.active.insert(
            sid.clone(),
            ActiveSession {
                created_at: now,
                last_seen: now,
                tool_call_count: 0,
                target_id: None,
                client_name: clean_client.clone(),
                meta: initial_meta.clone(),
                sse_tx,
            },
        );
        let rec = PersistedSessionRecord {
            created_at: Some(now),
            last_seen: now,
            status: "active".to_string(),
            resumable: true,
            tool_call_count: 0,
            target_id: None,
            client_name: clean_client,
            meta: initial_meta,
        };
        guard.persisted.insert(sid.clone(), rec.clone());
        self.sync_single_record_locked(&mut guard, &sid, &rec, true);
        sid
    }

    pub fn rehydrate_authenticated_session(&self, sid: &str) -> bool {
        let trimmed = sid.trim();
        if !is_valid_session_token(trimmed) {
            return false;
        }
        let now = now_ms();
        let Ok(mut guard) = self.inner.lock() else {
            return false;
        };
        if let Some(act) = guard.active.get_mut(trimmed) {
            act.last_seen = now;
            return true;
        }
        let (created_at, tool_calls, target_id, client_name, meta) =
            if let Some(existing) = guard.persisted.get(trimmed) {
                (
                    existing.created_at.unwrap_or(now),
                    existing.tool_call_count,
                    existing.target_id.clone(),
                    existing.client_name.clone(),
                    existing.meta.clone(),
                )
            } else {
                (
                    now,
                    0,
                    None,
                    Some("Gemini".to_string()),
                    SessionWebMeta::default(),
                )
            };
        let (sse_tx, _) = broadcast::channel(32);
        guard.active.insert(
            trimmed.to_string(),
            ActiveSession {
                created_at,
                last_seen: now,
                tool_call_count: tool_calls,
                target_id: target_id.clone(),
                client_name: client_name.clone(),
                meta: meta.clone(),
                sse_tx,
            },
        );
        let rec = PersistedSessionRecord {
            created_at: Some(created_at),
            last_seen: now,
            status: "active".to_string(),
            resumable: true,
            tool_call_count: tool_calls,
            target_id,
            client_name,
            meta,
        };
        guard.persisted.insert(trimmed.to_string(), rec.clone());
        self.sync_single_record_locked(&mut guard, trimmed, &rec, true);
        true
    }

    pub fn active_count(&self) -> usize {
        self.inner.lock().map(|g| g.active.len()).unwrap_or(0)
    }

    pub fn increment_tool_calls(&self, sid: &str) {
        let trimmed = sid.trim();
        if trimmed.is_empty() {
            return;
        }
        let now = now_ms();
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        let mut updated_rec: Option<PersistedSessionRecord> = None;
        if let Some(act) = guard.active.get_mut(trimmed) {
            act.tool_call_count = act.tool_call_count.saturating_add(1);
            act.last_seen = now;
            let rec = PersistedSessionRecord {
                created_at: Some(act.created_at),
                last_seen: now,
                status: "active".to_string(),
                resumable: true,
                tool_call_count: act.tool_call_count,
                target_id: act.target_id.clone(),
                client_name: act.client_name.clone(),
                meta: act.meta.clone(),
            };
            guard.persisted.insert(trimmed.to_string(), rec.clone());
            updated_rec = Some(rec);
        } else if let Some(rec) = guard.persisted.get_mut(trimmed) {
            rec.tool_call_count = rec.tool_call_count.saturating_add(1);
            rec.last_seen = now;
            updated_rec = Some(rec.clone());
        }
        if let Some(rec) = updated_rec {
            let force = rec.tool_call_count == 1;
            self.sync_single_record_locked(&mut guard, trimmed, &rec, force);
        }
    }

    pub fn check_and_touch_session(&self, sid: &str) -> Option<(bool, bool)> {
        let now = now_ms();
        let mut guard = self.inner.lock().ok()?;
        let ttl_ms = guard.ttl_ms;
        if let Some(act) = guard.active.get_mut(sid) {
            act.last_seen = now;
            let rec = PersistedSessionRecord {
                created_at: Some(act.created_at),
                last_seen: now,
                status: "active".to_string(),
                resumable: true,
                tool_call_count: act.tool_call_count,
                target_id: act.target_id.clone(),
                client_name: act.client_name.clone(),
                meta: act.meta.clone(),
            };
            guard.persisted.insert(sid.to_string(), rec.clone());
            self.sync_single_record_locked(&mut guard, sid, &rec, false);
            return Some((true, false));
        }

        if let Some(rec) = guard.persisted.get_mut(sid) {
            if !rec.resumable || now.saturating_sub(rec.last_seen) > ttl_ms {
                if now.saturating_sub(rec.last_seen) > ttl_ms {
                    guard.persisted.remove(sid);
                    guard.last_persisted_at.remove(sid);
                    guard.resumed_logged.remove(sid);
                    self.delete_single_record_locked(&mut guard, sid);
                }
                return None;
            }
            rec.last_seen = now;
            let cloned = rec.clone();
            let first_resume = guard.resumed_logged.insert(sid.to_string());
            self.sync_single_record_locked(&mut guard, sid, &cloned, first_resume);
            return Some((false, first_resume));
        }

        None
    }

    pub fn subscribe_sse(&self, sid: &str) -> Result<broadcast::Receiver<String>, bool> {
        let now = now_ms();
        let mut guard = self.inner.lock().map_err(|_| false)?;
        let ttl_ms = guard.ttl_ms;
        if let Some(act) = guard.active.get_mut(sid) {
            act.last_seen = now;
            return Ok(act.sse_tx.subscribe());
        }
        let has_persisted = guard
            .persisted
            .get(sid)
            .is_some_and(|r| r.resumable && now.saturating_sub(r.last_seen) <= ttl_ms);
        Err(has_persisted)
    }

    pub fn notify_tools_list_changed(&self) {
        let Ok(guard) = self.inner.lock() else {
            return;
        };
        let msg = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/tools/list_changed"
        }))
        .unwrap_or_default();
        for act in guard.active.values() {
            let _ = act.sse_tx.send(msg.clone());
        }
    }

    pub fn get_session_target(&self, sid: &str) -> Option<String> {
        let now = now_ms();
        let guard = self.inner.lock().ok()?;
        if let Some(act) = guard.active.get(sid) {
            return act.target_id.clone();
        }
        guard
            .persisted
            .get(sid)
            .filter(|r| now.saturating_sub(r.last_seen) <= guard.ttl_ms)
            .and_then(|r| r.target_id.clone())
    }

    pub fn set_session_target(&self, sid: &str, target_id: Option<String>) -> bool {
        let trimmed = sid.trim();
        if trimmed.is_empty() {
            return false;
        }
        let now = now_ms();
        let Ok(mut guard) = self.inner.lock() else {
            return false;
        };
        let norm_target = target_id.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        let ttl_ms = guard.ttl_ms;
        let has_active = guard.active.contains_key(trimmed);
        let has_persisted = guard
            .persisted
            .get(trimmed)
            .is_some_and(|r| now.saturating_sub(r.last_seen) <= ttl_ms);
        if !has_active && !has_persisted {
            return false;
        }

        let (
            mut created_at,
            mut last_seen,
            mut status,
            mut resumable,
            mut tool_calls,
            mut client_name,
            mut meta,
        ) = (
            now,
            now,
            "dormant".to_string(),
            true,
            0u64,
            None,
            SessionWebMeta::default(),
        );

        if let Some(act) = guard.active.get_mut(trimmed) {
            act.target_id = norm_target.clone();
            created_at = act.created_at;
            last_seen = act.last_seen;
            status = "active".to_string();
            tool_calls = act.tool_call_count;
            client_name = act.client_name.clone();
            meta = act.meta.clone();
        } else if let Some(rec) = guard.persisted.get(trimmed) {
            created_at = rec.created_at.unwrap_or(rec.last_seen);
            last_seen = rec.last_seen;
            status = rec.status.clone();
            resumable = rec.resumable;
            tool_calls = rec.tool_call_count;
            client_name = rec.client_name.clone();
            meta = rec.meta.clone();
        }

        if meta.is_subagent == Some(true) || meta.agent_role.is_some() {
            Self::auto_crystallize_parent_locked(&guard, trimmed, &norm_target, &mut meta);
            if let Some(act) = guard.active.get_mut(trimmed) {
                act.meta = meta.clone();
            }
        }

        let rec = PersistedSessionRecord {
            created_at: Some(created_at),
            last_seen,
            status,
            resumable,
            tool_call_count: tool_calls,
            target_id: norm_target,
            client_name,
            meta,
        };
        guard.persisted.insert(trimmed.to_string(), rec.clone());
        self.sync_single_record_locked(&mut guard, trimmed, &rec, true);
        true
    }

    pub fn get_session_meta(&self, sid: &str) -> Option<SessionWebMeta> {
        let now = now_ms();
        let guard = self.inner.lock().ok()?;
        if let Some(act) = guard.active.get(sid) {
            return Some(act.meta.clone());
        }
        guard
            .persisted
            .get(sid)
            .filter(|r| now.saturating_sub(r.last_seen) <= guard.ttl_ms)
            .map(|r| r.meta.clone())
    }

    pub fn set_session_meta(
        &self,
        sid: &str,
        patch: Option<&WebSessionPatch>,
    ) -> Result<bool, String> {
        let trimmed = sid.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        let now = now_ms();
        let mut guard = self.inner.lock().map_err(|_| "会话锁异常".to_string())?;
        let ttl_ms = guard.ttl_ms;
        let has_active = guard.active.contains_key(trimmed);
        let has_persisted = guard
            .persisted
            .get(trimmed)
            .is_some_and(|r| now.saturating_sub(r.last_seen) <= ttl_ms);
        if !has_active && !has_persisted {
            return Ok(false);
        }

        let (current_meta, target_id) = if let Some(act) = guard.active.get(trimmed) {
            (act.meta.clone(), act.target_id.clone())
        } else if let Some(rec) = guard.persisted.get(trimmed) {
            (rec.meta.clone(), rec.target_id.clone())
        } else {
            (SessionWebMeta::default(), None)
        };

        let mut next_meta = merge_web_session_meta(&current_meta, patch)?;
        if patch.is_some()
            && (next_meta.is_subagent == Some(true) || next_meta.agent_role.is_some())
        {
            Self::auto_crystallize_parent_locked(&guard, trimmed, &target_id, &mut next_meta);
        }

        let (
            mut created_at,
            mut last_seen,
            mut status,
            mut resumable,
            mut tool_calls,
            mut client_name,
        ) = (now, now, "dormant".to_string(), true, 0u64, None);

        if let Some(act) = guard.active.get_mut(trimmed) {
            act.meta = next_meta.clone();
            created_at = act.created_at;
            last_seen = act.last_seen;
            status = "active".to_string();
            tool_calls = act.tool_call_count;
            client_name = act.client_name.clone();
        } else if let Some(rec) = guard.persisted.get(trimmed) {
            created_at = rec.created_at.unwrap_or(rec.last_seen);
            last_seen = rec.last_seen;
            status = rec.status.clone();
            resumable = rec.resumable;
            tool_calls = rec.tool_call_count;
            client_name = rec.client_name.clone();
        }

        let rec = PersistedSessionRecord {
            created_at: Some(created_at),
            last_seen,
            status,
            resumable,
            tool_call_count: tool_calls,
            target_id,
            client_name,
            meta: next_meta,
        };
        guard.persisted.insert(trimmed.to_string(), rec.clone());
        self.sync_single_record_locked(&mut guard, trimmed, &rec, true);
        Ok(true)
    }
}
