//! 工具调用追踪器：进程内热环形缓存 + SQLite `history.db` 压缩归档（跨重启与长会话历史永不丢失）。

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nexus_executor::truncate_middle_utf8;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::history_db::{HistoryDb, PersistedToolCallRow};
use crate::log_store::redact_with_secrets;
use crate::oauth::now_ms;

pub const MAX_TOOL_CALL_RECORDS: usize = 400;
pub const MAX_TOOL_CALL_QUERY_LIMIT: usize = 2_000;
pub const MAX_ARGS_PREVIEW_BYTES: usize = 16_384;
pub const MAX_RESULT_PREVIEW_BYTES: usize = 16_384;
pub const DEFAULT_TOOL_CALL_LIMIT: usize = 150;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolCallSource {
    Builtin,
    Upstream,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolCallStatus {
    Running,
    Ok,
    Error,
}

impl ToolCallStatus {
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "running" => Some(Self::Running),
            "ok" => Some(Self::Ok),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallAttribution {
    pub session_status: String,
    pub is_subagent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_sid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_chat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallRecord {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    pub session_id: String,
    pub sid: String,
    pub tool: String,
    pub source: ToolCallSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    pub status: ToolCallStatus,
    pub started_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    pub args: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args_truncated: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_truncated: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<ToolCallAttribution>,
}

fn sanitize_and_cap(raw: &str, max_bytes: usize, secrets: &[String]) -> (String, bool) {
    let sanitized = redact_with_secrets(raw, secrets);
    if sanitized.len() <= max_bytes {
        (sanitized, false)
    } else {
        let capped = redact_with_secrets(&truncate_middle_utf8(&sanitized, max_bytes), secrets);
        (capped, true)
    }
}

pub fn extract_result_content_preview(content: Option<&Value>) -> String {
    let Some(arr) = content.and_then(Value::as_array) else {
        return String::new();
    };
    let mut parts = Vec::new();
    for block in arr {
        let Some(obj) = block.as_object() else {
            continue;
        };
        let btype = obj.get("type").and_then(Value::as_str).unwrap_or("").trim();
        match btype {
            "text" => {
                if let Some(t) = obj.get("text").and_then(Value::as_str) {
                    parts.push(t.to_string());
                }
            }
            "image" | "audio" => {
                let mime = obj
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(btype);
                parts.push(format!("[{mime}]"));
            }
            "resource" => {
                if let Some(res) = obj.get("resource").and_then(Value::as_object) {
                    if let Some(t) = res
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                    {
                        parts.push(t.to_string());
                    } else if let Some(m) = res
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                    {
                        parts.push(format!("[{}]", m.trim()));
                    } else {
                        parts.push("[resource]".to_string());
                    }
                } else {
                    parts.push("[resource]".to_string());
                }
            }
            other if !other.is_empty() => parts.push(format!("[{other}]")),
            _ => {}
        }
    }
    parts.join("\n")
}

struct StoreInner {
    seq: u64,
    history_db: Option<Arc<HistoryDb>>,
    records: VecDeque<ToolCallRecord>,
    index_by_id: HashMap<String, usize>,
}

pub struct ToolCallStore {
    inner: Mutex<StoreInner>,
}

impl Default for ToolCallStore {
    fn default() -> Self {
        Self::new()
    }
}

fn to_db_row(rec: &ToolCallRecord, fallback_seq: u64) -> PersistedToolCallRow {
    let seq = rec.seq.unwrap_or_else(|| {
        rec.id
            .strip_prefix("tc-")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(fallback_seq)
    });
    PersistedToolCallRow {
        id: rec.id.clone(),
        seq,
        session_id: rec.session_id.clone(),
        sid: rec.sid.clone(),
        tool: rec.tool.clone(),
        source: rec.source,
        upstream_id: rec.upstream_id.clone(),
        target_id: rec.target_id.clone(),
        status: rec.status,
        started_at: rec.started_at,
        ended_at: rec.ended_at,
        duration_ms: rec.duration_ms,
        args: rec.args.clone(),
        args_truncated: rec.args_truncated.unwrap_or(false),
        result_preview: rec.result_preview.clone(),
        result_truncated: rec.result_truncated.unwrap_or(false),
        is_error: rec.is_error.unwrap_or(false),
    }
}

impl ToolCallStore {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(StoreInner {
                seq: 0,
                history_db: None,
                records: VecDeque::with_capacity(MAX_TOOL_CALL_RECORDS),
                index_by_id: HashMap::new(),
            }),
        }
    }

    pub fn attach_history_db(
        &self,
        db: Arc<HistoryDb>,
        seed_seq: u64,
        seed_records: &[ToolCallRecord],
    ) {
        if let Ok(mut guard) = self.inner.lock() {
            if seed_seq > guard.seq {
                guard.seq = seed_seq;
            }
            guard.records.clear();
            guard.index_by_id.clear();
            let start = seed_records.len().saturating_sub(MAX_TOOL_CALL_RECORDS);
            for rec in &seed_records[start..] {
                let pos = guard.records.len();
                guard.index_by_id.insert(rec.id.clone(), pos);
                guard.records.push_back(rec.clone());
            }
            guard.history_db = Some(db);
        }
    }

    pub fn clear_completed(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard
                .records
                .retain(|r| r.status == ToolCallStatus::Running);
            Self::rebuild_index(&mut guard);
        }
    }

    pub fn prune_completed_before(&self, cutoff_ms: u64) {
        if cutoff_ms == 0 {
            return;
        }
        if let Ok(mut guard) = self.inner.lock() {
            let before = guard.records.len();
            guard.records.retain(|r| {
                r.status == ToolCallStatus::Running
                    || r.ended_at.unwrap_or(r.started_at) >= cutoff_ms
            });
            if guard.records.len() != before {
                Self::rebuild_index(&mut guard);
            }
        }
    }

    pub fn remove_sessions(&self, session_ids: &[String]) {
        if session_ids.is_empty() {
            return;
        }
        let set: HashSet<&str> = session_ids.iter().map(String::as_str).collect();
        if let Ok(mut guard) = self.inner.lock() {
            guard
                .records
                .retain(|r| !set.contains(r.session_id.as_str()) && !set.contains(r.sid.as_str()));
            Self::rebuild_index(&mut guard);
        }
    }

    pub fn running_counts_by_session(&self) -> HashMap<String, u64> {
        let mut counts = HashMap::new();
        if let Ok(guard) = self.inner.lock() {
            for rec in &guard.records {
                if rec.status == ToolCallStatus::Running {
                    *counts.entry(rec.session_id.clone()).or_insert(0) += 1;
                }
            }
        }
        counts
    }

    pub fn snapshot_memory_records(&self) -> Vec<ToolCallRecord> {
        self.inner
            .lock()
            .map(|g| g.records.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn rebuild_index(guard: &mut StoreInner) {
        guard.index_by_id.clear();
        let ids: Vec<(String, usize)> = guard
            .records
            .iter()
            .enumerate()
            .map(|(i, r)| (r.id.clone(), i))
            .collect();
        for (id, i) in ids {
            guard.index_by_id.insert(id, i);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_call(
        &self,
        raw_session_id: Option<&str>,
        tool: &str,
        source: ToolCallSource,
        upstream_id: Option<String>,
        target_id: Option<String>,
        arguments: &Value,
        secrets: &[String],
    ) -> String {
        let (id, db_row, db_opt) = {
            let mut guard = self.inner.lock().expect("ToolCallStore 锁不应中毒");
            guard.seq += 1;
            let cur_seq = guard.seq;
            let id = format!("tc-{cur_seq}");
            let trimmed_sid = raw_session_id.map(str::trim).unwrap_or("");
            let (session_id, sid) = if trimmed_sid.is_empty() || trimmed_sid == "stdio" {
                ("stdio".to_string(), "stdio".to_string())
            } else {
                let short: String = trimmed_sid.chars().take(8).collect();
                (trimmed_sid.to_string(), short)
            };

            let formatted_args =
                serde_json::to_string_pretty(arguments).unwrap_or_else(|_| "{}".to_string());
            let (args, args_truncated) =
                sanitize_and_cap(&formatted_args, MAX_ARGS_PREVIEW_BYTES, secrets);

            let rec = ToolCallRecord {
                id: id.clone(),
                seq: Some(cur_seq),
                session_id,
                sid,
                tool: tool.to_string(),
                source,
                upstream_id: upstream_id.filter(|s| !s.trim().is_empty()),
                target_id: target_id.filter(|s| !s.trim().is_empty()),
                status: ToolCallStatus::Running,
                started_at: now_ms(),
                ended_at: None,
                duration_ms: None,
                args,
                args_truncated: args_truncated.then_some(true),
                result_preview: None,
                result_truncated: None,
                is_error: None,
                attribution: None,
            };

            let row = to_db_row(&rec, cur_seq);
            let db_opt = guard.history_db.clone();

            if guard.records.len() >= MAX_TOOL_CALL_RECORDS
                && let Some(evicted) = guard.records.pop_front()
            {
                guard.index_by_id.remove(&evicted.id);
                for idx in guard.index_by_id.values_mut() {
                    *idx = idx.saturating_sub(1);
                }
            }
            let pos = guard.records.len();
            guard.records.push_back(rec);
            guard.index_by_id.insert(id.clone(), pos);
            (id, row, db_opt)
        };

        if let Some(db) = db_opt {
            db.upsert_tool_call(db_row);
        }
        id
    }

    pub fn finish_call(
        &self,
        id: &str,
        result_val: Option<&Value>,
        err_msg: Option<&str>,
        target_id_override: Option<String>,
        secrets: &[String],
    ) {
        let (db_row, db_opt) = {
            let mut guard = match self.inner.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            let cur_seq = guard.seq;
            let Some(&idx) = guard.index_by_id.get(id) else {
                return;
            };
            let Some(rec) = guard.records.get_mut(idx) else {
                return;
            };

            let ended = now_ms();
            let dur = ended.saturating_sub(rec.started_at);
            if let Some(tid) = target_id_override.filter(|s| !s.trim().is_empty()) {
                rec.target_id = Some(tid);
            }

            let is_err = err_msg.is_some()
                || result_val
                    .and_then(|v| v.get("isError"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);

            let raw_preview = if let Some(e) = err_msg {
                e.to_string()
            } else if let Some(rv) = result_val {
                extract_result_content_preview(rv.get("content"))
            } else {
                String::new()
            };

            let (preview, truncated) =
                sanitize_and_cap(&raw_preview, MAX_RESULT_PREVIEW_BYTES, secrets);
            rec.status = if is_err {
                ToolCallStatus::Error
            } else {
                ToolCallStatus::Ok
            };
            rec.ended_at = Some(ended);
            rec.duration_ms = Some(dur);
            rec.result_preview = Some(preview);
            rec.result_truncated = truncated.then_some(true);
            rec.is_error = Some(is_err);

            let row = to_db_row(rec, cur_seq);
            (row, guard.history_db.clone())
        };

        if let Some(db) = db_opt {
            db.upsert_tool_call(db_row);
        }
    }

    pub fn abort_session(&self, session_id: &str, reason: &str, secrets: &[String]) {
        let trimmed = session_id.trim();
        if trimmed.is_empty() {
            return;
        }
        let ended = now_ms();
        let (safe_reason, truncated) = sanitize_and_cap(reason, MAX_RESULT_PREVIEW_BYTES, secrets);
        let db_opt = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            for rec in &mut guard.records {
                if rec.status == ToolCallStatus::Running
                    && (rec.session_id == trimmed || rec.sid == trimmed)
                {
                    rec.status = ToolCallStatus::Error;
                    rec.ended_at = Some(ended);
                    rec.duration_ms = Some(ended.saturating_sub(rec.started_at));
                    rec.result_preview = Some(safe_reason.clone());
                    rec.result_truncated = truncated.then_some(true);
                    rec.is_error = Some(true);
                }
            }
            guard.history_db.clone()
        };
        if let Some(db) = db_opt {
            db.abort_session_tool_calls(trimmed, ended, &safe_reason);
        }
    }

    pub fn abort_all(&self, reason: &str, secrets: &[String]) {
        let ended = now_ms();
        let (safe_reason, truncated) = sanitize_and_cap(reason, MAX_RESULT_PREVIEW_BYTES, secrets);
        let db_opt = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            for rec in &mut guard.records {
                if rec.status == ToolCallStatus::Running {
                    rec.status = ToolCallStatus::Error;
                    rec.ended_at = Some(ended);
                    rec.duration_ms = Some(ended.saturating_sub(rec.started_at));
                    rec.result_preview = Some(safe_reason.clone());
                    rec.result_truncated = truncated.then_some(true);
                    rec.is_error = Some(true);
                }
            }
            guard.history_db.clone()
        };
        if let Some(db) = db_opt {
            db.abort_all_tool_calls(ended, &safe_reason);
        }
    }

    pub fn query(
        &self,
        sid: Option<&str>,
        sids: Option<&[String]>,
        status: Option<ToolCallStatus>,
        q: Option<&str>,
        limit: Option<usize>,
        secrets: &[String],
    ) -> Vec<ToolCallRecord> {
        let cap = limit
            .unwrap_or(DEFAULT_TOOL_CALL_LIMIT)
            .clamp(1, MAX_TOOL_CALL_QUERY_LIMIT);

        let db_opt = self.inner.lock().ok().and_then(|g| g.history_db.clone());
        if let Some(db) = db_opt {
            db.flush_sync(Duration::from_millis(60));
            return db.query_tool_calls(sid, sids, status, q, cap, secrets);
        }

        let Ok(guard) = self.inner.lock() else {
            return Vec::new();
        };
        let needle = q.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());

        guard
            .records
            .iter()
            .rev()
            .filter_map(|rec| {
                if let Some(st) = status
                    && rec.status != st
                {
                    return None;
                }
                if let Some(single_sid) = sid
                    && rec.session_id != single_sid
                    && rec.sid != single_sid
                {
                    return None;
                }
                if let Some(sid_list) = sids
                    && !sid_list.is_empty()
                    && !sid_list
                        .iter()
                        .any(|s| rec.session_id == *s || rec.sid == *s)
                {
                    return None;
                }
                let redacted_args = redact_with_secrets(&rec.args, secrets);
                let redacted_res = rec
                    .result_preview
                    .as_ref()
                    .map(|p| redact_with_secrets(p, secrets));
                if let Some(ref n) = needle {
                    let hit = rec.tool.to_lowercase().contains(n)
                        || redacted_args.to_lowercase().contains(n)
                        || redacted_res
                            .as_ref()
                            .is_some_and(|p| p.to_lowercase().contains(n));
                    if !hit {
                        return None;
                    }
                }
                let mut cloned = rec.clone();
                cloned.args = redacted_args;
                cloned.result_preview = redacted_res;
                Some(cloned)
            })
            .take(cap)
            .collect()
    }
}
