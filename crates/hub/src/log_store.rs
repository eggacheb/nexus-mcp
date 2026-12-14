//! 结构化脱敏日志与环形缓冲存储（严守 AGENTS.md 凭据与 `Authorization` 零入日志红线）。

use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use chrono::{SecondsFormat, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::LogLevel;

const MAX_RING_LINES: usize = 2_000;
const MAX_LOG_FILE_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Clone)]
struct Entry {
    level: LogLevel,
    line: String,
}

struct LoggerInner {
    threshold: LogLevel,
    secrets: Vec<String>,
    log_dir: Option<PathBuf>,
    ring: VecDeque<Entry>,
}

pub struct LogStore {
    inner: Mutex<LoggerInner>,
}

fn secret_patterns() -> &'static (Regex, Regex, Regex, Regex, Regex) {
    static PATS: OnceLock<(Regex, Regex, Regex, Regex, Regex)> = OnceLock::new();
    PATS.get_or_init(|| {
        let bearer_re = Regex::new(r"(?i)Bearer\s+[A-Za-z0-9._~+/=-]+").unwrap();
        // 不依赖前导 Unicode \b，防止中文或下划线紧贴前缀（如“配对码nxp1_...”）时漏脱敏
        let token_prefix_re = Regex::new(
            r"(?:nexus_(?:at|rt|secret|code|node)_|nxp1_|nxn_|nxs_|nxprobe_|ps_|ksec_)[A-Za-z0-9._~+/=-]+",
        )
        .unwrap();
        let media_link_re = Regex::new(r"/media/[A-Za-z0-9_-]{16,}").unwrap();
        let kv_secret_re = Regex::new(
            r#"(?i)\b([A-Za-z0-9_]*?(?:TOKEN|PASSWORD|SECRET|API_KEY))\s*=\s*(?:"[^"]*"|'[^']*'|[^\s"'&;]+)"#,
        )
        .unwrap();
        let auth_word_re = Regex::new(r"(?i)authorization").unwrap();
        (bearer_re, token_prefix_re, media_link_re, kv_secret_re, auth_word_re)
    })
}

/// 脱敏任意文本：抹除显式注册的 secret（按长度降序优先替换长串）、Bearer 凭据、全部内置令牌前缀、一次性媒体短链及 `Authorization` 字样。
pub fn redact_with_secrets(raw: &str, secrets: &[String]) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let mut out = raw.to_string();
    if !secrets.is_empty() {
        let mut sorted: Vec<&str> = secrets
            .iter()
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .collect();
        sorted.sort_by_key(|s| std::cmp::Reverse(s.len()));
        for sec in sorted {
            if out.contains(sec) {
                out = out.replace(sec, "***");
            }
        }
    }
    let (bearer_re, token_prefix_re, media_link_re, kv_secret_re, auth_word_re) = secret_patterns();
    out = bearer_re.replace_all(&out, "Bearer ***").into_owned();
    out = token_prefix_re.replace_all(&out, "***").into_owned();
    out = media_link_re.replace_all(&out, "/media/***").into_owned();
    out = kv_secret_re.replace_all(&out, "$1=***").into_owned();
    out = auth_word_re.replace_all(&out, "auth-hdr").into_owned();
    out
}

pub fn redact_single(raw: &str, secret: &str) -> String {
    if secret.is_empty() {
        redact_with_secrets(raw, &[])
    } else {
        redact_with_secrets(raw, &[secret.to_string()])
    }
}

pub fn sanitize_single_line(raw: &str, max_chars: usize, secrets: &[String]) -> String {
    let redacted = redact_with_secrets(raw, secrets);
    let collapsed: String = redacted
        .chars()
        .map(|c| if c == '\r' || c == '\n' || c == '\t' { ' ' } else { c })
        .collect();
    let trimmed = collapsed.trim();
    let mut chars = trimmed.chars();
    let mut head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        head.push_str("...");
    }
    head
}

fn format_kv_value(val: &str) -> String {
    if val.is_empty()
        || val
            .chars()
            .any(|c| c.is_whitespace() || c == '"' || c == '=')
    {
        format!("{val:?}")
    } else {
        val.to_string()
    }
}

impl Default for LogStore {
    fn default() -> Self {
        Self::new(LogLevel::Info, None, Vec::new())
    }
}

impl LogStore {
    pub fn new(threshold: LogLevel, log_dir: Option<PathBuf>, secrets: Vec<String>) -> Self {
        let clean_secrets: Vec<String> = secrets
            .into_iter()
            .filter(|s| !s.trim().is_empty())
            .collect();
        Self {
            inner: Mutex::new(LoggerInner {
                threshold,
                secrets: clean_secrets,
                log_dir,
                ring: VecDeque::with_capacity(MAX_RING_LINES),
            }),
        }
    }

    pub fn update_config(&self, threshold: LogLevel, secrets: Vec<String>) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.threshold = threshold;
            guard.secrets = secrets
                .into_iter()
                .filter(|s| !s.trim().is_empty())
                .collect();
        }
    }

    pub fn redact(&self, raw: &str) -> String {
        let secrets = self
            .inner
            .lock()
            .map(|g| g.secrets.clone())
            .unwrap_or_default();
        redact_with_secrets(raw, &secrets)
    }

    pub fn summarize(&self, raw: &str, max_chars: usize) -> String {
        let secrets = self
            .inner
            .lock()
            .map(|g| g.secrets.clone())
            .unwrap_or_default();
        sanitize_single_line(raw, max_chars, &secrets)
    }

    pub fn log_event(&self, level: LogLevel, event: &str, fields: &[(&str, Value)]) {
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        if level < guard.threshold {
            return;
        }

        let ts = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        let safe_event = sanitize_single_line(event, 64, &guard.secrets);
        let mut kv_parts: Vec<String> = Vec::with_capacity(fields.len());
        for (k, v) in fields {
            if v.is_null() {
                continue;
            }
            let safe_k = sanitize_single_line(k, 40, &guard.secrets);
            let formatted_v = match v {
                Value::Bool(b) => b.to_string(),
                Value::Number(n) => n.to_string(),
                Value::String(s) => {
                    let clean = sanitize_single_line(s, 200, &guard.secrets);
                    format_kv_value(&clean)
                }
                other => {
                    let clean = sanitize_single_line(&other.to_string(), 200, &guard.secrets);
                    format_kv_value(&clean)
                }
            };
            kv_parts.push(format!("{safe_k}={formatted_v}"));
        }

        let line = if kv_parts.is_empty() {
            format!("{ts} [{}] [{safe_event}]", level.upper_label())
        } else {
            format!(
                "{ts} [{}] [{safe_event}] {}",
                level.upper_label(),
                kv_parts.join(" ")
            )
        };

        if guard.ring.len() >= MAX_RING_LINES {
            guard.ring.pop_front();
        }
        guard.ring.push_back(Entry {
            level,
            line: line.clone(),
        });

        if let Some(ref dir) = guard.log_dir {
            append_rolling_file(dir, &line);
        }
    }

    pub fn info(&self, event: &str, fields: &[(&str, Value)]) {
        self.log_event(LogLevel::Info, event, fields);
    }

    pub fn warn(&self, event: &str, fields: &[(&str, Value)]) {
        self.log_event(LogLevel::Warn, event, fields);
    }

    pub fn error(&self, event: &str, fields: &[(&str, Value)]) {
        self.log_event(LogLevel::Error, event, fields);
    }

    pub fn debug(&self, event: &str, fields: &[(&str, Value)]) {
        self.log_event(LogLevel::Debug, event, fields);
    }

    pub fn query(&self, min_level: Option<LogLevel>, limit: Option<usize>, q: Option<&str>) -> Vec<String> {
        let Ok(guard) = self.inner.lock() else {
            return Vec::new();
        };
        let cap = limit.unwrap_or(400).clamp(1, MAX_RING_LINES);
        let needle = q.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());

        let mut matched: Vec<String> = guard
            .ring
            .iter()
            .rev()
            .filter_map(|entry| {
                if let Some(lvl) = min_level
                    && entry.level < lvl
                {
                    return None;
                }
                // 先脱敏再做关键字检索，杜绝通过 ?q=<secret_fragment> 逐字符盲注探测动态更新前残留串
                let redacted = redact_with_secrets(&entry.line, &guard.secrets);
                if let Some(ref n) = needle
                    && !redacted.to_lowercase().contains(n)
                {
                    return None;
                }
                Some(redacted)
            })
            .take(cap)
            .collect();
        matched.reverse();
        matched
    }
}

fn append_rolling_file(dir: &Path, line: &str) {
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let active = dir.join("nexus-mcp.log");
    if let Ok(meta) = fs::metadata(&active)
        && meta.len() >= MAX_LOG_FILE_BYTES
    {
        let backup = dir.join("nexus-mcp.1.log");
        let _ = fs::remove_file(&backup);
        let _ = fs::rename(&active, &backup);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&active) {
        let _ = writeln!(f, "{line}");
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastHotswapInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

pub fn read_last_hotswap(log_dir: &Path, secret: &str) -> Option<LastHotswapInfo> {
    let file = log_dir.join("last-hotswap.json");
    let text = fs::read_to_string(file).ok()?;
    let mut info: LastHotswapInfo = serde_json::from_str(&text).ok()?;
    if let Some(ref d) = info.detail {
        info.detail = Some(redact_single(d, secret));
    }
    Some(info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redacts_tokens_bearer_and_authorization_substring() {
        let store = LogStore::new(LogLevel::Debug, None, vec!["my_super_secret_tok".into()]);
        store.info(
            "test.evt",
            &[
                ("hdr", json!("Authorization: Bearer my_super_secret_tok")),
                ("code", json!("nxp1_abcdef12345")),
            ],
        );
        let lines = store.query(None, Some(10), None);
        assert_eq!(lines.len(), 1);
        let line = &lines[0];
        assert!(!line.contains("my_super_secret_tok"));
        assert!(!line.to_lowercase().contains("authorization"));
        assert!(!line.contains("nxp1_abcdef12345"));
        // 验证通过 ?q= 搜索已脱敏凭据片段不会泄露匹配
        assert!(store.query(None, Some(10), Some("my_super_secret_tok")).is_empty());
        assert!(store.query(None, Some(10), Some("nxp1_abcdef")).is_empty());
    }
}
