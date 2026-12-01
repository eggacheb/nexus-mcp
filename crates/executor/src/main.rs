//! nexus-mcp 执行器：唯一的命令执行层。
//!
//! 协议：stdin 收单行 JSON 请求，stdout 回单行 JSON 响应，一行一个请求。
//! 请求带自增 id（由协议层 TS 侧分配），响应原样带回 id。

mod command_policy;
mod edit_match;
mod file_lock;
mod fs_ops;
mod glob_search;
mod grep_search;
mod head_tail_buffer;
mod jobs;
mod media_ops;
mod output_store;
mod ripgrep;
mod runtime;
mod sandbox;
mod shell_ops;
mod string;
mod suggest;
#[cfg(unix)]
mod unix_job;
#[cfg(windows)]
mod win_job;

use std::io::{stdin, stdout};
use std::sync::atomic::AtomicBool;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

#[cfg(test)]
use runtime::is_control_request;
#[cfg(test)]
use shell_ops::{
    augment_unix_path, build_shell_command, extract_probed_path, has_pwsh_named_block,
    unix_utf8_lang_fallback, wrap_pwsh_command,
};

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

/// 处理一行请求，返回要写回的响应。独立成纯函数方便测试与 runtime 注入。
/// 先宽松解析拿 id/op：ping 是状态握手，不需要完整字段；
/// 各 op 再做严格反序列化，字段缺失在响应里给出可读错误。
fn handle_request_with_cancel(line: &str, cancel: &AtomicBool) -> Value {
    let parsed: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(err) => return error_response(None, format!("请求解析失败: {err}")),
    };
    let id = parsed.get("id").and_then(Value::as_u64);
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
        _ => error_response(id, "未知 op 或缺少 op"),
    }
}

#[cfg(test)]
pub(crate) fn handle_request(line: &str) -> Value {
    handle_request_with_cancel(line, &AtomicBool::new(false))
}

fn main() {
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
#[path = "main_tests.rs"]
mod tests;
