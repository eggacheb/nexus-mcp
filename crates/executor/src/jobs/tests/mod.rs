//! job_start / job_output / job_kill 注册表级测试。每个测试用独立 JobRegistry，
//! 与全局注册表（handle_request 路径）互不干扰；需要 Git Bash。

mod kill_wait_and_redact;
mod output_and_eviction;
mod scope_and_metadata;


use crate::jobs::{JobKillRequest, JobOutputRequest, JobRegistry, JobStartRequest};
use crate::shell_ops::ShellSpec;
use serde_json::Value;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

/// 真实 spawn bash 的测试（jobs_tests 与 main_tests）共享本锁串行执行，
/// 避免 cargo 默认并行跑测试把 Windows 进程创建压满、拖垮时序断言。
static SPAWN_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

pub(crate) fn spawn_lock() -> std::sync::MutexGuard<'static, ()> {
    SPAWN_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(windows)]
pub(crate) fn find_windows_git_bash() -> Option<String> {
    if let Ok(override_path) = std::env::var("NEXUS_GIT_BASH") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            return Path::new(trimmed).exists().then(|| trimmed.to_string());
        }
    }
    let default_path = Path::new(r"C:\Program Files\Git\bin\bash.exe");
    if default_path.exists() {
        return Some(default_path.to_string_lossy().into_owned());
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            if dir.join("git.exe").exists() {
                for candidate in [
                    dir.join("bash.exe"),
                    dir.join("..").join("bin").join("bash.exe"),
                    dir.join("..").join("..").join("bin").join("bash.exe"),
                    dir.join("..").join("usr").join("bin").join("bash.exe"),
                ] {
                    if candidate.exists() {
                        return Some(candidate.to_string_lossy().into_owned());
                    }
                }
            }
            let lower = dir.to_string_lossy().replace('/', "\\").to_lowercase();
            if !lower.contains(r"\windows\system32") && !lower.contains(r"\windows\syswow64") {
                let direct = dir.join("bash.exe");
                if direct.exists() {
                    return Some(direct.to_string_lossy().into_owned());
                }
            }
        }
    }
    None
}

pub(super) fn test_shell() -> (&'static str, String) {
    #[cfg(windows)]
    {
        let path = find_windows_git_bash()
            .expect("本测试需要 Git Bash（未在默认路径或 PATH 中找到，可设置 NEXUS_GIT_BASH）");
        ("git-bash", path)
    }
    #[cfg(not(windows))]
    {
        for (kind, path) in [("zsh", "/bin/zsh"), ("bash", "/bin/bash")] {
            if Path::new(path).exists() {
                return (kind, path.into());
            }
        }
        panic!("本测试需要 /bin/zsh 或 /bin/bash");
    }
}

pub(super) fn start_request(command: &str, max_output_bytes: u64) -> JobStartRequest {
    start_request_with_scope(command, max_output_bytes, None)
}

pub(super) fn start_request_with_scope(
    command: &str,
    max_output_bytes: u64,
    scope: Option<&str>,
) -> JobStartRequest {
    let (kind, program) = test_shell();
    JobStartRequest {
        id: 1,
        command: command.into(),
        root: env!("CARGO_MANIFEST_DIR").into(),
        cwd: env!("CARGO_MANIFEST_DIR").into(),
        max_output_bytes,
        shell: ShellSpec {
            kind: kind.into(),
            program,
        },
        policy: None,
        scope: scope.map(String::from),
        session_id: None,
        approved_by_user: false,
    }
}

pub(super) fn output_request(job_id: &str, offset: Option<u64>, max_output_bytes: u64) -> JobOutputRequest {
    output_request_with_scope(Some(job_id), offset, max_output_bytes, None)
}

pub(super) fn output_request_with_scope(
    job_id: Option<&str>,
    offset: Option<u64>,
    max_output_bytes: u64,
    scope: Option<&str>,
) -> JobOutputRequest {
    JobOutputRequest {
        id: 2,
        job_id: job_id.map(String::from),
        offset,
        max_output_bytes,
        wait_ms: None,
        wait_for_exit: false,
        tail_only: false,
        scope: scope.map(String::from),
    }
}

pub(super) fn kill_request(job_id: &str) -> JobKillRequest {
    kill_request_with_scope(job_id, None)
}

pub(super) fn kill_request_with_scope(job_id: &str, scope: Option<&str>) -> JobKillRequest {
    JobKillRequest {
        id: 3,
        job_id: job_id.into(),
        scope: scope.map(String::from),
    }
}

/// 轮询直到任务退出，返回最后的 job_output 响应
pub(super) fn wait_exited(registry: &mut JobRegistry, job_id: &str, max_bytes: u64, timeout_ms: u64) -> Value {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        let response = registry.output(&output_request(job_id, None, max_bytes));
        if response["status"] == "exited" {
            return response;
        }
        assert!(
            Instant::now() < deadline,
            "任务在 {timeout_ms}ms 内没有退出: {response}"
        );
        thread::sleep(Duration::from_millis(30));
    }
}

/// 从 job_output 文本推进 next_offset 直到读完（含省略标注跳转），返回非空页文本
pub(super) fn read_to_end(registry: &mut JobRegistry, job_id: &str, max_bytes: u64) -> Vec<String> {
    let mut pages = Vec::new();
    let mut offset = 0u64;
    for _ in 0..8 {
        let response = registry.output(&output_request(job_id, Some(offset), max_bytes));
        assert_eq!(response["ok"], Value::Bool(true));
        let next = response["next_offset"].as_u64().expect("next_offset");
        let text = response["output"].as_str().expect("output").to_string();
        let no_progress = next == offset;
        if !no_progress || !text.is_empty() {
            pages.push(text);
        }
        if no_progress {
            break;
        }
        offset = next;
    }
    pages
}
