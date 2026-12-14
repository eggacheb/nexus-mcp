//! 进程内 300 条环形工具调用追踪器（供 WebUI 工作台「工具调用」面板实时展示与过滤）。

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use nexus_executor::truncate_middle_utf8;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::log_store::redact_with_secrets;
use crate::oauth::now_ms;

pub const MAX_TOOL_CALL_RECORDS: usize = 300;
pub const MAX_PREVIEW_BYTES: usize = 4_096;
pub const DEFAULT_TOOL_CALL_LIMIT: usize = 100;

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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallRecord {
    pub id: String,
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
                    if let Some(t) = res.get("text").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                        parts.push(t.to_string());
                    } else if let Some(m) = res.get("mimeType").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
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

impl ToolCallStore {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(StoreInner {
                seq: 0,
                records: VecDeque::with_capacity(MAX_TOOL_CALL_RECORDS),
                index_by_id: HashMap::new(),
            }),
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
        let mut guard = self.inner.lock().expect("ToolCallStore 锁不应中毒");
        guard.seq += 1;
        let id = format!("tc-{}", guard.seq);
        let trimmed_sid = raw_session_id.map(str::trim).unwrap_or("");
        let (session_id, sid) = if trimmed_sid.is_empty() || trimmed_sid == "stdio" {
            ("stdio".to_string(), "stdio".to_string())
        } else {
            let short: String = trimmed_sid.chars().take(8).collect();
            (trimmed_sid.to_string(), short)
        };

        let formatted_args = serde_json::to_string_pretty(arguments).unwrap_or_else(|_| "{}".to_string());
        let (args, args_truncated) = sanitize_and_cap(&formatted_args, MAX_PREVIEW_BYTES, secrets);

        let rec = ToolCallRecord {
            id: id.clone(),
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
            args_truncated: if args_truncated { Some(true) } else { None },
            result_preview: None,
            result_truncated: None,
            is_error: None,
        };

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
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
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

        let (preview, truncated) = sanitize_and_cap(&raw_preview, MAX_PREVIEW_BYTES, secrets);
        rec.status = if is_err {
            ToolCallStatus::Error
        } else {
            ToolCallStatus::Ok
        };
        rec.ended_at = Some(ended);
        rec.duration_ms = Some(dur);
        rec.result_preview = Some(preview);
        rec.result_truncated = if truncated { Some(true) } else { None };
        rec.is_error = Some(is_err);
    }

    pub fn abort_session(&self, session_id: &str, reason: &str, secrets: &[String]) {
        let trimmed = session_id.trim();
        if trimmed.is_empty() {
            return;
        }
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        let ended = now_ms();
        let (safe_reason, truncated) = sanitize_and_cap(reason, MAX_PREVIEW_BYTES, secrets);
        for rec in &mut guard.records {
            if rec.status == ToolCallStatus::Running
                && (rec.session_id == trimmed || rec.sid == trimmed)
            {
                rec.status = ToolCallStatus::Error;
                rec.ended_at = Some(ended);
                rec.duration_ms = Some(ended.saturating_sub(rec.started_at));
                rec.result_preview = Some(safe_reason.clone());
                rec.result_truncated = if truncated { Some(true) } else { None };
                rec.is_error = Some(true);
            }
        }
    }

    pub fn abort_all(&self, reason: &str, secrets: &[String]) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        let ended = now_ms();
        let (safe_reason, truncated) = sanitize_and_cap(reason, MAX_PREVIEW_BYTES, secrets);
        for rec in &mut guard.records {
            if rec.status == ToolCallStatus::Running {
                rec.status = ToolCallStatus::Error;
                rec.ended_at = Some(ended);
                rec.duration_ms = Some(ended.saturating_sub(rec.started_at));
                rec.result_preview = Some(safe_reason.clone());
                rec.result_truncated = if truncated { Some(true) } else { None };
                rec.is_error = Some(true);
            }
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
        let Ok(guard) = self.inner.lock() else {
            return Vec::new();
        };
        let cap = limit.unwrap_or(DEFAULT_TOOL_CALL_LIMIT).clamp(1, MAX_TOOL_CALL_RECORDS);
        let needle = q.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());

        guard
            .records
            .iter()
            .rev()
            .filter(|rec| {
                if let Some(st) = status
                    && rec.status != st
                {
                    return false;
                }
                if let Some(single_sid) = sid
                    && rec.session_id != single_sid
                    && rec.sid != single_sid
                {
                    return false;
                }
                if let Some(sid_list) = sids
                    && !sid_list.is_empty()
                    && !sid_list
                        .iter()
                        .any(|s| rec.session_id == *s || rec.sid == *s)
                {
                    return false;
                }
                if let Some(ref n) = needle {
                    let hit = rec.tool.to_lowercase().contains(n)
                        || rec.args.to_lowercase().contains(n)
                        || rec
                            .result_preview
                            .as_ref()
                            .is_some_and(|p| p.to_lowercase().contains(n));
                    if !hit {
                        return false;
                    }
                }
                true
            })
            .take(cap)
            .map(|rec| {
                let mut cloned = rec.clone();
                cloned.args = redact_with_secrets(&cloned.args, secrets);
                if let Some(ref p) = cloned.result_preview {
                    cloned.result_preview = Some(redact_with_secrets(p, secrets));
                }
                cloned
            })
            .collect()
    }
}
