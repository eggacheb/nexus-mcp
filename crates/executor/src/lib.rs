//! nexus-mcp 执行器：进程内库接口与 stdio 单行 JSON 协议核心。
//!
//! 既可供 `nexus-server`（主控）与 `nexus-node`（轻量客户端节点）在进程内直接调用（零进程间管道开销），
//! 也可经 `nexus-executor` 独立二进制以 stdin/stdout 单行 JSON 模式运行。

mod command_policy;
mod edit_match;
mod file_lock;
mod fs_ops;
mod glob_search;
mod grep_search;
mod head_tail_buffer;
mod jobs;
mod media_ops;
mod node_ops;
mod output_store;
mod redact;
mod ripgrep;
mod runtime;
mod sandbox;
mod shell_ops;
mod string;
mod suggest;
pub mod wire;
#[cfg(unix)]
mod unix_job;
#[cfg(windows)]
mod win_job;

use std::io::{stdin, stdout};
use std::sync::atomic::AtomicBool;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

pub use command_policy::{
    AskHit, CommandPolicySpec, Decision as CommandPolicyDecision, OnUnmatched, TargetPlatform,
    ScriptInspectionContext,
    evaluate_for_platform as evaluate_command_for_platform,
    evaluate_for_platform_with_scripts as evaluate_command_for_platform_with_scripts,
};
pub use grep_search::MAX_GREP_CONTEXT;
pub use jobs::{
    ExecutorInstanceLease, kill_all_running_jobs, kill_running_jobs_matching_scopes,
    running_job_session_ids, seed_job_sequence,
};
pub use redact::{
    redact_command, redact_command_summary, redact_text_with_secrets,
    scrub_boundary_secret_fragments,
};
pub use node_ops::{
    CompiledPathPolicy, PathGrant, VerifiedReadStream, VerifiedWriteStreamTarget,
    commit_verified_write_stream, format_partial_move_failure, open_strict_move_file_for_stream,
    open_verified_file_for_stream, prepare_verified_write_for_stream,
};
pub use output_store::{
    JobOutputStore, init_output_dir, startup_cleanup, sweep_expired_spill_files,
};
pub use shell_ops::ShellSpec;

/// 临时媒体链单文件体积硬上限（40 MiB）
pub const MAX_MEDIA_FILE_BYTES: u64 = media_ops::MAX_MEDIA_BYTES;

/// 纯字节魔数嗅探（PNG / JPEG / GIF / WebP / PDF）
pub fn sniff_media_mime(header: &[u8]) -> Option<&'static str> {
    media_ops::sniff_media_mime(header)
}

/// UTF-8 字符边界安全的中间截断（供协议层与日志摘要复用）
pub fn truncate_middle_utf8(s: &str, max_bytes: usize) -> String {
    string::truncate_middle_utf8(s, max_bytes)
}

pub(crate) fn error_response(id: Option<u64>, message: impl Into<String>) -> Value {
    let raw = message.into();
    let bounded = string::truncate_middle_utf8(&raw, string::MAX_ERROR_BYTES);
    json!({ "id": id, "ok": false, "error": bounded })
}

/// glob/grep 单次返回条目上限的默认值。
pub(crate) fn default_max_results() -> u64 {
    100
}

fn dispatch_typed<T: DeserializeOwned>(
    parsed: Value,
    id: Option<u64>,
    op: &str,
    handler: impl FnOnce(&T) -> Value,
) -> Value {
    match serde_json::from_value::<T>(parsed) {
        Ok(request) => handler(&request),
        Err(err) => error_response(id, format!("{op} 请求字段有误: {err}")),
    }
}

/// 判断已解析的 JSON 请求是否属于快车道（control lane：不阻塞慢命令槽位）。
pub fn is_control_value(parsed: &Value) -> bool {
    match parsed.get("op").and_then(Value::as_str) {
        Some("ping") | Some("job_kill") | Some("list_dir") => true,
        Some("job_output") => {
            let has_job_id = parsed
                .get("job_id")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !has_job_id {
                true
            } else {
                parsed.get("wait_ms").and_then(Value::as_u64) == Some(0)
            }
        }
        _ => false,
    }
}

/// 进程内核心执行入口：直接接收 `serde_json::Value`，可选注入节点级 `CompiledPathPolicy` 与取消信号。
pub fn handle_value_with_policy(
    parsed: Value,
    cancel: &AtomicBool,
    policy: Option<&CompiledPathPolicy>,
) -> Value {
    let id = parsed.get("id").and_then(Value::as_u64);
    if let Some(pol) = policy
        && let Err(denied) = pol.enforce_request(&parsed, id)
    {
        return denied;
    }

    match parsed.get("op").and_then(Value::as_str) {
        Some("ping") => json!({ "id": id, "ok": true, "pong": true }),
        Some("bash") => dispatch_typed::<shell_ops::BashRequest>(parsed, id, "bash", |req| {
            shell_ops::run_bash(req, cancel)
        }),
        Some("read") => dispatch_typed::<fs_ops::ReadRequest>(parsed, id, "read", fs_ops::run_read),
        Some("read_media_bytes") => dispatch_typed::<media_ops::ReadMediaBytesRequest>(
            parsed,
            id,
            "read_media_bytes",
            media_ops::run_read_media_bytes,
        ),
        Some("write") => {
            dispatch_typed::<fs_ops::WriteRequest>(parsed, id, "write", fs_ops::run_write)
        }
        Some("edit") => dispatch_typed::<fs_ops::EditRequest>(parsed, id, "edit", fs_ops::run_edit),
        Some("glob") => {
            dispatch_typed::<fs_ops::GlobRequest>(parsed, id, "glob", fs_ops::run_glob)
        }
        Some("grep") => {
            dispatch_typed::<fs_ops::GrepRequest>(parsed, id, "grep", fs_ops::run_grep)
        }
        Some("job_start") => {
            dispatch_typed::<jobs::JobStartRequest>(parsed, id, "job_start", jobs::handle_start)
        }
        Some("job_output") => {
            dispatch_typed::<jobs::JobOutputRequest>(parsed, id, "job_output", |req| {
                jobs::handle_output(req, cancel)
            })
        }
        Some("job_kill") => {
            dispatch_typed::<jobs::JobKillRequest>(parsed, id, "job_kill", jobs::handle_kill)
        }
        Some("list_dir") => {
            dispatch_typed::<node_ops::ListDirRequest>(parsed, id, "list_dir", |req| {
                node_ops::run_list_dir(req, policy)
            })
        }
        Some("file_copy") => {
            dispatch_typed::<node_ops::FileCopyRequest>(parsed, id, "file_copy", |req| {
                node_ops::run_file_copy(req, cancel)
            })
        }
        Some("file_move_precheck") => dispatch_typed::<node_ops::FileMovePrecheckRequest>(
            parsed,
            id,
            "file_move_precheck",
            node_ops::run_file_move_precheck,
        ),
        Some("file_unlink_verified") => dispatch_typed::<node_ops::FileUnlinkVerifiedRequest>(
            parsed,
            id,
            "file_unlink_verified",
            node_ops::run_file_unlink_verified,
        ),
        _ => error_response(id, "未知 op 或缺少 op"),
    }
}

/// 无额外节点级策略限制的进程内调用入口。
pub fn handle_value_with_cancel(parsed: Value, cancel: &AtomicBool) -> Value {
    handle_value_with_policy(parsed, cancel, None)
}

/// 处理一行 JSON 字符串请求，返回要写回的响应。
pub fn handle_request_with_cancel(line: &str, cancel: &AtomicBool) -> Value {
    let parsed: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(err) => return error_response(None, format!("请求解析失败: {err}")),
    };
    handle_value_with_policy(parsed, cancel, None)
}

#[cfg(test)]
pub(crate) fn handle_request(line: &str) -> Value {
    handle_request_with_cancel(line, &AtomicBool::new(false))
}

/// 标准 stdin/stdout 单行 JSON 模式主循环（供 `nexus-executor` 二进制入口调用）。
pub fn run_stdio_main() {
    output_store::startup_cleanup();
    let stdin = stdin();
    runtime::run(
        stdin.lock(),
        stdout(),
        handle_request_with_cancel,
        jobs::kill_all_running_jobs,
    );
}

#[cfg(test)]
mod main_tests;
