//! 结构化脱敏日志与环形缓冲 + SQLite `history.db` 压缩归档存储（严守凭据与 `Authorization` 零入日志红线）。

use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::LogLevel;
use crate::history_db::{HistoryDb, LogQueryOutput, PersistedLogRow};
use crate::oauth::now_ms;

const MAX_RING_LINES: usize = 2_000;
const MAX_LOG_FILE_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Clone)]
struct Entry {
    level: LogLevel,
    sid: Option<String>,
    line: String,
}

struct LoggerInner {
    threshold: LogLevel,
    secrets: Vec<String>,
    pinned_secrets: Vec<String>,
    log_dir: Option<PathBuf>,
    history_db: Option<Arc<HistoryDb>>,
    ring: VecDeque<Entry>,
}

impl LoggerInner {
    fn effective_secrets(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(self.secrets.len() + self.pinned_secrets.len());
        out.extend(self.secrets.iter().cloned());
        out.extend(self.pinned_secrets.iter().cloned());
        out
    }
}

pub struct LogStore {
    inner: Mutex<LoggerInner>,
}

fn secret_patterns() -> &'static (Regex, Regex, Regex, Regex, Regex) {
    static PATS: OnceLock<(Regex, Regex, Regex, Regex, Regex)> = OnceLock::new();
    PATS.get_or_init(|| {
        let bearer_re = Regex::new(r"(?i)Bearer\s+[A-Za-z0-9._~+/=-]+").unwrap();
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
        (
            bearer_re,
            token_prefix_re,
            media_link_re,
            kv_secret_re,
            auth_word_re,
        )
    })
}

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
        .map(|c| {
            if c == '\r' || c == '\n' || c == '\t' {
                ' '
            } else {
                c
            }
        })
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
    if val.is_empty() || val.chars().any(|c| c.is_whitespace() || c == '"' || c == '=') {
        format!("{val:?}")
    } else {
        val.to_string()
    }
}

fn extract_sid_from_line(line: &str) -> Option<String> {
    let pos = line.find(" sid=")?;
    let rest = &line[pos + 5..];
    let token = rest.split_whitespace().next()?.trim_matches('"');
    (!token.is_empty()).then(|| token.chars().take(8).collect())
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
                pinned_secrets: Vec::new(),
                log_dir,
                history_db: None,
                ring: VecDeque::with_capacity(MAX_RING_LINES),
            }),
        }
    }

    /// 绑定 SQLite `history.db` 并预热最近日志缓存；启用 SQLite 后停用冗余明文 `nexus-mcp.log` 双写并清理遗留明文日志。
    pub fn attach_history_db(&self, db: Arc<HistoryDb>, seed_logs: &[(LogLevel, String)]) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(ref dir) = guard.log_dir {
                let _ = fs::remove_file(dir.join("nexus-mcp.log"));
                let _ = fs::remove_file(dir.join("nexus-mcp.1.log"));
            }
            let current_entries: Vec<Entry> = guard.ring.drain(..).collect();
            for (lvl, line) in seed_logs {
                if guard.ring.len() >= MAX_RING_LINES {
                    guard.ring.pop_front();
                }
                guard.ring.push_back(Entry {
                    level: *lvl,
                    sid: extract_sid_from_line(line),
                    line: line.clone(),
                });
            }
            for e in current_entries {
                if guard.ring.len() >= MAX_RING_LINES {
                    guard.ring.pop_front();
                }
                guard.ring.push_back(e);
            }
            guard.history_db = Some(db);
        }
    }

    pub fn clear_ring(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.ring.clear();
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

    /// 注册持久固定密钥（如运行期生成的 `local_panel_token`），不会因配置热重载调用 `update_config` 而被清空。
    pub fn add_pinned_secret(&self, secret: String) {
        if secret.trim().is_empty() {
            return;
        }
        if let Ok(mut guard) = self.inner.lock()
            && !guard.pinned_secrets.iter().any(|s| s == &secret)
        {
            guard.pinned_secrets.push(secret);
        }
    }

    pub fn redact(&self, raw: &str) -> String {
        let secrets = self
            .inner
            .lock()
            .map(|g| g.effective_secrets())
            .unwrap_or_default();
        redact_with_secrets(raw, &secrets)
    }

    pub fn summarize(&self, raw: &str, max_chars: usize) -> String {
        let secrets = self
            .inner
            .lock()
            .map(|g| g.effective_secrets())
            .unwrap_or_default();
        sanitize_single_line(raw, max_chars, &secrets)
    }

    pub fn log_event(&self, level: LogLevel, event: &str, fields: &[(&str, Value)]) {
        let (line, safe_event, sid_opt, db_opt, fallback_dir) = {
            let mut guard = match self.inner.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            if level < guard.threshold {
                return;
            }

            let effective_secrets = guard.effective_secrets();
            let ts = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
            let safe_event = sanitize_single_line(event, 64, &effective_secrets);
            let mut sid_found: Option<String> = None;
            let mut kv_parts: Vec<String> = Vec::with_capacity(fields.len());
            for (k, v) in fields {
                if v.is_null() {
                    continue;
                }
                if *k == "sid"
                    && let Some(s) = v.as_str()
                {
                    let clean_sid: String = s.trim().chars().take(8).collect();
                    if !clean_sid.is_empty() {
                        sid_found = Some(clean_sid);
                    }
                }
                let safe_k = sanitize_single_line(k, 40, &effective_secrets);
                let formatted_v = match v {
                    Value::Bool(b) => b.to_string(),
                    Value::Number(n) => n.to_string(),
                    Value::String(s) => {
                        let clean = sanitize_single_line(s, 200, &effective_secrets);
                        format_kv_value(&clean)
                    }
                    other => {
                        let clean = sanitize_single_line(&other.to_string(), 200, &effective_secrets);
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
                sid: sid_found.clone(),
                line: line.clone(),
            });

            let db_opt = guard.history_db.clone();
            let fallback_dir = if db_opt.is_none() {
                guard.log_dir.clone()
            } else {
                None
            };
            (line, safe_event, sid_found, db_opt, fallback_dir)
        };

        if let Some(db) = db_opt {
            db.append_log(PersistedLogRow {
                ts_ms: now_ms(),
                level: level.as_str().to_string(),
                sid: sid_opt,
                event: safe_event,
                line,
            });
        } else if let Some(dir) = fallback_dir {
            append_rolling_file(&dir, &line);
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

    pub fn query(
        &self,
        min_level: Option<LogLevel>,
        limit: Option<usize>,
        q: Option<&str>,
    ) -> Vec<String> {
        self.query_ext(min_level, None, q, None, limit).lines
    }

    pub fn query_ext(
        &self,
        min_level: Option<LogLevel>,
        sids: Option<&[String]>,
        q: Option<&str>,
        after_seq: Option<u64>,
        limit: Option<usize>,
    ) -> LogQueryOutput {
        let (db_opt, secrets) = match self.inner.lock() {
            Ok(g) => (g.history_db.clone(), g.effective_secrets()),
            Err(_) => {
                return LogQueryOutput {
                    lines: Vec::new(),
                    next_seq: 0,
                    cursor_reset: false,
                };
            }
        };

        if let Some(db) = db_opt {
            db.flush_sync(Duration::from_millis(60));
            return db.query_logs(
                min_level,
                sids,
                q,
                after_seq,
                limit.unwrap_or(400).clamp(1, 3_000),
                &secrets,
            );
        }

        let Ok(guard) = self.inner.lock() else {
            return LogQueryOutput {
                lines: Vec::new(),
                next_seq: 0,
                cursor_reset: false,
            };
        };
        let cap = limit.unwrap_or(400).clamp(1, MAX_RING_LINES);
        let needle = q.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
        let short_sids: Option<Vec<String>> = sids.map(|list| {
            list.iter()
                .map(|s| s.chars().take(8).collect::<String>())
                .collect()
        });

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
                if let Some(ref shorts) = short_sids
                    && !shorts.is_empty()
                    && !entry
                        .sid
                        .as_ref()
                        .is_some_and(|es| shorts.iter().any(|s| s == es))
                {
                    return None;
                }
                let redacted = redact_with_secrets(&entry.line, &secrets);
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
        LogQueryOutput {
            lines: matched,
            next_seq: 0,
            cursor_reset: false,
        }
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
        assert!(store.query(None, Some(10), Some("my_super_secret_tok")).is_empty());
        assert!(store.query(None, Some(10), Some("nxp1_abcdef")).is_empty());
    }

    #[test]
    fn pinned_secret_survives_update_config() {
        let store = LogStore::new(LogLevel::Debug, None, vec!["cfg_secret_1".into()]);
        store.add_pinned_secret("pinned_panel_tok_xyz".into());
        store.update_config(LogLevel::Debug, vec!["cfg_secret_2".into()]);
        store.info(
            "panel.test",
            &[
                ("p", json!("leaked pinned_panel_tok_xyz here")),
                ("c", json!("leaked cfg_secret_2 here")),
            ],
        );
        let lines = store.query(None, Some(10), None);
        assert_eq!(lines.len(), 1);
        assert!(!lines[0].contains("pinned_panel_tok_xyz"));
        assert!(!lines[0].contains("cfg_secret_2"));
    }
}
