//! MCP 会话注册表：兼容 `sessions-store.json` 7 天持久化无状态恢复、30 分钟内存空闲回收、
//! 网页对话元数据绑定与 SSE `notifications/tools/list_changed` 实时广播。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::config::write_private_file_atomic;
use crate::oauth::now_ms;

const IDLE_SESSION_MS: u64 = 30 * 60 * 1000;
const PERSISTED_SESSION_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1000;
const RECENT_ACTIVE_MS: u64 = 5 * 60 * 1000;
const MAX_PERSISTED_SESSIONS: usize = 500;
const SESSION_TOUCH_PERSIST_MS: u64 = 60_000;

const MAX_WEB_URL_CHARS: usize = 512;
const MAX_WEB_CHAT_ID_CHARS: usize = 160;
const MAX_WEB_TITLE_CHARS: usize = 200;
const MAX_AGENT_ROLE_CHARS: usize = 80;
const MAX_PARENT_SID_CHARS: usize = 64;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionWebMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_chat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_subagent: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct WebSessionPatch {
    pub web_url: Option<Option<String>>,
    pub web_chat_id: Option<Option<String>>,
    pub web_provider: Option<Option<String>>,
    pub web_title: Option<Option<String>>,
    pub agent_role: Option<Option<String>>,
    pub is_subagent: Option<Option<bool>>,
    pub parent_session_id: Option<Option<String>>,
}

pub fn merge_web_session_meta(
    current: &SessionWebMeta,
    patch: Option<&WebSessionPatch>,
) -> Result<SessionWebMeta, String> {
    let Some(p) = patch else {
        return Ok(SessionWebMeta::default());
    };
    let mut next = current.clone();

    if let Some(ref prov_opt) = p.web_provider {
        match prov_opt {
            None => next.web_provider = None,
            Some(raw) if raw.trim().is_empty() => next.web_provider = None,
            Some(raw) => {
                let lower = raw.trim().to_ascii_lowercase();
                if !matches!(lower.as_str(), "gemini" | "chatgpt" | "claude" | "custom") {
                    return Err(format!(
                        "不支持的 webProvider {raw:?}，仅允许 gemini、chatgpt、claude 或 custom"
                    ));
                }
                next.web_provider = Some(lower);
            }
        }
    }

    if let Some(ref url_opt) = p.web_url {
        match url_opt {
            None => next.web_url = None,
            Some(raw) if raw.trim().is_empty() => next.web_url = None,
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.chars().count() > MAX_WEB_URL_CHARS {
                    return Err(format!("网页链接长度不能超过 {MAX_WEB_URL_CHARS} 个字符"));
                }
                if trimmed.chars().any(char::is_whitespace) {
                    return Err("网页链接不能包含空白字符".to_string());
                }
                let parsed = url::Url::parse(trimmed)
                    .map_err(|_| "网页链接格式无效，必须是以 http:// 或 https:// 开头的完整 URL".to_string())?;
                if parsed.scheme() != "http" && parsed.scheme() != "https" {
                    return Err(format!(
                        "不支持的网页链接协议 \"{}:\"",
                        parsed.scheme()
                    ));
                }
                if !parsed.username().is_empty() || parsed.password().is_some() {
                    return Err("网页链接禁止包含内嵌用户名或密码".to_string());
                }
                let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
                let (detected_prov, detected_id) = detect_provider_and_chat_id(&host, parsed.path());
                next.web_url = Some(trimmed.to_string());
                if p.web_provider.is_none() {
                    next.web_provider = Some(detected_prov.to_string());
                }
                if p.web_chat_id.is_none()
                    && let Some(cid) = detected_id
                {
                    next.web_chat_id = Some(cid);
                }
            }
        }
    }

    if let Some(ref cid_opt) = p.web_chat_id {
        match cid_opt {
            None => next.web_chat_id = None,
            Some(raw) if raw.trim().is_empty() => next.web_chat_id = None,
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.chars().count() > MAX_WEB_CHAT_ID_CHARS {
                    return Err(format!("网页对话 ID 长度不能超过 {MAX_WEB_CHAT_ID_CHARS} 个字符"));
                }
                if trimmed
                    .chars()
                    .any(|c| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '\\'))
                {
                    return Err("网页对话 ID 不能包含空白字符、斜杠或 URL 分隔符".to_string());
                }
                next.web_chat_id = Some(trimmed.to_string());
                if next.web_provider.is_none() {
                    if trimmed.starts_with("c_") {
                        next.web_provider = Some("gemini".to_string());
                    } else {
                        next.web_provider = Some("custom".to_string());
                    }
                }
            }
        }
    }

    if let Some(ref title_opt) = p.web_title {
        match title_opt {
            None => next.web_title = None,
            Some(raw) => {
                let cleaned: String = raw
                    .chars()
                    .map(|c| if matches!(c, '\r' | '\n' | '\t') { ' ' } else { c })
                    .collect::<String>()
                    .trim()
                    .chars()
                    .take(MAX_WEB_TITLE_CHARS)
                    .collect();
                next.web_title = if cleaned.is_empty() {
                    None
                } else {
                    Some(cleaned)
                };
            }
        }
    }

    if let Some(ref role_opt) = p.agent_role {
        match role_opt {
            None => next.agent_role = None,
            Some(raw) => {
                let cleaned: String = raw
                    .chars()
                    .map(|c| if matches!(c, '\r' | '\n' | '\t') { ' ' } else { c })
                    .collect::<String>()
                    .trim()
                    .chars()
                    .take(MAX_AGENT_ROLE_CHARS)
                    .collect();
                next.agent_role = if cleaned.is_empty() {
                    None
                } else {
                    Some(cleaned)
                };
            }
        }
    }

    if let Some(sub_opt) = p.is_subagent {
        next.is_subagent = sub_opt;
    }

    if let Some(ref parent_opt) = p.parent_session_id {
        match parent_opt {
            None => next.parent_session_id = None,
            Some(raw) if raw.trim().is_empty() => next.parent_session_id = None,
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.chars().count() > MAX_PARENT_SID_CHARS {
                    return Err(format!(
                        "父会话 ID 长度不能超过 {MAX_PARENT_SID_CHARS} 个字符"
                    ));
                }
                if trimmed.chars().any(char::is_whitespace) {
                    return Err("父会话 ID 不能包含空白字符".to_string());
                }
                next.parent_session_id = Some(trimmed.to_string());
            }
        }
    }

    Ok(next)
}

fn detect_provider_and_chat_id(host: &str, path: &str) -> (&'static str, Option<String>) {
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if host == "gemini.google.com" || host.ends_with(".gemini.google.com") {
        let cid = segs.iter().position(|&s| s == "app").and_then(|idx| segs.get(idx + 1)).map(|s| (*s).to_string());
        return ("gemini", cid);
    }
    if host == "chatgpt.com" || host == "chat.openai.com" {
        let cid = segs.iter().position(|&s| s == "c").and_then(|idx| segs.get(idx + 1)).map(|s| (*s).to_string());
        return ("chatgpt", cid);
    }
    if host == "claude.ai" || host.ends_with(".claude.ai") {
        let cid = segs.iter().position(|&s| s == "chat").and_then(|idx| segs.get(idx + 1)).map(|s| (*s).to_string());
        return ("claude", cid);
    }
    ("custom", None)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub session_id: String,
    pub active: bool,
    pub created_at: u64,
    pub last_seen: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_name: Option<String>,
    #[serde(flatten)]
    pub meta: SessionWebMeta,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedSessionRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created_at: Option<u64>,
    last_seen: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_name: Option<String>,
    #[serde(flatten)]
    meta: SessionWebMeta,
}

struct ActiveSession {
    created_at: u64,
    last_seen: u64,
    target_id: Option<String>,
    client_name: Option<String>,
    meta: SessionWebMeta,
    sse_tx: broadcast::Sender<String>,
}

struct RegistryInner {
    active: HashMap<String, ActiveSession>,
    persisted: HashMap<String, PersistedSessionRecord>,
    last_persisted_at: HashMap<String, u64>,
    resumed_logged: HashSet<String>,
}

pub struct SessionRegistry {
    store_path: PathBuf,
    inner: Mutex<RegistryInner>,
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

impl SessionRegistry {
    pub fn new(store_path: PathBuf) -> Self {
        let now = now_ms();
        let persisted = load_persisted(&store_path, now);
        let last_persisted_at = persisted
            .iter()
            .map(|(k, v)| (k.clone(), v.last_seen))
            .collect();
        Self {
            store_path,
            inner: Mutex::new(RegistryInner {
                active: HashMap::new(),
                persisted,
                last_persisted_at,
                resumed_logged: HashSet::new(),
            }),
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
        guard.active.insert(
            sid.clone(),
            ActiveSession {
                created_at: now,
                last_seen: now,
                target_id: None,
                client_name: clean_client.clone(),
                meta: initial_meta.clone(),
                sse_tx,
            },
        );
        guard.persisted.insert(
            sid.clone(),
            PersistedSessionRecord {
                created_at: Some(now),
                last_seen: now,
                target_id: None,
                client_name: clean_client,
                meta: initial_meta,
            },
        );
        self.persist_now_locked(&mut guard);
        sid
    }

    pub fn active_count(&self) -> usize {
        self.inner.lock().map(|g| g.active.len()).unwrap_or(0)
    }

    /// 检查 `sid` 的状态：返回 `Some(true)` 为活跃内存会话，`Some(false)` 为有效已持久化会话，`None` 为未知或已过期。
    pub fn check_and_touch_session(&self, sid: &str) -> Option<(bool, bool)> {
        let now = now_ms();
        let mut guard = self.inner.lock().ok()?;
        if let Some(act) = guard.active.get_mut(sid) {
            act.last_seen = now;
            let created_at = act.created_at;
            let target_id = act.target_id.clone();
            let client_name = act.client_name.clone();
            let meta = act.meta.clone();
            guard.persisted.insert(
                sid.to_string(),
                PersistedSessionRecord {
                    created_at: Some(created_at),
                    last_seen: now,
                    target_id,
                    client_name,
                    meta,
                },
            );
            let should_save = guard
                .last_persisted_at
                .get(sid)
                .is_none_or(|&last| now.saturating_sub(last) >= SESSION_TOUCH_PERSIST_MS);
            if should_save {
                self.persist_now_locked(&mut guard);
            }
            return Some((true, false));
        }

        if let Some(rec) = guard.persisted.get_mut(sid) {
            if now.saturating_sub(rec.last_seen) > PERSISTED_SESSION_TTL_MS {
                guard.persisted.remove(sid);
                guard.last_persisted_at.remove(sid);
                guard.resumed_logged.remove(sid);
                self.persist_now_locked(&mut guard);
                return None;
            }
            rec.last_seen = now;
            let first_resume = guard.resumed_logged.insert(sid.to_string());
            let should_save = guard
                .last_persisted_at
                .get(sid)
                .is_none_or(|&last| now.saturating_sub(last) >= SESSION_TOUCH_PERSIST_MS);
            if should_save {
                self.persist_now_locked(&mut guard);
            }
            return Some((false, first_resume));
        }

        None
    }

    pub fn subscribe_sse(&self, sid: &str) -> Result<broadcast::Receiver<String>, bool> {
        let now = now_ms();
        let mut guard = self.inner.lock().map_err(|_| false)?;
        if let Some(act) = guard.active.get_mut(sid) {
            act.last_seen = now;
            return Ok(act.sse_tx.subscribe());
        }
        let has_persisted = guard
            .persisted
            .get(sid)
            .is_some_and(|r| now.saturating_sub(r.last_seen) <= PERSISTED_SESSION_TTL_MS);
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
            .filter(|r| now.saturating_sub(r.last_seen) <= PERSISTED_SESSION_TTL_MS)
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
        let has_active = guard.active.contains_key(trimmed);
        let has_persisted = guard
            .persisted
            .get(trimmed)
            .is_some_and(|r| now.saturating_sub(r.last_seen) <= PERSISTED_SESSION_TTL_MS);
        if !has_active && !has_persisted {
            return false;
        }

        let mut created_at = now;
        let mut last_seen = now;
        let mut client_name = None;
        let mut meta = SessionWebMeta::default();

        if let Some(act) = guard.active.get_mut(trimmed) {
            act.target_id = norm_target.clone();
            created_at = act.created_at;
            last_seen = act.last_seen;
            client_name = act.client_name.clone();
            meta = act.meta.clone();
        } else if let Some(rec) = guard.persisted.get(trimmed) {
            created_at = rec.created_at.unwrap_or(rec.last_seen);
            last_seen = rec.last_seen;
            client_name = rec.client_name.clone();
            meta = rec.meta.clone();
        }

        guard.persisted.insert(
            trimmed.to_string(),
            PersistedSessionRecord {
                created_at: Some(created_at),
                last_seen,
                target_id: norm_target,
                client_name,
                meta,
            },
        );
        self.persist_now_locked(&mut guard);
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
            .filter(|r| now.saturating_sub(r.last_seen) <= PERSISTED_SESSION_TTL_MS)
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
        let has_active = guard.active.contains_key(trimmed);
        let has_persisted = guard
            .persisted
            .get(trimmed)
            .is_some_and(|r| now.saturating_sub(r.last_seen) <= PERSISTED_SESSION_TTL_MS);
        if !has_active && !has_persisted {
            return Ok(false);
        }

        let current_meta = if let Some(act) = guard.active.get(trimmed) {
            act.meta.clone()
        } else if let Some(rec) = guard.persisted.get(trimmed) {
            rec.meta.clone()
        } else {
            SessionWebMeta::default()
        };

        let next_meta = merge_web_session_meta(&current_meta, patch)?;
        let mut created_at = now;
        let mut last_seen = now;
        let mut target_id = None;
        let mut client_name = None;

        if let Some(act) = guard.active.get_mut(trimmed) {
            act.meta = next_meta.clone();
            created_at = act.created_at;
            last_seen = act.last_seen;
            target_id = act.target_id.clone();
            client_name = act.client_name.clone();
        } else if let Some(rec) = guard.persisted.get(trimmed) {
            created_at = rec.created_at.unwrap_or(rec.last_seen);
            last_seen = rec.last_seen;
            target_id = rec.target_id.clone();
            client_name = rec.client_name.clone();
        }

        guard.persisted.insert(
            trimmed.to_string(),
            PersistedSessionRecord {
                created_at: Some(created_at),
                last_seen,
                target_id,
                client_name,
                meta: next_meta,
            },
        );
        self.persist_now_locked(&mut guard);
        Ok(true)
    }

    pub fn terminate_session(&self, sid: &str) -> bool {
        let trimmed = sid.trim();
        if trimmed.is_empty() {
            return false;
        }
        let now = now_ms();
        let Ok(mut guard) = self.inner.lock() else {
            return false;
        };
        let removed_active = guard.active.remove(trimmed).is_some();
        let had_valid_persisted = guard
            .persisted
            .remove(trimmed)
            .is_some_and(|r| now.saturating_sub(r.last_seen) <= PERSISTED_SESSION_TTL_MS);
        guard.last_persisted_at.remove(trimmed);
        guard.resumed_logged.remove(trimmed);
        if removed_active || had_valid_persisted {
            self.persist_now_locked(&mut guard);
            true
        } else {
            false
        }
    }

    pub fn list_sessions(&self) -> Vec<SessionSummary> {
        let now = now_ms();
        let Ok(guard) = self.inner.lock() else {
            return Vec::new();
        };
        let mut by_id: HashMap<String, SessionSummary> = HashMap::new();
        for (sid, rec) in &guard.persisted {
            if now.saturating_sub(rec.last_seen) > PERSISTED_SESSION_TTL_MS {
                continue;
            }
            let act = guard.active.get(sid);
            let created_at = act
                .map(|a| a.created_at)
                .or(rec.created_at)
                .unwrap_or(rec.last_seen);
            let last_seen = act.map(|a| a.last_seen.max(rec.last_seen)).unwrap_or(rec.last_seen);
            let target_id = act.and_then(|a| a.target_id.clone()).or_else(|| rec.target_id.clone());
            let client_name = act
                .and_then(|a| a.client_name.clone())
                .or_else(|| rec.client_name.clone());
            let meta = act.map(|a| a.meta.clone()).unwrap_or_else(|| rec.meta.clone());
            by_id.insert(
                sid.clone(),
                SessionSummary {
                    session_id: sid.clone(),
                    active: act.is_some() || now.saturating_sub(last_seen) <= RECENT_ACTIVE_MS,
                    created_at,
                    last_seen,
                    target_id,
                    client_name,
                    meta,
                },
            );
        }
        for (sid, act) in &guard.active {
            by_id.entry(sid.clone()).or_insert_with(|| SessionSummary {
                session_id: sid.clone(),
                active: true,
                created_at: act.created_at,
                last_seen: act.last_seen,
                target_id: act.target_id.clone(),
                client_name: act.client_name.clone(),
                meta: act.meta.clone(),
            });
        }
        let mut list: Vec<SessionSummary> = by_id.into_values().collect();
        list.sort_by_key(|a| std::cmp::Reverse(a.last_seen));
        list
    }

    pub fn prune_inactive(&self) -> usize {
        let now = now_ms();
        let Ok(mut guard) = self.inner.lock() else {
            return 0;
        };
        let active_keys: HashSet<String> = guard.active.keys().cloned().collect();
        let before = guard.persisted.len();
        guard.persisted.retain(|sid, rec| {
            active_keys.contains(sid) || now.saturating_sub(rec.last_seen) <= RECENT_ACTIVE_MS
        });
        let removed = before.saturating_sub(guard.persisted.len());
        if removed > 0 {
            self.persist_now_locked(&mut guard);
        }
        removed
    }

    pub fn sweep_idle(&self) {
        let now = now_ms();
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        guard
            .active
            .retain(|_, act| now.saturating_sub(act.last_seen) <= IDLE_SESSION_MS);
        let before = guard.persisted.len();
        guard
            .persisted
            .retain(|_, rec| now.saturating_sub(rec.last_seen) <= PERSISTED_SESSION_TTL_MS);
        if guard.persisted.len() != before {
            self.persist_now_locked(&mut guard);
        }
    }

    pub fn flush_and_release_active(&self) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        self.persist_now_locked(&mut guard);
        guard.active.clear();
    }

    pub fn revoke_all(&self) -> usize {
        let Ok(mut guard) = self.inner.lock() else {
            return 0;
        };
        let closed = guard.active.len();
        guard.active.clear();
        guard.persisted.clear();
        guard.last_persisted_at.clear();
        guard.resumed_logged.clear();
        self.persist_now_locked(&mut guard);
        closed
    }

    fn persist_now_locked(&self, guard: &mut RegistryInner) {
        if guard.persisted.len() > MAX_PERSISTED_SESSIONS {
            let mut entries: Vec<(String, PersistedSessionRecord)> =
                guard.persisted.drain().collect();
            entries.sort_by_key(|a| std::cmp::Reverse(a.1.last_seen));
            for (sid, rec) in entries.into_iter().take(MAX_PERSISTED_SESSIONS) {
                guard.persisted.insert(sid, rec);
            }
        }
        let ordered: BTreeMap<&String, &PersistedSessionRecord> = guard.persisted.iter().collect();
        if let Ok(text) = serde_json::to_string_pretty(&ordered)
            && write_private_file_atomic(&self.store_path, &format!("{text}\n")).is_ok()
        {
            for (sid, rec) in &guard.persisted {
                guard.last_persisted_at.insert(sid.clone(), rec.last_seen);
            }
        }
    }
}

fn parse_lenient_timestamp(val: &Value) -> Option<u64> {
    val.as_u64().or_else(|| {
        val.as_f64()
            .filter(|f| f.is_finite() && *f > 0.0)
            .map(|f| f as u64)
    })
}

fn sanitize_persisted_web_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_WEB_URL_CHARS
        || trimmed.chars().any(char::is_whitespace)
    {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn load_persisted(store_path: &PathBuf, now: u64) -> HashMap<String, PersistedSessionRecord> {
    let mut out = HashMap::new();
    let Ok(text) = fs::read_to_string(store_path) else {
        return out;
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else {
        return out;
    };
    for (sid, val) in map {
        if let Some(ts) = parse_lenient_timestamp(&val) {
            if now.saturating_sub(ts) <= PERSISTED_SESSION_TTL_MS {
                out.insert(
                    sid,
                    PersistedSessionRecord {
                        created_at: Some(ts),
                        last_seen: ts,
                        target_id: None,
                        client_name: None,
                        meta: SessionWebMeta::default(),
                    },
                );
            }
            continue;
        }
        let Some(obj) = val.as_object() else {
            continue;
        };
        let Some(last_seen) = obj.get("lastSeen").and_then(parse_lenient_timestamp) else {
            continue;
        };
        if now.saturating_sub(last_seen) > PERSISTED_SESSION_TTL_MS {
            continue;
        }
        let created_at = obj
            .get("createdAt")
            .and_then(parse_lenient_timestamp)
            .or(Some(last_seen));
        let opt_str = |key: &str, max_chars: usize| -> Option<String> {
            obj.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(max_chars).collect::<String>())
        };
        let web_provider = opt_str("webProvider", 32)
            .map(|s| s.to_ascii_lowercase())
            .filter(|s| matches!(s.as_str(), "gemini" | "chatgpt" | "claude" | "custom"));
        let web_url = obj
            .get("webUrl")
            .and_then(Value::as_str)
            .and_then(sanitize_persisted_web_url);
        let is_subagent = obj.get("isSubagent").and_then(Value::as_bool);
        let parent_session_id = opt_str("parentSessionId", MAX_PARENT_SID_CHARS)
            .filter(|s| !s.chars().any(char::is_whitespace));
        let rec = PersistedSessionRecord {
            created_at,
            last_seen,
            target_id: opt_str("targetId", 64),
            client_name: opt_str("clientName", 120),
            meta: SessionWebMeta {
                web_provider,
                web_chat_id: opt_str("webChatId", MAX_WEB_CHAT_ID_CHARS),
                web_url,
                web_title: opt_str("webTitle", MAX_WEB_TITLE_CHARS),
                agent_role: opt_str("agentRole", MAX_AGENT_ROLE_CHARS),
                is_subagent,
                parent_session_id,
            },
        };
        out.insert(sid, rec);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_registry_tracks_created_at_and_subagent_metadata_across_reloads() {
        let tmp = std::env::temp_dir().join(format!(
            "nexus-sessions-test-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let store_path = tmp.join("sessions-store.json");

        let reg = SessionRegistry::new(store_path.clone());
        let main_sid = reg.open_session(Some("Gemini-Web".to_string()));
        let auto_sub_sid = reg.open_session(Some("Claude-Subagent".to_string()));

        // 客户端名称含 subagent 时应自动标记 is_subagent = true
        assert_eq!(reg.get_session_meta(&main_sid).unwrap().is_subagent, None);
        assert_eq!(
            reg.get_session_meta(&auto_sub_sid).unwrap().is_subagent,
            Some(true)
        );

        let patch = WebSessionPatch {
            agent_role: Some(Some("Rust Codebase Researcher".to_string())),
            is_subagent: Some(Some(true)),
            parent_session_id: Some(Some(main_sid.clone())),
            ..Default::default()
        };
        assert!(reg.set_session_meta(&auto_sub_sid, Some(&patch)).unwrap());

        let initial_created = reg
            .list_sessions()
            .into_iter()
            .find(|s| s.session_id == auto_sub_sid)
            .expect("应能列出子代理会话")
            .created_at;
        assert!(initial_created > 0);

        std::thread::sleep(std::time::Duration::from_millis(8));
        assert_eq!(reg.check_and_touch_session(&auto_sub_sid), Some((true, false)));

        // 重新从磁盘加载注册表，验证 createdAt / agentRole / isSubagent / parentSessionId 完整持久化
        let reloaded = SessionRegistry::new(store_path);
        let sub_summary = reloaded
            .list_sessions()
            .into_iter()
            .find(|s| s.session_id == auto_sub_sid)
            .expect("重载后应保留子代理会话");
        assert_eq!(sub_summary.created_at, initial_created);
        assert_eq!(
            sub_summary.meta.agent_role.as_deref(),
            Some("Rust Codebase Researcher")
        );
        assert_eq!(sub_summary.meta.is_subagent, Some(true));
        assert_eq!(
            sub_summary.meta.parent_session_id.as_deref(),
            Some(main_sid.as_str())
        );

        // 非法 parentSessionId（包含空白字符）应被校验拦截
        let bad_patch = WebSessionPatch {
            parent_session_id: Some(Some("bad sid with space".to_string())),
            ..Default::default()
        };
        assert!(reloaded.set_session_meta(&auto_sub_sid, Some(&bad_patch)).is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
