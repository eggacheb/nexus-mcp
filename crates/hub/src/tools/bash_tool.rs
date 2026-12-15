use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::config::resolve_shell_spec;

use super::BuiltinToolsEnv;
use super::formatting::{
    check_allowed_keys, fail_result, format_elapsed_ms, lexical_resolve_cross_os, ok_result,
    opt_bool, opt_str, opt_u64_range, req_str, resolve_access_root, resolve_execution_target,
    unwrap_exec_response, validate_tool_path_input,
};
use super::schemas::{DEFAULT_JOB_WAIT_MS, MAX_BASH_TIMEOUT_MS, MIN_BASH_TIMEOUT_MS};

pub(super) async fn exec_bash(env: &BuiltinToolsEnv<'_>, args: &Map<String, Value>) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(
        args,
        &["command", "cwd", "timeout_ms", "kill_on_timeout", "target_id"],
    ) {
        return (fail_result(e), None);
    }
    let command = match req_str(args, "command") {
        Ok(s) => s,
        Err(e) => return (fail_result(e), None),
    };
    let cwd = match opt_str(args, "cwd") {
        Ok(Some(raw)) => match validate_tool_path_input(raw) {
            Ok(s) => Some(s),
            Err(e) => return (fail_result(e), None),
        },
        Ok(None) => None,
        Err(e) => return (fail_result(e), None),
    };
    let timeout_ms = match opt_u64_range(args, "timeout_ms", MIN_BASH_TIMEOUT_MS, MAX_BASH_TIMEOUT_MS)
    {
        Ok(v) => v.unwrap_or(env.config.default_timeout_ms),
        Err(e) => return (fail_result(e), None),
    };
    let kill_on_timeout = match opt_bool(args, "kill_on_timeout") {
        Ok(v) => v.unwrap_or(false),
        Err(e) => return (fail_result(e), None),
    };
    let target_id = match opt_str(args, "target_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };

    let resolved = match resolve_execution_target(env.config, env.session, target_id) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), None),
    };
    let tid = resolved.target_id.clone();
    let dir = lexical_resolve_cross_os(&resolved.root, cwd.as_deref().unwrap_or("."));
    let effective_root = match resolve_access_root(
        &resolved.root,
        &dir,
        &resolved.node_id,
        &env.config.allowed_paths,
        true,
    ) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), tid),
    };

    let shell_spec = if resolved.node_id == "local" {
        serde_json::to_value(resolve_shell_spec(&env.config.shell)).unwrap_or_default()
    } else {
        json!({ "kind": "auto", "program": "" })
    };

    let rpc_timeout = Duration::from_millis(timeout_ms.saturating_add(15_000));
    let resp = match unwrap_exec_response(
        env.router
            .exec(
                &resolved.node_id,
                json!({
                    "op": "bash",
                    "command": command,
                    "root": effective_root,
                    "cwd": dir,
                    "timeout_ms": timeout_ms,
                    "max_output_bytes": env.config.max_output_bytes,
                    "kill_on_timeout": kill_on_timeout,
                    "shell": shell_spec,
                    "policy": env.config.command_policy,
                    "scope": resolved.scope,
                    "session_id": env.session.session_id(),
                }),
                rpc_timeout,
            )
            .await,
    ) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), tid),
    };

    let output = resp.get("output").and_then(Value::as_str).unwrap_or("");
    let body = if output.is_empty() {
        String::new()
    } else {
        format!("\n\n{output}")
    };

    if resp.get("promoted_to_job").and_then(Value::as_bool) == Some(true) {
        let status = resp.get("status").and_then(Value::as_str).unwrap_or("running");
        let job_id = resp.get("job_id").and_then(Value::as_str).unwrap_or("");
        let next_offset = resp.get("next_offset").and_then(Value::as_u64).unwrap_or(0);
        let mut head = vec![
            format!("status: {status}"),
            "promoted_to_job: true".to_string(),
            format!("job_id: {job_id}"),
        ];
        if let Some(el) = resp.get("elapsed_ms").and_then(Value::as_u64) {
            head.push(format!("elapsed: {}", format_elapsed_ms(el)));
        }
        if resp.get("preview_truncated").and_then(Value::as_bool) == Some(true) {
            let total_bytes = resp.get("total_bytes").and_then(Value::as_u64).unwrap_or(0);
            let total_lines = resp.get("total_lines").and_then(Value::as_u64).unwrap_or(0);
            head.push(format!(
                "note: 命令超过 {timeout_ms}ms 已自动转入后台任务继续运行（当前预览已截断，总计 {total_bytes} 字节，共 {total_lines} 行）；用 job_output(job_id=\"{job_id}\", offset=0, wait_ms={DEFAULT_JOB_WAIT_MS}, wait_for_exit=true) 从头分段读取完整输出，或用 job_kill(job_id=\"{job_id}\") 终止；切勿在任务仍在运行时重复启动同一命令"
            ));
        } else {
            head.push(format!(
                "note: 命令超过 {timeout_ms}ms 已自动转入后台任务继续运行；用 job_output(job_id=\"{job_id}\", offset={next_offset}, wait_ms={DEFAULT_JOB_WAIT_MS}, wait_for_exit=true) 续读后续输出，或用 job_kill(job_id=\"{job_id}\") 终止；切勿在任务仍在运行时重复启动同一命令"
            ));
        }
        return (ok_result(format!("{}{body}", head.join("\n"))), tid);
    }

    if resp.get("timed_out").and_then(Value::as_bool) == Some(true) {
        let reason = resp
            .get("terminated_reason")
            .and_then(Value::as_str)
            .unwrap_or("timeout");
        let reason_text = if reason == "timeout_job_limit" {
            "运行中后台任务已达上限，无法转入后台，命令已终止"
        } else {
            "命令已终止"
        };
        let mut head = vec![
            "status: exited".to_string(),
            format!("timed_out: {timeout_ms}ms（{reason_text}）"),
            format!("terminated_reason: {reason}"),
        ];
        if let Some(el) = resp.get("elapsed_ms").and_then(Value::as_u64) {
            head.push(format!("elapsed: {}", format_elapsed_ms(el)));
        }
        if let Some(active_txt) = resp
            .get("active_jobs_text")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            head.push(format!("当前运行中任务（可用 job_kill 终止）：\n{active_txt}"));
        }
        return (ok_result(format!("{}{body}", head.join("\n"))), tid);
    }

    let mut head = vec!["status: exited".to_string()];
    if let Some(code) = resp.get("exit_code").and_then(Value::as_i64) {
        head.push(format!("exit_code: {code}"));
    } else {
        let reason = resp
            .get("terminated_reason")
            .and_then(Value::as_str)
            .unwrap_or("terminated");
        head.push(format!("terminated_reason: {reason}"));
    }
    if let Some(el) = resp.get("elapsed_ms").and_then(Value::as_u64) {
        head.push(format!("elapsed: {}", format_elapsed_ms(el)));
    }
    if let Some(job_id) = resp
        .get("job_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let total_bytes = resp.get("total_bytes").and_then(Value::as_u64).unwrap_or(0);
        let lines_note = resp
            .get("total_lines")
            .and_then(Value::as_u64)
            .map(|l| format!("（共 {l} 行）"))
            .unwrap_or_default();
        head.push(format!("job_id: {job_id}"));
        head.push(format!(
            "truncated: 总计 {total_bytes} 字节{lines_note}，下方仅展示头尾预览；用 job_output(job_id=\"{job_id}\", offset=0) 分段读取完整输出"
        ));
        if resp.get("spill_capped").and_then(Value::as_bool) == Some(true) {
            head.push("spill_capped: 输出已达 10 MB 落盘上限，后续字节已省略".to_string());
        }
    }
    let exited_body = if output.is_empty() {
        "\n\n（无输出）".to_string()
    } else {
        format!("\n\n{output}")
    };
    (ok_result(format!("{}{exited_body}", head.join("\n"))), tid)
}
