//! 后台任务：`job_start` 立刻返回 id，进程与输出都由执行器内存管；
//! `job_output` 按字节偏移增量读有界缓冲，结束后可反复查询退出码。
//!
//! 进程事件模型对照 codex exec-server 的 `ExecProcess`/`ExecProcessEvent`/
//! `ProcessOutputChunk` 形状（见 docs/research/codex-reusable-parts.md §2.6），
//! 不引入那个 crate；输出缓冲复用票 03 搬进来的 `head-tail-buffer`。
//! Windows 侧树终止由 `win_job` 的 Job Object 加固。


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
pub use registry::{kill_all_running_jobs, registry};

/// job 输出缓冲与单次读取的缺省字节上限，与配置 maxOutputBytes 默认一致
pub(super) const DEFAULT_JOB_MAX_OUTPUT_BYTES: u64 = 64 * 1024;
/// 运行中后台任务并发上限（只读已完成归档与已退出任务不计入此上限）
pub const MAX_RUNNING_JOBS: usize = 32;
/// 完成任务记录的保留上限；超出时从最早的开始淘汰，防止长时间运行累积内存
pub(super) const MAX_FINISHED_JOBS: usize = 50;
/// 子进程退出后等输出泵收尾的宽限；等不到就不再等（泄漏的孙进程握着管道时
/// 不能一直卡住退出状态），残留输出会在记录淘汰或服务退出时随管道关闭补齐
pub(super) const READER_GRACE_MS: u64 = 500;

/// job_output 短等待上限（30 秒，安全低于云端连接器 HTTP 超时）
pub(super) const MAX_JOB_WAIT_MS: u64 = 30_000;
/// 运行中出现新输出后的合并防抖窗口，避免把刷屏日志拆成几十次零碎返回
pub(super) const WAIT_DEBOUNCE_MS: u64 = 200;
/// 短等待轮询步长
pub(super) const WAIT_POLL_MS: u64 = 20;

fn default_job_max_output_bytes() -> u64 {
    DEFAULT_JOB_MAX_OUTPUT_BYTES
}

/// policy 是命令闸门配置（config.json 的 commandPolicy），缺省时仅内置危险表生效。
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
}

pub(crate) fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 任务概览与上限报错中单条命令摘要的最大字符数
const MAX_COMMAND_SUMMARY_CHARS: usize = 80;

/// 按 AGENTS.md 脱敏规则清洗命令摘要：折叠空白、遮蔽敏感环境变量/参数值/Bearer/URL 内嵌凭证/Authorization，并截断到 80 字符。
pub(crate) fn redact_command_summary(command: &str) -> String {
    let mut tokens: Vec<String> = Vec::new();
    let mut redact_next = false;

    for raw in command.split_whitespace() {
        let lower = raw.to_ascii_lowercase();
        if lower.contains("authorization") {
            tokens.push("[REDACTED]".to_string());
            redact_next = true;
            continue;
        }
        let stripped = lower.trim_matches(|c: char| matches!(c, '"' | '\'' | ':' | ';'));
        if stripped == "bearer" {
            tokens.push(if redact_next {
                "[REDACTED]".to_string()
            } else {
                "Bearer".to_string()
            });
            redact_next = true;
            continue;
        }
        if redact_next {
            tokens.push("[REDACTED]".to_string());
            redact_next = false;
            continue;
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
            tokens.push(raw.to_string());
            redact_next = true;
            continue;
        }
        if let Some(scheme_pos) = raw.find("://") {
            let after_scheme = &raw[scheme_pos + 3..];
            let authority_end = after_scheme
                .find(['/', '?', '#'])
                .unwrap_or(after_scheme.len());
            if let Some(at_pos) = after_scheme[..authority_end].find('@') {
                let prefix = &raw[..scheme_pos + 3];
                let host_rest = &after_scheme[at_pos + 1..];
                tokens.push(format!("{prefix}[REDACTED]@{host_rest}"));
                continue;
            }
        }
        if let Some(eq) = raw.find('=') {
            let key = &raw[..eq];
            let key_lower = key.to_ascii_lowercase();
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
                tokens.push(format!("{key}=[REDACTED]"));
                continue;
            }
        }
        tokens.push(raw.to_string());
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

/// 终止不需要 force/graceful 开关：Windows 侧两侧保险都是硬杀，协议里没有软信号通道。
#[derive(Deserialize)]
pub struct JobKillRequest {
    pub id: u64,
    pub job_id: String,
    #[serde(default)]
    pub scope: Option<String>,
}

/// 任务状态。Running 期间子进程由监控线程盯着；Exited 后只留输出汇聚器、退出码与终止原因。
#[derive(Clone)]
pub(super) enum JobState {
    Running,
    Exited {
        exit_code: Option<i32>,
        terminated_reason: Option<String>,
        elapsed_ms: u64,
    },
}

/// 任务记录。Arc 共享：注册表管生死，监控线程写状态，output() 读输出汇聚器。
pub(super) struct Job {
    pub(super) started_at: Instant,
    pub(super) started_at_ms: u64,
    pub(super) pid: Option<u32>,
    pub(super) origin: &'static str,
    pub(super) command_summary: String,
    pub(super) cwd: Option<String>,
    pub(super) scope: Option<String>,
    pub(super) session_id: Option<String>,
    pub(super) sink: Arc<Mutex<OutputSink>>,
    /// 运行中的子进程；只读已完成归档（如 bash 大输出落盘）为 None
    pub(super) child: Mutex<Option<Child>>,
    /// 输出泵的完成信号（stdout/stderr 各一个），监控线程在宽限内等它们
    pub(super) reader_done: Mutex<Vec<mpsc::Receiver<()>>>,
    pub(super) state: Mutex<JobState>,
    /// 是否由 job_kill 主动树杀（用于在无退出码或树杀时明确标注 terminated_reason: "killed"）
    pub(super) killed: AtomicBool,
    /// 平台受管进程树句柄（Windows JobObject / Unix 进程组 / 其他平台空占位）
    pub(super) job_guard: JobGuard,
}

impl Job {
    /// 杀掉整棵进程树：Windows 优先走 TerminateJobObject；Unix 走独立进程组 killpg；
    /// 仅当句柄未建立或失败时才退回 kill_process_tree 兜底。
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
