use std::time::Duration;

use nexus_executor::{redact_command, redact_command_summary};
use serde_json::{Map, Value, json};

use crate::config::resolve_shell_spec;
use crate::history_db::{PersistedJobRow, make_job_history_key};
use crate::log_store::redact_with_secrets;
use crate::oauth::now_ms;
use crate::panel::collect_config_secrets;
use crate::router::split_namespaced_job_id;

use super::BuiltinToolsEnv;
use super::command_gate::enforce_hub_command_gate;
use super::formatting::{
    check_allowed_keys, fail_result, format_elapsed_ms, lexical_resolve_cross_os, ok_result,
    opt_bool, opt_str, opt_u64_range, req_str, resolve_access_root, resolve_execution_target,
    unwrap_exec_response, validate_tool_path_input,
};
use super::schemas::{DEFAULT_JOB_WAIT_MS, MAX_JOB_WAIT_MS};

pub(super) async fn exec_job_start(
    env: &BuiltinToolsEnv<'_>,
    args: &Map<String, Value>,
) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(args, &["command", "cwd", "target_id"]) {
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

    let approved_by_user = match enforce_hub_command_gate(
        env,
        "job_start",
        command,
        &resolved,
        &effective_root,
        &dir,
    )
    .await
    {
        Ok(flag) => flag,
        Err(e) => return (fail_result(e), tid),
    };

    let shell_spec = if resolved.node_id == "local" {
        serde_json::to_value(resolve_shell_spec(&env.config.shell)).unwrap_or_default()
    } else {
        json!({ "kind": "auto", "program": "" })
    };

    let started_approx_ms = now_ms();
    let resp = match unwrap_exec_response(
        env.router
            .exec(
                &resolved.node_id,
                json!({
                    "op": "job_start",
                    "command": command,
                    "root": effective_root,
                    "cwd": dir,
                    "max_output_bytes": env.config.max_output_bytes,
                    "shell": shell_spec,
                    "policy": env.config.command_policy,
                    "scope": resolved.scope,
                    "session_id": env.session.session_id(),
                    "approved_by_user": approved_by_user,
                }),
                Duration::from_secs(20),
            )
            .await,
    ) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), tid),
    };

    let job_id = resp.get("job_id").and_then(Value::as_str).unwrap_or("");
    let pid = resp.get("pid").and_then(Value::as_u64).unwrap_or(0);

    if let Some(db) = env.history_db
        && !job_id.is_empty()
    {
        let secrets = collect_config_secrets(env.config);
        let (_, inner_jid) = split_namespaced_job_id(job_id, &resolved.node_id);
        let node_label = if resolved.node_id == "local" {
            "本机主控".to_string()
        } else {
            env.config
                .nodes
                .get(&resolved.node_id)
                .map(|n| n.label.clone())
                .unwrap_or_else(|| resolved.node_id.clone())
        };
        let target_label = tid
            .as_ref()
            .and_then(|t| env.config.targets.get(t))
            .and_then(|t| t.label.clone());
        let now = now_ms();
        db.upsert_job(PersistedJobRow {
            job_key: make_job_history_key(&resolved.node_id, inner_jid, started_approx_ms),
            job_id: inner_jid.to_string(),
            node_id: resolved.node_id.clone(),
            node_label,
            pid: (pid > 0).then_some(pid),
            origin: "job_start".into(),
            status: "running".into(),
            exit_code: None,
            terminated_reason: None,
            started_at_ms: started_approx_ms,
            updated_at_ms: now,
            elapsed_ms: 0,
            total_bytes: 0,
            omitted_bytes: 0,
            spill_capped: false,
            cwd: Some(dir.replace('\\', "/")),
            scope: Some(resolved.scope.clone()),
            target_id: tid.clone(),
            target_label,
            session_id: env.session.session_id(),
            command_summary: redact_with_secrets(&redact_command_summary(command), &secrets),
            command: redact_with_secrets(&redact_command(command), &secrets),
            output: None,
        });
    }

    (
        ok_result(format!(
            "已启动后台任务 {job_id}（pid {pid}）。用 job_output 查看输出与状态。"
        )),
        tid,
    )
}

pub(super) async fn exec_job_output(
    env: &BuiltinToolsEnv<'_>,
    args: &Map<String, Value>,
) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(
        args,
        &["job_id", "offset", "wait_ms", "wait_for_exit", "target_id"],
    ) {
        return (fail_result(e), None);
    }
    let raw_job_id = match opt_str(args, "job_id") {
        Ok(v) => v.map(str::trim).filter(|s| !s.is_empty()),
        Err(e) => return (fail_result(e), None),
    };
    let offset = match opt_u64_range(args, "offset", 0, u64::MAX) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let wait_ms = match opt_u64_range(args, "wait_ms", 0, MAX_JOB_WAIT_MS) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let wait_for_exit = match opt_bool(args, "wait_for_exit") {
        Ok(v) => v.unwrap_or(false),
        Err(e) => return (fail_result(e), None),
    };
    let target_id = match opt_str(args, "target_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };

    let Some(trimmed_jid) = raw_job_id else {
        let resolved = match resolve_execution_target(env.config, env.session, target_id) {
            Ok(r) => r,
            Err(e) => return (fail_result(e), None),
        };
        let tid = resolved.target_id.clone();
        let resp = match unwrap_exec_response(
            env.router
                .exec(
                    &resolved.node_id,
                    json!({
                        "op": "job_output",
                        "max_output_bytes": env.config.max_output_bytes,
                        "scope": resolved.scope,
                    }),
                    Duration::from_secs(15),
                )
                .await,
        ) {
            Ok(v) => v,
            Err(e) => return (fail_result(e), tid),
        };

        let Some(jobs_arr) = resp.get("jobs").and_then(Value::as_array) else {
            return (fail_result("执行器返回的后台任务概览格式异常"), tid);
        };
        if jobs_arr.is_empty() {
            return (ok_result("当前没有运行中或近期已完成的后台任务。"), tid);
        }
        let running_count = resp
            .get("running_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let lines: Vec<String> = jobs_arr
            .iter()
            .map(|item| {
                let jid = item.get("job_id").and_then(Value::as_str).unwrap_or("");
                let st = item.get("status").and_then(Value::as_str).unwrap_or("");
                let el = item.get("elapsed_ms").and_then(Value::as_u64).unwrap_or(0);
                let tb = item.get("total_bytes").and_then(Value::as_u64).unwrap_or(0);
                let cmd = item
                    .get("command_summary")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let exit_detail = if st == "exited" {
                    if let Some(code) = item.get("exit_code").and_then(Value::as_i64) {
                        format!(" (exit={code})")
                    } else if let Some(r) = item.get("terminated_reason").and_then(Value::as_str) {
                        format!(" ({r})")
                    } else {
                        " (terminated)".to_string()
                    }
                } else {
                    String::new()
                };
                format!(
                    "- {jid} | {st}{exit_detail} | 已运行 {} | {tb} 字节 | {cmd}",
                    format_elapsed_ms(el)
                )
            })
            .collect();
        return (
            ok_result(format!(
                "后台任务概览（运行中 {running_count} 个，共 {} 条）：\n{}",
                jobs_arr.len(),
                lines.join("\n")
            )),
            tid,
        );
    };

    let has_explicit_tid = target_id.map(str::trim).is_some_and(|s| !s.is_empty());
    let has_node_prefix = trimmed_jid.contains(':');
    let resolved_opt = match resolve_execution_target(env.config, env.session, target_id) {
        Ok(r) => Some(r),
        Err(e) if has_explicit_tid || !has_node_prefix => return (fail_result(e), None),
        Err(_) => None,
    };
    let fallback_node = resolved_opt
        .as_ref()
        .map(|r| r.node_id.as_str())
        .unwrap_or("local");
    let (routed_node, inner_job_id) = split_namespaced_job_id(trimmed_jid, fallback_node);
    if inner_job_id.is_empty() {
        return (
            fail_result(format!("任务 ID 格式无效: {trimmed_jid:?}")),
            resolved_opt.as_ref().and_then(|r| r.target_id.clone()),
        );
    }
    let tid = resolved_opt.as_ref().and_then(|r| r.target_id.clone());

    let effective_scope = resolved_opt
        .as_ref()
        .filter(|r| r.node_id == routed_node)
        .map(|r| r.scope.clone());

    let effective_wait = wait_ms.unwrap_or(DEFAULT_JOB_WAIT_MS);
    let mut payload = json!({
        "op": "job_output",
        "job_id": inner_job_id,
        "wait_ms": effective_wait,
        "wait_for_exit": wait_for_exit,
        "max_output_bytes": env.config.max_output_bytes,
    });
    if let Some(obj) = payload.as_object_mut() {
        if let Some(off) = offset {
            obj.insert("offset".into(), json!(off));
        }
        if let Some(sc) = effective_scope {
            obj.insert("scope".into(), json!(sc));
        }
    }

    let resp = match unwrap_exec_response(
        env.router
            .exec(
                routed_node,
                payload,
                Duration::from_millis(effective_wait.saturating_add(15_000)),
            )
            .await,
    ) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), tid),
    };

    let status = resp.get("status").and_then(Value::as_str).unwrap_or("exited");
    let raw_out = resp.get("output").and_then(Value::as_str).unwrap_or("");

    if let Some(db) = env.history_db {
        let secrets = collect_config_secrets(env.config);
        let started_ms = resp
            .get("started_at_ms")
            .and_then(Value::as_u64)
            .filter(|&t| t > 0)
            .unwrap_or_else(now_ms);
        let existing_key = db
            .get_job_with_output(None, routed_node, inner_job_id)
            .filter(|row| row.started_at_ms.abs_diff(started_ms) <= 5_000)
            .map(|row| row.job_key)
            .unwrap_or_else(|| make_job_history_key(routed_node, inner_job_id, started_ms));
        let node_label = if routed_node == "local" {
            "本机主控".to_string()
        } else {
            env.config
                .nodes
                .get(routed_node)
                .map(|n| n.label.clone())
                .unwrap_or_else(|| routed_node.to_string())
        };
        let scope_str = resp
            .get("scope")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let (target_id_row, target_label_row) = match scope_str
            .as_deref()
            .and_then(|sc| env.config.targets.get(sc))
        {
            Some(t) => (Some(t.id.clone()), t.label.clone()),
            None => (tid.clone(), None),
        };
        let cmd_sum = resp
            .get("command_summary")
            .and_then(Value::as_str)
            .unwrap_or("");
        let cmd_full = resp
            .get("command")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(cmd_sum);
        let capture_out = if offset.unwrap_or(0) == 0 && !raw_out.is_empty() {
            Some(redact_with_secrets(raw_out, &secrets))
        } else {
            None
        };
        db.upsert_job(PersistedJobRow {
            job_key: existing_key,
            job_id: inner_job_id.to_string(),
            node_id: routed_node.to_string(),
            node_label,
            pid: resp.get("pid").and_then(Value::as_u64),
            origin: resp
                .get("origin")
                .and_then(Value::as_str)
                .unwrap_or("job_start")
                .to_string(),
            status: status.to_string(),
            exit_code: resp.get("exit_code").and_then(Value::as_i64),
            terminated_reason: resp
                .get("terminated_reason")
                .and_then(Value::as_str)
                .map(String::from),
            started_at_ms: started_ms,
            updated_at_ms: now_ms(),
            elapsed_ms: resp.get("elapsed_ms").and_then(Value::as_u64).unwrap_or(0),
            total_bytes: resp.get("total_bytes").and_then(Value::as_u64).unwrap_or(0),
            omitted_bytes: resp
                .get("omitted_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            spill_capped: resp
                .get("spill_capped")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            cwd: resp
                .get("cwd")
                .and_then(Value::as_str)
                .map(|s| s.replace('\\', "/")),
            scope: scope_str,
            target_id: target_id_row,
            target_label: target_label_row,
            session_id: resp
                .get("session_id")
                .and_then(Value::as_str)
                .map(String::from),
            command_summary: redact_with_secrets(cmd_sum, &secrets),
            command: redact_with_secrets(cmd_full, &secrets),
            output: capture_out,
        });
    }

    let display_jid = resp
        .get("job_id")
        .and_then(Value::as_str)
        .unwrap_or(trimmed_jid);
    let mut head = vec![format!("status: {status}"), format!("job_id: {display_jid}")];
    if let Some(code) = resp.get("exit_code").and_then(Value::as_i64) {
        head.push(format!("exit_code: {code}"));
    }
    if let Some(reason) = resp
        .get("terminated_reason")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        head.push(format!("terminated_reason: {reason}"));
    } else if status == "exited" && resp.get("exit_code").is_none_or(Value::is_null) {
        head.push("terminated_reason: terminated".to_string());
    }
    if let Some(el) = resp.get("elapsed_ms").and_then(Value::as_u64) {
        head.push(format!("elapsed: {}", format_elapsed_ms(el)));
    }
    let total_bytes = resp.get("total_bytes").and_then(Value::as_u64).unwrap_or(0);
    let next_offset = resp.get("next_offset").and_then(Value::as_u64).unwrap_or(0);
    if status == "exited" {
        head.push(format!("total_bytes: {total_bytes}"));
    }
    if resp.get("spill_capped").and_then(Value::as_bool) == Some(true) {
        head.push("spill_capped: 输出已达 10 MB 落盘上限，后续字节已省略".to_string());
    }

    let body = if raw_out.is_empty() && status == "running" {
        if effective_wait == 0 {
            "（暂无新输出；可传 wait_ms 或 wait_for_exit: true 等待任务进展，避免高频空轮询）"
        } else {
            "（暂无新输出）"
        }
    } else if raw_out.is_empty() && status == "exited" {
        if total_bytes == 0 {
            "（无输出）"
        } else {
            "（已读至输出末尾）"
        }
    } else {
        raw_out
    };

    let mut text = format!("{}\n\n{body}", head.join("\n"));
    let remain = total_bytes.saturating_sub(next_offset);
    if status == "running" || next_offset < total_bytes {
        text.push_str(&format!(
            "\n\n[已读 {next_offset} / {total_bytes} 字节，剩余约 {remain} 字节；下次调用用 offset={next_offset} 继续读取]"
        ));
    }
    (ok_result(text), tid)
}

pub(super) async fn exec_job_kill(
    env: &BuiltinToolsEnv<'_>,
    args: &Map<String, Value>,
) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(args, &["job_id", "target_id"]) {
        return (fail_result(e), None);
    }
    let raw_job_id = match req_str(args, "job_id") {
        Ok(s) => s.trim(),
        Err(e) => return (fail_result(e), None),
    };
    let target_id = match opt_str(args, "target_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };

    let has_explicit_tid = target_id.map(str::trim).is_some_and(|s| !s.is_empty());
    let has_node_prefix = raw_job_id.contains(':');
    let resolved_opt = match resolve_execution_target(env.config, env.session, target_id) {
        Ok(r) => Some(r),
        Err(e) if has_explicit_tid || !has_node_prefix => return (fail_result(e), None),
        Err(_) => None,
    };
    let fallback_node = resolved_opt
        .as_ref()
        .map(|r| r.node_id.as_str())
        .unwrap_or("local");
    let (routed_node, inner_job_id) = split_namespaced_job_id(raw_job_id, fallback_node);
    if inner_job_id.is_empty() {
        return (
            fail_result(format!("任务 ID 格式无效: {raw_job_id:?}")),
            resolved_opt.as_ref().and_then(|r| r.target_id.clone()),
        );
    }
    let tid = resolved_opt.as_ref().and_then(|r| r.target_id.clone());
    let effective_scope = resolved_opt
        .as_ref()
        .filter(|r| r.node_id == routed_node)
        .map(|r| r.scope.clone());

    let mut payload = json!({
        "op": "job_kill",
        "job_id": inner_job_id,
    });
    if let Some(sc) = effective_scope
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("scope".into(), json!(sc));
    }

    let resp = match unwrap_exec_response(
        env.router
            .exec(routed_node, payload, Duration::from_secs(15))
            .await,
    ) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), tid),
    };

    let killed = resp.get("killed").and_then(Value::as_bool).unwrap_or(false);
    let status = resp.get("status").and_then(Value::as_str).unwrap_or("exited");
    let display_jid = resp
        .get("job_id")
        .and_then(Value::as_str)
        .unwrap_or(raw_job_id);
    let exit_code = resp.get("exit_code").and_then(Value::as_i64);
    let term_reason = resp
        .get("terminated_reason")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let elapsed_ms_resp = resp.get("elapsed_ms").and_then(Value::as_u64);

    if let Some(db) = env.history_db {
        db.flush_sync(Duration::from_millis(50));
        if let Some(mut row) = db.get_job_with_output(None, routed_node, inner_job_id) {
            let now = now_ms();
            row.status = "exited".to_string();
            if exit_code.is_some() {
                row.exit_code = exit_code;
            }
            let effective_reason = term_reason.or(if killed {
                Some("killed")
            } else if row.exit_code.is_none() {
                Some("terminated")
            } else {
                None
            });
            if let Some(r) = effective_reason {
                row.terminated_reason = Some(r.to_string());
            }
            row.updated_at_ms = now;
            row.elapsed_ms = row
                .elapsed_ms
                .max(elapsed_ms_resp.unwrap_or_else(|| now.saturating_sub(row.started_at_ms)));
            row.output = None;
            db.upsert_job(row);
        }
    }

    let mut head = vec![
        format!("killed: {killed}"),
        format!("status: {status}"),
        format!("job_id: {display_jid}"),
    ];
    if let Some(code) = exit_code {
        head.push(format!("exit_code: {code}"));
    }
    if let Some(r) = term_reason {
        head.push(format!("terminated_reason: {r}"));
    } else if killed {
        head.push("terminated_reason: killed".to_string());
    } else if status == "exited" && exit_code.is_none() {
        head.push("terminated_reason: terminated".to_string());
    }

    let detail = if let Some(code) = exit_code {
        format!("exit_code: {code}")
    } else {
        format!("terminated_reason: {}", term_reason.unwrap_or("terminated"))
    };
    let note = if killed {
        format!("已终止 {display_jid} 的进程树。用 job_output 确认退出状态。")
    } else {
        format!("{display_jid} 已经结束（{detail}），无需终止。")
    };
    (ok_result(format!("{}\n\n{note}", head.join("\n"))), tid)
}
