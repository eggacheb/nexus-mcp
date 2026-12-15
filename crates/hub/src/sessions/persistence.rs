//! 会话注册表持久化同步辅助（SQLite `history.db` 异步落盘、父会话自动锚定与单测 JSON 兼容层）。

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;

use serde_json::Value;

use crate::config::write_private_file_atomic;
use crate::history_db::PersistedSessionRow;

use super::{
    MAX_AGENT_ROLE_CHARS, MAX_PARENT_SID_CHARS, MAX_PERSISTED_SESSIONS, MAX_WEB_CHAT_ID_CHARS,
    MAX_WEB_TITLE_CHARS, PersistedSessionRecord, RegistryInner, SESSION_TOUCH_PERSIST_MS,
    SessionRegistry, SessionWebMeta, sanitize_persisted_web_url,
};

impl SessionRegistry {
    pub(super) fn auto_crystallize_parent_locked(
        guard: &RegistryInner,
        child_sid: &str,
        target_id: &Option<String>,
        meta: &mut SessionWebMeta,
    ) {
        if meta.parent_session_id.is_some() {
            return;
        }
        let mut best: Option<(bool, bool, u64, String)> = None;
        for (cand_sid, rec) in &guard.persisted {
            if cand_sid == child_sid {
                continue;
            }
            if rec.meta.is_subagent == Some(true)
                || rec.meta.agent_role.is_some()
                || rec.meta.parent_session_id.is_some()
            {
                continue;
            }
            let target_exact = rec.target_id == *target_id;
            if !target_exact && target_id.is_some() {
                continue;
            }
            // 父会话必须具备真实业务痕迹（工具调用 > 0 或已关联网页对话元数据），绝不误吸 0 调用空探针连接
            let has_real_signal = rec.tool_call_count > 0
                || rec.meta.web_url.is_some()
                || rec.meta.web_chat_id.is_some()
                || rec.meta.web_title.is_some();
            if !has_real_signal {
                continue;
            }
            let is_act = guard.active.contains_key(cand_sid);
            let score = (target_exact, is_act, rec.last_seen);
            if best
                .as_ref()
                .is_none_or(|(b_exact, b_act, b_seen, _)| score > (*b_exact, *b_act, *b_seen))
            {
                best = Some((target_exact, is_act, rec.last_seen, cand_sid.clone()));
            }
        }
        if let Some((_, _, _, parent_id)) = best {
            meta.parent_session_id = Some(parent_id);
        }
    }

    pub(super) fn to_db_row(sid: &str, rec: &PersistedSessionRecord) -> PersistedSessionRow {
        PersistedSessionRow {
            session_id: sid.to_string(),
            created_at: rec.created_at.unwrap_or(rec.last_seen),
            last_seen: rec.last_seen,
            status: rec.status.clone(),
            resumable: rec.resumable,
            tool_call_count: rec.tool_call_count,
            target_id: rec.target_id.clone(),
            client_name: rec.client_name.clone(),
            meta: rec.meta.clone(),
        }
    }

    pub(super) fn sync_single_record_locked(
        &self,
        guard: &mut RegistryInner,
        sid: &str,
        rec: &PersistedSessionRecord,
        force: bool,
    ) {
        let should_save = force
            || guard
                .last_persisted_at
                .get(sid)
                .is_none_or(|&last| rec.last_seen.saturating_sub(last) >= SESSION_TOUCH_PERSIST_MS);
        if !should_save {
            return;
        }
        guard.last_persisted_at.insert(sid.to_string(), rec.last_seen);
        if let Some(ref db) = self.history_db {
            db.upsert_session(Self::to_db_row(sid, rec));
        } else {
            self.persist_json_locked(guard);
        }
    }

    pub(super) fn delete_single_record_locked(&self, guard: &mut RegistryInner, sid: &str) {
        if let Some(ref db) = self.history_db {
            db.delete_session(sid);
        } else {
            self.persist_json_locked(guard);
        }
    }

    pub(super) fn persist_json_locked(&self, guard: &mut RegistryInner) {
        let Some(ref path) = self.store_path else {
            return;
        };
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
            && write_private_file_atomic(path, &format!("{text}\n")).is_ok()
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

pub(super) fn load_persisted_json(
    store_path: &PathBuf,
    now: u64,
    ttl_ms: u64,
) -> HashMap<String, PersistedSessionRecord> {
    let mut out = HashMap::new();
    let Ok(text) = fs::read_to_string(store_path) else {
        return out;
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else {
        return out;
    };
    for (sid, val) in map {
        if let Some(ts) = parse_lenient_timestamp(&val) {
            if now.saturating_sub(ts) <= ttl_ms {
                out.insert(
                    sid,
                    PersistedSessionRecord {
                        created_at: Some(ts),
                        last_seen: ts,
                        status: "dormant".to_string(),
                        resumable: true,
                        tool_call_count: 0,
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
        if now.saturating_sub(last_seen) > ttl_ms {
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
        let rec = PersistedSessionRecord {
            created_at,
            last_seen,
            status: opt_str("status", 24).unwrap_or_else(|| "dormant".to_string()),
            resumable: obj.get("resumable").and_then(Value::as_bool).unwrap_or(true),
            tool_call_count: obj.get("toolCallCount").and_then(Value::as_u64).unwrap_or(0),
            target_id: opt_str("targetId", 64),
            client_name: opt_str("clientName", 120),
            meta: SessionWebMeta {
                web_provider,
                web_chat_id: opt_str("webChatId", MAX_WEB_CHAT_ID_CHARS),
                web_url,
                web_title: opt_str("webTitle", MAX_WEB_TITLE_CHARS),
                agent_role: opt_str("agentRole", MAX_AGENT_ROLE_CHARS),
                is_subagent: obj.get("isSubagent").and_then(Value::as_bool),
                parent_session_id: opt_str("parentSessionId", MAX_PARENT_SID_CHARS)
                    .filter(|s| !s.chars().any(char::is_whitespace)),
            },
        };
        out.insert(sid, rec);
    }
    out
}

#[cfg(test)]
mod tests {
    use crate::oauth::now_ms;
    use crate::sessions::{SessionRegistry, WebSessionPatch};

    #[test]
    fn session_registry_retains_closed_subagents_and_auto_crystallizes_parent() {
        let tmp = std::env::temp_dir().join(format!(
            "nexus-sessions-test-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let store_path = tmp.join("sessions-store.json");

        let reg = SessionRegistry::new(store_path.clone());
        let main_sid = reg.open_session(Some("Gemini".to_string()));
        reg.increment_tool_calls(&main_sid);

        let sub_sid = reg.open_session(Some("Gemini".to_string()));
        let patch = WebSessionPatch {
            agent_role: Some(Some("SQLite Engine Blueprint".to_string())),
            is_subagent: Some(Some(true)),
            ..Default::default()
        };
        assert!(reg.set_session_meta(&sub_sid, Some(&patch)).unwrap());
        reg.increment_tool_calls(&sub_sid);

        let meta = reg.get_session_meta(&sub_sid).unwrap();
        assert_eq!(meta.parent_session_id.as_deref(), Some(main_sid.as_str()));

        assert!(reg.close_session(&sub_sid));
        let reloaded = SessionRegistry::new(store_path);
        let sub_summary = reloaded
            .list_sessions()
            .into_iter()
            .find(|s| s.session_id == sub_sid)
            .expect("关闭后的子代理历史必须保留");
        assert!(!sub_summary.active);
        assert_eq!(sub_summary.status.as_deref(), Some("ended"));
        assert_eq!(
            sub_summary.meta.agent_role.as_deref(),
            Some("SQLite Engine Blueprint")
        );

        assert!(reloaded.rehydrate_authenticated_session("pooled-worker-uuid-123456"));
        assert_eq!(
            reloaded.check_and_touch_session("pooled-worker-uuid-123456"),
            Some((true, false))
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
