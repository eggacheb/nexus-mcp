//! 会话注册表持久化同步辅助（SQLite `history.db` 异步落盘、父会话自动锚定与单测 JSON 兼容层）。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

use serde_json::Value;

use crate::config::write_private_file_atomic;
use crate::history_db::PersistedSessionRow;

use super::web_meta::normalize_stored_gemini_hex;
use super::{
    ExplicitParentAnchor, MAX_AGENT_ROLE_CHARS, MAX_PARENT_SID_CHARS, MAX_PERSISTED_SESSIONS,
    MAX_WEB_CHAT_ID_CHARS, MAX_WEB_TITLE_CHARS, PersistedSessionRecord, RegistryInner,
    SESSION_TOUCH_PERSIST_MS, SessionRegistry, SessionWebMeta, sanitize_persisted_web_url,
};

impl SessionRegistry {
    pub(super) fn resolve_explicit_parent_anchor_locked(
        guard: &RegistryInner,
        child_sid: &str,
        target_id: &Option<String>,
        anchor: &ExplicitParentAnchor,
    ) -> Option<String> {
        let mut seen: HashSet<&str> =
            HashSet::with_capacity(guard.persisted.len() + guard.active.len());
        let mut best: Option<(bool, bool, bool, u64, String)> = None;

        for cand_sid in guard.active.keys().chain(guard.persisted.keys()) {
            if !seen.insert(cand_sid.as_str()) || cand_sid == child_sid {
                continue;
            }
            let act = guard.active.get(cand_sid);
            let rec = guard.persisted.get(cand_sid);
            if act.is_none() && rec.is_some_and(|r| r.status == "archived") {
                continue;
            }
            let cand_meta = match (act, rec) {
                (Some(a), _) => &a.meta,
                (None, Some(r)) => &r.meta,
                (None, None) => continue,
            };
            if cand_meta.is_subagent == Some(true)
                || cand_meta.agent_role.is_some()
                || cand_meta.parent_session_id.is_some()
                || crate::history_db::is_subagent_meta(cand_meta)
            {
                continue;
            }
            let anchor_matched = match anchor {
                ExplicitParentAnchor::WebChatHex(hex) => cand_meta
                    .web_chat_id
                    .as_deref()
                    .and_then(normalize_stored_gemini_hex)
                    .as_deref()
                    == Some(hex.as_str()),
                ExplicitParentAnchor::SessionIdPrefix(prefix) => {
                    cand_sid.starts_with(prefix.as_str())
                }
            };
            if !anchor_matched {
                continue;
            }
            let cand_target = act
                .and_then(|a| a.target_id.as_ref())
                .or_else(|| rec.and_then(|r| r.target_id.as_ref()));
            let target_exact = cand_target == target_id.as_ref();
            let has_web_identity = cand_meta
                .web_chat_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
                || crate::history_db::has_explicit_web_title(cand_meta);
            let is_act = act.is_some();
            let last_seen = act
                .map_or(0, |a| a.last_seen)
                .max(rec.map_or(0, |r| r.last_seen));
            let score = (target_exact, has_web_identity, is_act, last_seen);
            if best.as_ref().is_none_or(|(b_ex, b_web, b_act, b_seen, _)| {
                score > (*b_ex, *b_web, *b_act, *b_seen)
            }) {
                best = Some((
                    target_exact,
                    has_web_identity,
                    is_act,
                    last_seen,
                    cand_sid.clone(),
                ));
            }
        }
        best.map(|(_, _, _, _, parent_id)| parent_id)
    }

    pub(super) fn auto_crystallize_parent_locked(
        guard: &RegistryInner,
        child_sid: &str,
        target_id: &Option<String>,
        meta: &mut SessionWebMeta,
    ) {
        if meta.parent_session_id.is_some() {
            return;
        }
        let mut seen: HashSet<&str> =
            HashSet::with_capacity(guard.persisted.len() + guard.active.len());
        let mut best: Option<(bool, bool, bool, u64, String)> = None;

        for cand_sid in guard.active.keys().chain(guard.persisted.keys()) {
            if !seen.insert(cand_sid.as_str()) || cand_sid == child_sid {
                continue;
            }
            let act = guard.active.get(cand_sid);
            let rec = guard.persisted.get(cand_sid);
            if act.is_none() && rec.is_some_and(|r| r.status == "archived") {
                continue;
            }
            let cand_meta = match (act, rec) {
                (Some(a), _) => &a.meta,
                (None, Some(r)) => &r.meta,
                (None, None) => continue,
            };
            if cand_meta.is_subagent == Some(true)
                || cand_meta.agent_role.is_some()
                || cand_meta.parent_session_id.is_some()
            {
                continue;
            }
            let cand_target = act
                .and_then(|a| a.target_id.as_ref())
                .or_else(|| rec.and_then(|r| r.target_id.as_ref()));
            let target_exact = cand_target == target_id.as_ref();
            if !target_exact && target_id.is_some() {
                continue;
            }
            let tool_calls = act
                .map_or(0, |a| a.tool_call_count)
                .max(rec.map_or(0, |r| r.tool_call_count));
            let has_web_identity = cand_meta
                .web_chat_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
                || crate::history_db::has_explicit_web_title(cand_meta);
            let has_real_signal =
                tool_calls > 0 || has_web_identity || cand_meta.web_url.is_some();
            if !has_real_signal {
                continue;
            }
            let is_act = act.is_some();
            let last_seen = act
                .map_or(0, |a| a.last_seen)
                .max(rec.map_or(0, |r| r.last_seen));
            let score = (target_exact, has_web_identity, is_act, last_seen);
            if best.as_ref().is_none_or(|(b_ex, b_web, b_act, b_seen, _)| {
                score > (*b_ex, *b_web, *b_act, *b_seen)
            }) {
                best = Some((
                    target_exact,
                    has_web_identity,
                    is_act,
                    last_seen,
                    cand_sid.clone(),
                ));
            }
        }
        if let Some((_, _, _, _, parent_id)) = best {
            meta.parent_session_id = Some(parent_id);
        }
    }

    pub(super) fn from_db_row_unarchived(row: PersistedSessionRow) -> PersistedSessionRecord {
        PersistedSessionRecord {
            created_at: Some(row.created_at),
            last_seen: row.last_seen,
            status: row.status,
            resumable: row.resumable,
            tool_call_count: row.tool_call_count,
            pinned: row.pinned,
            archived_at: None,
            target_id: row.target_id,
            client_name: row.client_name,
            meta: row.meta,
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
            archived_at: rec.archived_at,
            pinned: rec.pinned,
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

    pub(super) fn persist_json_locked(&self, guard: &mut RegistryInner) {
        let Some(ref path) = self.store_path else {
            return;
        };
        if guard.persisted.len() > MAX_PERSISTED_SESSIONS {
            let mut entries: Vec<(String, PersistedSessionRecord)> =
                guard.persisted.drain().collect();
            entries.sort_by(|a, b| {
                b.1.pinned
                    .cmp(&a.1.pinned)
                    .then_with(|| b.1.last_seen.cmp(&a.1.last_seen))
            });
            for (sid, rec) in entries.into_iter().take(MAX_PERSISTED_SESSIONS) {
                guard.persisted.insert(sid, rec);
            }
            guard
                .last_persisted_at
                .retain(|k, _| guard.persisted.contains_key(k));
            guard
                .restored_at
                .retain(|k, _| guard.persisted.contains_key(k));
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
                        pinned: false,
                        archived_at: None,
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
        let pinned = obj.get("pinned").and_then(Value::as_bool).unwrap_or(false);
        if !pinned && now.saturating_sub(last_seen) > ttl_ms {
            continue;
        }
        let created_at = obj
            .get("createdAt")
            .and_then(parse_lenient_timestamp)
            .or(Some(last_seen));
        let archived_at = obj.get("archivedAt").and_then(parse_lenient_timestamp);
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
            pinned,
            archived_at,
            target_id: opt_str("targetId", 64),
            client_name: opt_str("clientName", 120),
            meta: SessionWebMeta {
                web_provider,
                web_chat_id: opt_str("webChatId", MAX_WEB_CHAT_ID_CHARS),
                web_url,
                web_title: opt_str("webTitle", MAX_WEB_TITLE_CHARS),
                web_title_auto: obj.get("webTitleAuto").and_then(Value::as_bool),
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
    use std::time::Duration;

    use crate::history_db::HistoryDb;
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

    #[test]
    fn session_registry_archive_restore_pin_reconnect_and_close_retention() {
        let tmp = std::env::temp_dir().join(format!(
            "nexus-sessions-arc-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let (db, seed) = HistoryDb::open(&tmp, 7).unwrap();
        let reg = SessionRegistry::with_history(db.clone(), &seed.sessions, 7);

        let main_sid = reg.open_session(Some("Gemini".into()));
        reg.increment_tool_calls(&main_sid);
        let main_patch = WebSessionPatch {
            web_title: Some(Some("主控会话标题".into())),
            ..Default::default()
        };
        reg.set_session_meta(&main_sid, Some(&main_patch)).unwrap();

        let sub_sid = reg.open_session(Some("Gemini".into()));
        let sub_patch = WebSessionPatch {
            agent_role: Some(Some("子代理角色".into())),
            is_subagent: Some(Some(true)),
            ..Default::default()
        };
        reg.set_session_meta(&sub_sid, Some(&sub_patch)).unwrap();
        reg.increment_tool_calls(&sub_sid);

        // 1) 归档主会话级联归档子代理，并从工作区 list_sessions 隐藏
        let archived = reg.archive_sessions(std::slice::from_ref(&main_sid), true);
        assert_eq!(archived.len(), 2);
        assert!(reg.list_sessions().is_empty());

        // 2) 从子代理 sid 触发恢复时，通过 include_parent=true 完整恢复整簇回到工作区会话树
        let restored = reg.restore_sessions(std::slice::from_ref(&sub_sid));
        assert_eq!(restored.len(), 2);
        assert_eq!(reg.list_sessions().len(), 2);

        // 3) 置顶后整簇归档，模拟客户端携带主会话 sid 重连 POST /mcp -> 拒绝静默复活已归档会话；显式恢复后保留 pinned
        assert!(reg.set_sessions_pinned(std::slice::from_ref(&main_sid), true) >= 1);
        assert_eq!(
            reg.archive_sessions(std::slice::from_ref(&main_sid), true)
                .len(),
            2
        );
        assert!(!reg.rehydrate_or_create_http(&main_sid));
        assert!(reg.list_sessions().is_empty());

        let restored_again = reg.restore_sessions(std::slice::from_ref(&main_sid));
        assert_eq!(restored_again.len(), 2);
        let restored_meta = reg.get_session_meta(&main_sid).unwrap();
        assert_eq!(
            restored_meta.web_title.as_deref(),
            Some("主控会话标题")
        );
        let after_restore = reg.list_sessions();
        assert_eq!(after_restore.len(), 2);
        assert!(
            after_restore
                .iter()
                .find(|s| s.session_id == main_sid)
                .unwrap()
                .pinned
        );

        // 4) 验证 close_session 绝不从 history.db 删行，且已 ended 会话不得被 rehydrate_or_create_http 复活
        assert!(reg.close_session(&main_sid));
        assert!(!reg.rehydrate_or_create_http(&main_sid));
        db.flush_sync(Duration::from_millis(200));
        let db_row = db.get_session_by_id(&main_sid).expect("close_session 不得删库");
        assert_eq!(db_row.status, "ended");
        assert!(db_row.pinned);

        // 5) purge_sessions 物理删除
        assert!(reg.purge_sessions(std::slice::from_ref(&main_sid), true) >= 1);
        assert!(db.get_session_by_id(&main_sid).is_none());

        db.shutdown_flush(Duration::from_secs(1));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn session_registry_hides_stale_zero_call_probes_across_clients() {
        let tmp = std::env::temp_dir().join(format!(
            "nexus-sessions-probe-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let store_path = tmp.join("sessions-store.json");
        let reg = SessionRegistry::new(store_path);

        let base_now = now_ms();
        let gemini_probe = reg.open_session(Some("Gemini".to_string()));
        let gemini_real = reg.open_session(Some("Gemini".to_string()));
        reg.increment_tool_calls(&gemini_real);

        // 握手 10 秒宽限窗口内保留（兼容初始化瞬态 runningCalls == 0 观测）
        let within_grace = reg.list_sessions_at(base_now + 5_000);
        assert!(
            within_grace.iter().any(|s| s.session_id == gemini_probe),
            "10 秒宽限窗口内应可见刚建立的会话"
        );

        // 模拟空握手探针在建连 12 秒后继续发 ping / tools/list 刷新 last_seen（仍为 0 次工具调用且无身份）
        {
            let mut guard = reg.lock_inner();
            if let Some(act) = guard.active.get_mut(&gemini_probe) {
                act.last_seen = base_now + 12_000;
            }
            if let Some(rec) = guard.persisted.get_mut(&gemini_probe) {
                rec.last_seen = base_now + 12_000;
            }
        }

        // 超过建连 10 秒仍为 0 次调用且无任何身份元数据的 Gemini 活跃会话（即使心跳刷新了 last_seen）应从面板会话列表隐藏
        let after_grace = reg.list_sessions_at(base_now + 15_000);
        assert!(
            !after_grace.iter().any(|s| s.session_id == gemini_probe),
            "超过建连 10 秒仍无任何调用与身份的 Gemini 空探针即使刷新 last_seen 也不得暴露"
        );
        assert!(
            after_grace.iter().any(|s| s.session_id == gemini_real),
            "已发生真实工具调用的 Gemini 会话必须保留"
        );

        // 一旦后续发起真实工具调用，立即恢复可见
        reg.increment_tool_calls(&gemini_probe);
        let after_first_call = reg.list_sessions_at(base_now + 16_000);
        assert!(
            after_first_call.iter().any(|s| s.session_id == gemini_probe),
            "空连接发起首次真实工具调用后应立即恢复可见"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
