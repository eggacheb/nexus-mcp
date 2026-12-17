//! 后台任务：`job_start` 立刻返回 id，进程与输出都由执行器内存管；
//! `job_output` 按字节偏移增量读有界缓冲，结束后可反复查询退出码。

mod handlers;
mod process;
mod registry;
#[cfg(test)]
pub(crate) mod tests;

use std::process::{Child, Command};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;

use serde::Deserialize;

use crate::output_store::OutputSink;

pub(crate) use handlers::PromotedBashJob;
pub use handlers::{handle_kill, handle_output, handle_start};
#[cfg(test)]
pub use registry::JobRegistry;
pub use registry::{
    active_spill_paths, kill_all_running_jobs, registry, running_job_session_ids,
    seed_job_sequence,
};

/// job 输出缓冲与单次读取的缺省字节上限，与配置 maxOutputBytes 默认一致
pub(super) const DEFAULT_JOB_MAX_OUTPUT_BYTES: u64 = 64 * 1024;
/// 运行中后台任务并发上限（只读已完成归档与已退出任务不计入此上限）
pub const MAX_RUNNING_JOBS: usize = 32;
/// 完成任务记录的保留上限；超出时从最早的开始淘汰，防止长时间运行累积内存
pub(super) const MAX_FINISHED_JOBS: usize = 50;
/// 子进程退出后等输出泵收尾的宽限
pub(super) const READER_GRACE_MS: u64 = 500;

/// job_output 短等待上限（30 秒，安全低于云端连接器 HTTP 超时）
pub(super) const MAX_JOB_WAIT_MS: u64 = 30_000;
/// 运行中出现新输出后的合并防抖窗口
pub(super) const WAIT_DEBOUNCE_MS: u64 = 200;
/// 短等待轮询步长
pub(super) const WAIT_POLL_MS: u64 = 20;

fn default_job_max_output_bytes() -> u64 {
    DEFAULT_JOB_MAX_OUTPUT_BYTES
}

/// policy 是命令闸门配置（config.json 的 commandPolicy），缺省时内置策略生效。
#[derive(Deserialize)]
pub struct JobStartRequest {
    pub id: u64,
    pub command: String,
    pub root: String,
    #[serde(default)]
    pub cwd: String,
    pub max_output_bytes: u64,
    pub shell: crate::shell_ops::ShellSpec,
    #[serde(default)]
    pub policy: Option<crate::command_policy::CommandPolicySpec>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub approved_by_user: bool,
}

pub(crate) fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 任务概览与上限报错中单条命令摘要的最大字符数
const MAX_COMMAND_SUMMARY_CHARS: usize = 80;
/// 完整命令无损脱敏后的安全上限（32 KiB 字符）
const MAX_COMMAND_FULL_CHARS: usize = 32_768;

fn redact_single_token(raw: &str, redact_next: &mut bool) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("authorization") {
        *redact_next = true;
        return "[REDACTED]".to_string();
    }
    let stripped = lower.trim_matches(|c: char| matches!(c, '"' | '\'' | ':' | ';'));
    if stripped == "bearer" {
        let out = if *redact_next {
            "[REDACTED]".to_string()
        } else {
            "Bearer".to_string()
        };
        *redact_next = true;
        return out;
    }
    if *redact_next {
        *redact_next = false;
        return "[REDACTED]".to_string();
    }
    if matches!(
        stripped,
        "--token"
            | "--password"
            | "--passwd"
            | "--secret"
            | "--api-key"
            | "--apikey"
            | "--access-token"
            | "--auth"
            | "--user"
            | "-u"
            | "-p"
    ) {
        *redact_next = true;
        return raw.to_string();
    }
    if let Some(scheme_pos) = raw.find("://") {
        let after_scheme = &raw[scheme_pos + 3..];
        let authority_end = after_scheme
            .find(['/', '?', '#', '\'', '"'])
            .unwrap_or(after_scheme.len());
        if let Some(at_pos) = after_scheme[..authority_end].find('@') {
            let prefix = &raw[..scheme_pos + 3];
            let host_rest = &after_scheme[at_pos + 1..];
            return format!("{prefix}[REDACTED]@{host_rest}");
        }
    }
    if let Some(eq) = raw.find('=') {
        let key = &raw[..eq];
        let key_lower = key
            .trim_start_matches(['-', '"', '\''])
            .to_ascii_lowercase();
        let is_sensitive_key = [
            "token",
            "password",
            "passwd",
            "secret",
            "key",
            "auth",
            "credential",
            "cookie",
        ]
        .iter()
        .any(|kw| key_lower.contains(kw));
        if is_sensitive_key {
            let val = &raw[eq + 1..];
            let trailing_quote = if (key.starts_with('"') || val.starts_with('"')) && val.ends_with('"') {
                "\""
            } else if (key.starts_with('\'') || val.starts_with('\'')) && val.ends_with('\'') {
                "'"
            } else {
                ""
            };
            let leading_quote = if !key.starts_with(['"', '\'']) && val.starts_with('"') && val.ends_with('"') {
                "\""
            } else if !key.starts_with(['"', '\'']) && val.starts_with('\'') && val.ends_with('\'') {
                "'"
            } else {
                ""
            };
            return format!("{key}={leading_quote}[REDACTED]{trailing_quote}");
        }
    }
    raw.to_string()
}

/// 保留原始多行结构与缩进的完整命令脱敏（上限 32,768 字符），供面板与抽屉无截断高亮展示。
pub fn redact_command(command: &str) -> String {
    let mut out = String::with_capacity(command.len().min(MAX_COMMAND_FULL_CHARS + 32));
    let mut redact_next = false;
    let mut chars = command.char_indices().peekable();

    while let Some((idx, ch)) = chars.peek().copied() {
        if ch.is_whitespace() {
            out.push(ch);
            chars.next();
        } else {
            let start = idx;
            let mut end = command.len();
            while let Some((i, c)) = chars.peek().copied() {
                if c.is_whitespace() {
                    end = i;
                    break;
                }
                chars.next();
            }
            let token = &command[start..end];
            out.push_str(&redact_single_token(token, &mut redact_next));
        }
    }

    let mut out_chars = out.chars();
    let mut bounded: String = out_chars.by_ref().take(MAX_COMMAND_FULL_CHARS).collect();
    if out_chars.next().is_some() {
        bounded.push_str("\n... [truncated]");
    }
    bounded
}

/// 按脱敏规则清洗单行命令摘要：折叠空白并截断到 80 字符。
pub fn redact_command_summary(command: &str) -> String {
    let mut tokens: Vec<String> = Vec::new();
    let mut redact_next = false;

    for raw in command.split_whitespace() {
        tokens.push(redact_single_token(raw, &mut redact_next));
    }

    let joined = tokens.join(" ");
    let mut chars = joined.chars();
    let mut summary: String = chars.by_ref().take(MAX_COMMAND_SUMMARY_CHARS).collect();
    if chars.next().is_some() {
        summary.push_str("...");
    }
    summary
}

pub(super) fn format_elapsed_brief(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1_000.0)
    }
}

/// 规整可选作用域标识：去除首尾空白，空串视为未传 scope。
pub(super) fn normalize_scope(scope: Option<&str>) -> Option<&str> {
    scope.map(str::trim).filter(|s| !s.is_empty())
}

#[derive(Deserialize)]
pub struct JobOutputRequest {
    pub id: u64,
    #[serde(default)]
    pub job_id: Option<String>,
    pub offset: Option<u64>,
    #[serde(default = "default_job_max_output_bytes")]
    pub max_output_bytes: u64,
    #[serde(default)]
    pub wait_ms: Option<u64>,
    #[serde(default)]
    pub wait_for_exit: bool,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Deserialize)]
pub struct JobKillRequest {
    pub id: u64,
    pub job_id: String,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Clone)]
pub(super) enum JobState {
    Running,
    Exited {
        exit_code: Option<i32>,
        terminated_reason: Option<String>,
        elapsed_ms: u64,
    },
}

pub(super) struct Job {
    pub(super) started_at: Instant,
    pub(super) started_at_ms: u64,
    pub(super) pid: Option<u32>,
    pub(super) origin: &'static str,
    pub(super) command_summary: String,
    pub(super) command: String,
    pub(super) cwd: Option<String>,
    pub(super) scope: Option<String>,
    pub(super) session_id: Option<String>,
    pub(super) sink: Arc<Mutex<OutputSink>>,
    pub(super) child: Mutex<Option<Child>>,
    pub(super) reader_done: Mutex<Vec<mpsc::Receiver<()>>>,
    pub(super) state: Mutex<JobState>,
    pub(super) killed: AtomicBool,
    pub(super) job_guard: JobGuard,
}

impl Job {
    pub(super) fn terminate_tree(&self) {
        if terminate_job_guard(&self.job_guard) {
            return;
        }
        let Ok(mut guard) = self.child.lock() else {
            return;
        };
        if let Some(child) = guard.as_mut() {
            crate::shell_ops::kill_process_tree(child);
        }
    }
}

#[cfg(windows)]
pub(crate) type JobGuard = Option<crate::win_job::JobObject>;
#[cfg(unix)]
pub(crate) type JobGuard = Option<crate::unix_job::UnixProcessGroup>;
#[cfg(not(any(windows, unix)))]
pub(crate) type JobGuard = ();

#[cfg(windows)]
pub(crate) fn spawn_job_child(command: Command) -> std::io::Result<(Child, JobGuard)> {
    crate::win_job::JobObject::spawn_managed(command)
}

#[cfg(unix)]
pub(crate) fn spawn_job_child(command: Command) -> std::io::Result<(Child, JobGuard)> {
    crate::unix_job::UnixProcessGroup::spawn_managed(command)
}

#[cfg(not(any(windows, unix)))]
pub(crate) fn spawn_job_child(mut command: Command) -> std::io::Result<(Child, JobGuard)> {
    Ok((command.spawn()?, ()))
}

#[cfg(windows)]
pub(crate) fn terminate_job_guard(guard: &JobGuard) -> bool {
    guard.as_ref().is_some_and(|job| job.terminate())
}

#[cfg(unix)]
pub(crate) fn terminate_job_guard(guard: &JobGuard) -> bool {
    guard.as_ref().is_some_and(|pg| pg.terminate())
}

#[cfg(not(any(windows, unix)))]
pub(crate) fn terminate_job_guard(_guard: &JobGuard) -> bool {
    false
}
