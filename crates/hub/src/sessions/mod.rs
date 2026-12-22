//! MCP 会话注册表：SQLite `history.db` 持久化恢复、30 分钟内存空闲回收、已鉴权连接池无感自愈、
//! 簇级真归档/恢复/置顶、子代理历史留存与父会话自动锚定、网页对话元数据与 SSE 广播。

mod archive;
mod lifecycle;
mod persistence;
pub mod web_meta;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::broadcast;

use crate::history_db::{HistoryDb, PersistedSessionRow};
use crate::oauth::now_ms;

use self::persistence::load_persisted_json;
use self::web_meta::GEMINI_APP_PREFIX;
pub use web_meta::{
    ExplicitParentAnchor, MAX_AGENT_ROLE_CHARS, MAX_PARENT_SID_CHARS, MAX_WEB_CHAT_ID_CHARS,
    MAX_WEB_TITLE_CHARS, MAX_WEB_URL_CHARS, ParsedFileTransferTargets, ParsedTargetHandle,
    SessionWebMeta, SubagentTargetScope, WebSessionPatch, detect_provider_and_chat_id,
    extract_gemini_chat_hex, extract_rpc_meta_web_patch, merge_web_session_meta,
    parse_file_transfer_target_handles, parse_optional_target_arg, sanitize_persisted_web_url,
    synthesize_auto_web_title,
};

pub(super) const IDLE_SESSION_MS: u64 = 30 * 60 * 1000;
const DEFAULT_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1000;
pub(crate) const RECENT_ACTIVE_MS: u64 = 5 * 60 * 1000;
pub(super) const MAX_ACTIVE_SESSIONS: usize = 256;
pub(super) const MAX_PERSISTED_SESSIONS: usize = 800;
pub(super) const SESSION_TOUCH_PERSIST_MS: u64 = 30_000;
pub(super) const CONTROL_FLUSH_TIMEOUT: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, Copy)]
pub enum ScopedTargetUpdate<'a> {
    /// 普通工具调用：仅当会话当前未绑定（`target_id.is_none() && !default_target_bound`）时写入非 `default` 的 `<base_target>`。
    BindIfUnbound(Option<&'a str>),
    /// `target_bind` 显式绑定命名工作目标。
    ForceBindNamed(&'a str),
    /// `target_bind` 显式绑定保留目标 `"default"`。
    ForceBindDefault,
}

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
    #[serde(default)]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<u64>,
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
    #[serde(default)]
    pub(super) pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) archived_at: Option<u64>,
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
    pub(super) pinned: bool,
    pub(super) target_id: Option<String>,
    pub(super) default_target_bound: bool,
    pub(super) client_name: Option<String>,
    pub(super) meta: SessionWebMeta,
    pub(super) sse_tx: broadcast::Sender<String>,
}

pub(super) struct RegistryInner {
    pub(super) ttl_ms: u64,
    pub(super) active: HashMap<String, ActiveSession>,
    pub(super) persisted: HashMap<String, PersistedSessionRecord>,
    pub(super) last_persisted_at: HashMap<String, u64>,
    pub(super) restored_at: HashMap<String, u64>,
    pub(super) resumed_logged: HashSet<String>,
    pub(super) target_binding_gen: HashMap<String, u64>,
}

impl RegistryInner {
    pub(super) fn effective_retention_ts(&self, sid: &str, last_seen: u64) -> u64 {
        self.restored_at
            .get(sid)
            .copied()
            .map_or(last_seen, |r_ts| last_seen.max(r_ts))
    }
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
        3650 * 24 * 60 * 60 * 1000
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

pub(super) fn is_valid_session_token(sid: &str) -> bool {
    let len = sid.len();
    (8..=128).contains(&len)
        && sid
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'/' | b'\\' | b'?' | b'#'))
}

impl SessionRegistry {
    pub(super) fn lock_inner(&self) -> MutexGuard<'_, RegistryInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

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
                restored_at: HashMap::new(),
                resumed_logged: HashSet::new(),
                target_binding_gen: HashMap::new(),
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
            if row.status == "archived" {
                continue;
            }
            if !row.pinned && now.saturating_sub(row.last_seen) > ttl_ms {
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
                    pinned: row.pinned,
                    archived_at: row.archived_at,
                    target_id: row.target_id.clone(),
                    client_name: row.client_name.clone(),
                    meta: row.meta.clone(),
                },
            );
        }
        if persisted.len() > MAX_PERSISTED_SESSIONS {
            let mut entries: Vec<(String, PersistedSessionRecord)> = persisted.drain().collect();
            entries.sort_by(|a, b| {
                b.1.pinned
                    .cmp(&a.1.pinned)
                    .then_with(|| b.1.last_seen.cmp(&a.1.last_seen))
            });
            for (sid, rec) in entries.into_iter().take(MAX_PERSISTED_SESSIONS) {
                persisted.insert(sid, rec);
            }
            last_persisted_at.retain(|k, _| persisted.contains_key(k));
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
                restored_at: HashMap::new(),
                resumed_logged: HashSet::new(),
                target_binding_gen: HashMap::new(),
            }),
        }
    }

    pub fn set_retention_days(&self, days: u32) {
        let mut g = self.lock_inner();
        g.ttl_ms = retention_days_to_ttl_ms(days);
    }

    pub fn open_session(&self, client_name: Option<String>) -> String {
        let sid = generate_uuid_v4();
        let now = now_ms();
        let (sse_tx, _) = broadcast::channel(32);
        let mut guard = self.lock_inner();
        let clean_client = client_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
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
                pinned: false,
                target_id: None,
                default_target_bound: false,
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
            pinned: false,
            archived_at: None,
            target_id: None,
            client_name: clean_client,
            meta: initial_meta,
        };
        guard.persisted.insert(sid.clone(), rec.clone());
        self.enforce_active_bound_locked(&mut guard, Some(&sid));
        self.enforce_persisted_bound_locked(&mut guard, Some(&sid));
        self.sync_single_record_locked(&mut guard, &sid, &rec, true);
        sid
    }

    pub fn active_count(&self) -> usize {
        self.lock_inner().active.len()
    }

    pub fn increment_tool_calls(&self, sid: &str) {
        let trimmed = sid.trim();
        if trimmed.is_empty() {
            return;
        }
        let now = now_ms();
        let mut guard = self.lock_inner();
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
                pinned: act.pinned,
                archived_at: None,
                target_id: act.target_id.clone(),
                client_name: act.client_name.clone(),
                meta: act.meta.clone(),
            };
            guard.persisted.insert(trimmed.to_string(), rec.clone());
            updated_rec = Some(rec);
        } else if let Some(rec) = guard.persisted.get_mut(trimmed)
            && rec.status != "archived"
        {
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
        let mut guard = self.lock_inner();
        let ttl_ms = guard.ttl_ms;
        if let Some(act) = guard.active.get_mut(sid) {
            act.last_seen = now;
            let rec = PersistedSessionRecord {
                created_at: Some(act.created_at),
                last_seen: now,
                status: "active".to_string(),
                resumable: true,
                tool_call_count: act.tool_call_count,
                pinned: act.pinned,
                archived_at: None,
                target_id: act.target_id.clone(),
                client_name: act.client_name.clone(),
                meta: act.meta.clone(),
            };
            guard.persisted.insert(sid.to_string(), rec.clone());
            self.sync_single_record_locked(&mut guard, sid, &rec, false);
            return Some((true, false));
        }

        let restored_ts = guard.restored_at.get(sid).copied().unwrap_or(0);
        if let Some(rec) = guard.persisted.get_mut(sid) {
            if rec.status == "archived" {
                return None;
            }
            let eff_seen = rec.last_seen.max(restored_ts);
            let expired = !rec.pinned && now.saturating_sub(eff_seen) > ttl_ms;
            if !rec.resumable || expired {
                if expired {
                    guard.persisted.remove(sid);
                    guard.last_persisted_at.remove(sid);
                    guard.restored_at.remove(sid);
                    guard.resumed_logged.remove(sid);
                    guard.target_binding_gen.remove(sid);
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
        let mut guard = self.lock_inner();
        let ttl_ms = guard.ttl_ms;
        if let Some(act) = guard.active.get_mut(sid) {
            act.last_seen = now;
            return Ok(act.sse_tx.subscribe());
        }
        let has_persisted = guard.persisted.get(sid).is_some_and(|r| {
            let eff_seen = guard.effective_retention_ts(sid, r.last_seen);
            r.status != "archived"
                && r.resumable
                && (r.pinned || now.saturating_sub(eff_seen) <= ttl_ms)
        });
        Err(has_persisted)
    }

    pub fn notify_tools_list_changed(&self) {
        let guard = self.lock_inner();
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
        let guard = self.lock_inner();
        if let Some(act) = guard.active.get(sid) {
            return act.target_id.clone();
        }
        guard
            .persisted
            .get(sid)
            .filter(|r| {
                r.status != "archived"
                    && (r.pinned
                        || now.saturating_sub(guard.effective_retention_ts(sid, r.last_seen))
                            <= guard.ttl_ms)
            })
            .and_then(|r| r.target_id.clone())
    }

    pub fn set_session_target(&self, sid: &str, target_id: Option<String>) -> bool {
        self.set_session_target_inner(sid, target_id, false, None)
    }

    pub fn is_session_default_target_bound(&self, sid: &str) -> bool {
        let trimmed = sid.trim();
        if trimmed.is_empty() {
            return false;
        }
        let guard = self.lock_inner();
        guard
            .active
            .get(trimmed)
            .is_some_and(|act| act.default_target_bound)
    }

    pub fn bind_session_default_target(&self, sid: &str) -> bool {
        self.set_session_target_inner(sid, None, true, None)
    }

    pub fn get_session_target_binding_gen(&self, sid: &str) -> u64 {
        let trimmed = sid.trim();
        if trimmed.is_empty() {
            return 0;
        }
        let guard = self.lock_inner();
        guard.target_binding_gen.get(trimmed).copied().unwrap_or(0)
    }

    /// 原子 CAS 自动回写未绑定 HTTP 会话的工作目标归属：
    /// 仅当 `target_id.is_none()`、`!default_target_bound` 且 `binding_gen == expected_gen` 时写入并落盘，避免 TOCTOU 覆盖显式 `target_bind` 或 `clear: true`。
    pub fn set_session_target_if_unbound(
        &self,
        sid: &str,
        expected_gen: u64,
        target_id: &str,
    ) -> bool {
        let norm_target = target_id.trim();
        if norm_target.is_empty() || crate::config::is_reserved_default_target_id(norm_target) {
            return false;
        }
        self.set_session_target_inner(sid, Some(norm_target.to_string()), false, Some(expected_gen))
    }

    fn set_session_target_inner(
        &self,
        sid: &str,
        target_id: Option<String>,
        default_target_bound: bool,
        cas_expected_gen: Option<u64>,
    ) -> bool {
        let trimmed = sid.trim();
        if trimmed.is_empty() {
            return false;
        }
        let now = now_ms();
        let mut guard = self.lock_inner();
        let cur_gen = guard.target_binding_gen.get(trimmed).copied().unwrap_or(0);
        if let Some(expected_gen) = cas_expected_gen
            && cur_gen != expected_gen
        {
            return false;
        }
        let only_if_unbound = cas_expected_gen.is_some();
        let norm_target = target_id
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let ttl_ms = guard.ttl_ms;

        let mut rec = if let Some(act) = guard.active.get_mut(trimmed) {
            if only_if_unbound && (act.target_id.is_some() || act.default_target_bound) {
                return false;
            }
            act.target_id = norm_target.clone();
            act.default_target_bound = default_target_bound;
            PersistedSessionRecord {
                created_at: Some(act.created_at),
                last_seen: act.last_seen,
                status: "active".to_string(),
                resumable: true,
                tool_call_count: act.tool_call_count,
                pinned: act.pinned,
                archived_at: None,
                target_id: norm_target.clone(),
                client_name: act.client_name.clone(),
                meta: act.meta.clone(),
            }
        } else if let Some(existing) = guard.persisted.get(trimmed) {
            let eff_seen = guard.effective_retention_ts(trimmed, existing.last_seen);
            if (only_if_unbound && existing.target_id.is_some())
                || existing.status == "archived"
                || (!existing.pinned && now.saturating_sub(eff_seen) > ttl_ms)
            {
                return false;
            }
            PersistedSessionRecord {
                created_at: Some(existing.created_at.unwrap_or(existing.last_seen)),
                target_id: norm_target.clone(),
                ..existing.clone()
            }
        } else {
            return false;
        };

        if rec.meta.is_subagent == Some(true) || rec.meta.agent_role.is_some() {
            Self::auto_crystallize_parent_locked(&guard, trimmed, &norm_target, &mut rec.meta);
            if let Some(act) = guard.active.get_mut(trimmed) {
                act.meta = rec.meta.clone();
            }
        }

        guard.persisted.insert(trimmed.to_string(), rec.clone());
        guard
            .target_binding_gen
            .insert(trimmed.to_string(), cur_gen.saturating_add(1));
        self.sync_single_record_locked(&mut guard, trimmed, &rec, true);
        true
    }

    pub fn get_session_meta(&self, sid: &str) -> Option<SessionWebMeta> {
        let now = now_ms();
        let guard = self.lock_inner();
        if let Some(act) = guard.active.get(sid) {
            return Some(act.meta.clone());
        }
        guard
            .persisted
            .get(sid)
            .filter(|r| {
                r.status != "archived"
                    && (r.pinned
                        || now.saturating_sub(guard.effective_retention_ts(sid, r.last_seen))
                            <= guard.ttl_ms)
            })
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
        let mut guard = self.lock_inner();
        let ttl_ms = guard.ttl_ms;

        let (current_meta, target_id) = if let Some(act) = guard.active.get(trimmed) {
            (act.meta.clone(), act.target_id.clone())
        } else if let Some(rec) = guard.persisted.get(trimmed) {
            let eff_seen = guard.effective_retention_ts(trimmed, rec.last_seen);
            if rec.status == "archived" || (!rec.pinned && now.saturating_sub(eff_seen) > ttl_ms) {
                return Ok(false);
            }
            (rec.meta.clone(), rec.target_id.clone())
        } else {
            return Ok(false);
        };

        let mut next_meta = merge_web_session_meta(&current_meta, patch)?;
        let should_crystallize_parent = next_meta.is_subagent == Some(true)
            || (next_meta.is_subagent != Some(false)
                && next_meta.agent_role.is_some()
                && next_meta.web_chat_id.is_none()
                && next_meta.web_title.is_none());
        if patch.is_some() && should_crystallize_parent {
            Self::auto_crystallize_parent_locked(&guard, trimmed, &target_id, &mut next_meta);
        }

        let rec = if let Some(act) = guard.active.get_mut(trimmed) {
            act.meta = next_meta.clone();
            PersistedSessionRecord {
                created_at: Some(act.created_at),
                last_seen: act.last_seen,
                status: "active".to_string(),
                resumable: true,
                tool_call_count: act.tool_call_count,
                pinned: act.pinned,
                archived_at: None,
                target_id,
                client_name: act.client_name.clone(),
                meta: next_meta,
            }
        } else if let Some(existing) = guard.persisted.get(trimmed) {
            PersistedSessionRecord {
                created_at: Some(existing.created_at.unwrap_or(existing.last_seen)),
                target_id,
                meta: next_meta,
                ..existing.clone()
            }
        } else {
            return Ok(false);
        };

        guard.persisted.insert(trimmed.to_string(), rec.clone());
        self.sync_single_record_locked(&mut guard, trimmed, &rec, true);
        Ok(true)
    }

    /// 复合目标句柄 `<base_target>#<subagent_scope>` 单锁原子首触打标与父会话绑定（ADR-0024）：
    /// 在单次 `lock_inner()` 临界区内原子完成工作目标绑定、`is_subagent = true`、`agent_role` 写入、
    /// 残留顶层直达链接/自动标题清理以及「显式父锚点优先 -> `auto_crystallize_parent_locked` 回退」父会话绑定。
    pub fn attribute_scoped_subagent_on_touch(
        &self,
        sid: &str,
        target_update: ScopedTargetUpdate<'_>,
        match_target_hint: Option<&str>,
        scope: &SubagentTargetScope,
    ) -> bool {
        let trimmed = sid.trim();
        if trimmed.is_empty() {
            return false;
        }
        let now = now_ms();
        let mut guard = self.lock_inner();
        let ttl_ms = guard.ttl_ms;

        let (current_meta, current_target, current_default_bound) =
            if let Some(act) = guard.active.get(trimmed) {
                (
                    act.meta.clone(),
                    act.target_id.clone(),
                    act.default_target_bound,
                )
            } else if let Some(rec) = guard.persisted.get(trimmed) {
                let eff_seen = guard.effective_retention_ts(trimmed, rec.last_seen);
                if rec.status == "archived"
                    || (!rec.pinned && now.saturating_sub(eff_seen) > ttl_ms)
                {
                    return false;
                }
                (rec.meta.clone(), rec.target_id.clone(), false)
            } else {
                return false;
            };

        let is_explicit_main = current_meta.is_subagent == Some(false)
            || current_meta
                .web_chat_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || crate::history_db::has_explicit_web_title(&current_meta);

        let (next_target, next_default_bound, target_changed) = match target_update {
            ScopedTargetUpdate::BindIfUnbound(opt_tid) => {
                if is_explicit_main {
                    return false;
                }
                if current_target.is_none() && !current_default_bound {
                    if let Some(tid) = opt_tid.map(str::trim).filter(|s| {
                        !s.is_empty() && !crate::config::is_reserved_default_target_id(s)
                    }) {
                        (Some(tid.to_string()), false, true)
                    } else {
                        (None, false, false)
                    }
                } else {
                    (current_target.clone(), current_default_bound, false)
                }
            }
            ScopedTargetUpdate::ForceBindNamed(tid) => {
                let norm = tid.trim().to_string();
                let changed = current_target.as_deref() != Some(norm.as_str())
                    || current_default_bound;
                (Some(norm), false, changed)
            }
            ScopedTargetUpdate::ForceBindDefault => {
                let changed = current_target.is_some() || !current_default_bound;
                (None, true, changed)
            }
        };

        let next_meta = if is_explicit_main {
            current_meta.clone()
        } else {
            let mut m = current_meta.clone();
            m.is_subagent = Some(true);
            let force_role = matches!(
                target_update,
                ScopedTargetUpdate::ForceBindNamed(_) | ScopedTargetUpdate::ForceBindDefault
            );
            if force_role || m.agent_role.is_none() {
                m.agent_role = Some(scope.agent_role.clone());
            }
            if m.web_url
                .as_deref()
                .is_some_and(|u| u.starts_with(GEMINI_APP_PREFIX))
            {
                m.web_url = None;
            }
            if m.web_title_auto == Some(true) {
                m.web_title = None;
                m.web_title_auto = None;
            }
            if m.parent_session_id.is_none() {
                let parent_match_tid = match_target_hint
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !crate::config::is_reserved_default_target_id(s))
                    .map(String::from)
                    .or_else(|| next_target.clone());
                if let Some(ref anchor) = scope.parent_anchor {
                    m.parent_session_id = Self::resolve_explicit_parent_anchor_locked(
                        &guard,
                        trimmed,
                        &parent_match_tid,
                        anchor,
                    );
                }
                if m.parent_session_id.is_none() {
                    Self::auto_crystallize_parent_locked(
                        &guard,
                        trimmed,
                        &parent_match_tid,
                        &mut m,
                    );
                }
            }
            m
        };

        let meta_changed = next_meta != current_meta;
        if !target_changed && !meta_changed {
            return true;
        }

        let rec = if let Some(act) = guard.active.get_mut(trimmed) {
            act.target_id = next_target.clone();
            act.default_target_bound = next_default_bound;
            act.meta = next_meta.clone();
            PersistedSessionRecord {
                created_at: Some(act.created_at),
                last_seen: act.last_seen,
                status: "active".to_string(),
                resumable: true,
                tool_call_count: act.tool_call_count,
                pinned: act.pinned,
                archived_at: None,
                target_id: next_target,
                client_name: act.client_name.clone(),
                meta: next_meta,
            }
        } else if let Some(existing) = guard.persisted.get(trimmed) {
            PersistedSessionRecord {
                created_at: Some(existing.created_at.unwrap_or(existing.last_seen)),
                target_id: next_target,
                meta: next_meta,
                ..existing.clone()
            }
        } else {
            return false;
        };

        if target_changed {
            let cur_gen = guard.target_binding_gen.get(trimmed).copied().unwrap_or(0);
            guard
                .target_binding_gen
                .insert(trimmed.to_string(), cur_gen.saturating_add(1));
        }
        guard.persisted.insert(trimmed.to_string(), rec.clone());
        self.sync_single_record_locked(&mut guard, trimmed, &rec, true);
        true
    }
}
