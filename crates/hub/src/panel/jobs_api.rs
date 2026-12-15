use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};

use crate::log_store::{redact_with_secrets, sanitize_single_line};
use crate::router::{qualify_job_id, split_namespaced_job_id};

use super::{PanelDeps, collect_config_secrets};
use super::guards::{
    decode_path_segment, get_query_param, panel_json, parse_query_params, parse_write_json,
};

pub(super) async fn handle_jobs_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    let params = parse_query_params(query);

    // 1) GET /api/jobs -> 并发汇聚本机与全部在线远端节点的运行中及近期已完成后台进程
    if method == Method::GET && pathname == "/api/jobs" {
        let include_archives = matches!(
            get_query_param(&params, "includeArchives").map(str::trim),
            Some("1" | "true" | "yes")
        );
        let (targets_map, secrets) = {
            let cfg = deps.config.read().await;
            (cfg.targets.clone(), collect_config_secrets(&cfg))
        };
        let (remote_nodes, _) = deps.node_hub.list_nodes_and_knocks().await;
        let mut nodes_to_query: Vec<(String, String)> =
            vec![("local".to_string(), "本机主控".to_string())];
        for n in remote_nodes {
            if n.online {
                let label = if n.label.trim().is_empty() {
                    n.id.clone()
                } else {
                    n.label
                };
                nodes_to_query.push((n.id, label));
            }
        }

        let router = Arc::clone(&deps.router);
        let tasks = nodes_to_query.into_iter().map(|(node_id, node_label)| {
            let r = Arc::clone(&router);
            async move {
                let res = r
                    .exec(
                        &node_id,
                        json!({ "op": "job_output" }),
                        Duration::from_secs(4),
                    )
                    .await;
                (node_id, node_label, res)
            }
        });

        let results = futures_util::future::join_all(tasks).await;
        let mut merged: Vec<(bool, u64, String, Value)> = Vec::new();

        for (node_id, node_label, res) in results {
            let Ok(resp) = res else {
                continue;
            };
            if resp.get("ok").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            let Some(jobs_arr) = resp.get("jobs").and_then(Value::as_array) else {
                continue;
            };
            for item in jobs_arr {
                let origin = item
                    .get("origin")
                    .and_then(Value::as_str)
                    .unwrap_or("job_start");
                if !include_archives && origin == "output_archive" {
                    continue;
                }
                let raw_jid = item.get("job_id").and_then(Value::as_str).unwrap_or("");
                if raw_jid.is_empty() {
                    continue;
                }
                let qualified_jid = qualify_job_id(&node_id, raw_jid);
                let status = item
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("exited");
                let is_running = status == "running";
                let pid = item.get("pid").and_then(Value::as_u64);
                let exit_code = item.get("exit_code").and_then(Value::as_i64);
                let terminated_reason = item
                    .get("terminated_reason")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let elapsed_ms = item.get("elapsed_ms").and_then(Value::as_u64).unwrap_or(0);
                let started_at_ms = item.get("started_at_ms").and_then(Value::as_u64).unwrap_or(0);
                let total_bytes = item.get("total_bytes").and_then(Value::as_u64).unwrap_or(0);
                let raw_cmd = item
                    .get("command_summary")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let command_summary = redact_with_secrets(raw_cmd, &secrets);
                let cwd = item
                    .get("cwd")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.replace('\\', "/"));
                let scope = item
                    .get("scope")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let session_id = item
                    .get("session_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let (target_id, target_label) = match scope.and_then(|sc| targets_map.get(sc)) {
                    Some(t) => (Some(t.id.clone()), t.label.clone()),
                    None => (None, None),
                };

                merged.push((
                    is_running,
                    started_at_ms,
                    qualified_jid.clone(),
                    json!({
                        "jobId": qualified_jid,
                        "nodeId": node_id,
                        "nodeLabel": node_label,
                        "pid": pid,
                        "origin": origin,
                        "status": status,
                        "exitCode": exit_code,
                        "terminatedReason": terminated_reason,
                        "startedAtMs": started_at_ms,
                        "elapsedMs": elapsed_ms,
                        "totalBytes": total_bytes,
                        "commandSummary": command_summary,
                        "cwd": cwd,
                        "scope": scope,
                        "targetId": target_id,
                        "targetLabel": target_label,
                        "sessionId": session_id,
                    }),
                ));
            }
        }

        // 运行中排最前，其次按启动时间戳倒序（最新在前）
        merged.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| b.2.cmp(&a.2))
        });
        let running_count = merged.iter().filter(|(r, _, _, _)| *r).count();
        let jobs_out: Vec<Value> = merged.into_iter().map(|(_, _, _, v)| v).collect();

        return panel_json(
            StatusCode::OK,
            &json!({
                "runningCount": running_count,
                "jobs": jobs_out,
            }),
        );
    }

    // 2) GET /api/jobs/:id/output?offset=0&maxBytes=65536 -> 控制车道零阻塞增量日志拉取
    if method == Method::GET
        && let Some(rest) = pathname.strip_prefix("/api/jobs/")
        && let Some(raw_id) = rest.strip_suffix("/output")
    {
        let Some(job_id) = decode_path_segment(raw_id) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的任务 ID" }));
        };
        let (routed_node, inner_job_id) = split_namespaced_job_id(&job_id, "local");
        if inner_job_id.is_empty() {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "任务 ID 格式无效" }));
        }
        let offset = match get_query_param(&params, "offset")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None => 0u64,
            Some(raw) => match raw.parse::<u64>() {
                Ok(n) => n,
                Err(_) => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": format!("offset 必须是非负整数，收到：{raw}") }),
                    );
                }
            },
        };
        let max_bytes = match get_query_param(&params, "maxBytes")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None => 65_536u64,
            Some(raw) => match raw.parse::<u64>() {
                Ok(n) => n.clamp(1_024, 262_144),
                Err(_) => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": format!("maxBytes 必须是正整数，收到：{raw}") }),
                    );
                }
            },
        };

        let secrets = {
            let cfg = deps.config.read().await;
            collect_config_secrets(&cfg)
        };

        let resp = match deps
            .router
            .exec(
                routed_node,
                json!({
                    "op": "job_output",
                    "job_id": inner_job_id,
                    "offset": offset,
                    "wait_ms": 0,
                    "max_output_bytes": max_bytes,
                }),
                Duration::from_secs(6),
            )
            .await
        {
            Ok(v) => v,
            Err(e) => {
                let safe = sanitize_single_line(&e, 240, &secrets);
                return panel_json(StatusCode::BAD_GATEWAY, &json!({ "error": safe }));
            }
        };

        if resp.get("ok").and_then(Value::as_bool) != Some(true) {
            let err_raw = resp
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("读取后台任务输出失败");
            let safe = sanitize_single_line(err_raw, 240, &secrets);
            let code = if err_raw.contains("不存在") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            return panel_json(code, &json!({ "error": safe }));
        }

        let qualified_jid = qualify_job_id(
            routed_node,
            resp.get("job_id")
                .and_then(Value::as_str)
                .unwrap_or(inner_job_id),
        );
        let raw_output = resp.get("output").and_then(Value::as_str).unwrap_or("");
        let safe_output = redact_with_secrets(raw_output, &secrets);
        let raw_cmd = resp
            .get("command_summary")
            .and_then(Value::as_str)
            .unwrap_or("");
        let safe_cmd = redact_with_secrets(raw_cmd, &secrets);

        return panel_json(
            StatusCode::OK,
            &json!({
                "jobId": qualified_jid,
                "nodeId": routed_node,
                "pid": resp.get("pid").and_then(Value::as_u64),
                "origin": resp.get("origin").and_then(Value::as_str).unwrap_or("job_start"),
                "commandSummary": safe_cmd,
                "cwd": resp.get("cwd").and_then(Value::as_str).map(|s| s.replace('\\', "/")),
                "scope": resp.get("scope").and_then(Value::as_str),
                "sessionId": resp.get("session_id").and_then(Value::as_str),
                "status": resp.get("status").and_then(Value::as_str).unwrap_or("exited"),
                "exitCode": resp.get("exit_code").and_then(Value::as_i64),
                "terminatedReason": resp.get("terminated_reason").and_then(Value::as_str),
                "startedAtMs": resp.get("started_at_ms").and_then(Value::as_u64).unwrap_or(0),
                "elapsedMs": resp.get("elapsed_ms").and_then(Value::as_u64).unwrap_or(0),
                "output": safe_output,
                "nextOffset": resp.get("next_offset").and_then(Value::as_u64).unwrap_or(offset),
                "totalBytes": resp.get("total_bytes").and_then(Value::as_u64).unwrap_or(0),
                "omittedBytes": resp.get("omitted_bytes").and_then(Value::as_u64).unwrap_or(0),
                "spillCapped": resp.get("spill_capped").and_then(Value::as_bool).unwrap_or(false),
            }),
        );
    }

    // 3) POST /api/jobs/:id/kill -> 终止单个后台进程及其整棵派生进程树
    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/jobs/")
        && let Some(raw_id) = rest.strip_suffix("/kill")
    {
        let _body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(job_id) = decode_path_segment(raw_id) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的任务 ID" }));
        };
        let (routed_node, inner_job_id) = split_namespaced_job_id(&job_id, "local");
        if inner_job_id.is_empty() {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "任务 ID 格式无效" }));
        }

        let secrets = {
            let cfg = deps.config.read().await;
            collect_config_secrets(&cfg)
        };

        let resp = match deps
            .router
            .exec(
                routed_node,
                json!({
                    "op": "job_kill",
                    "job_id": inner_job_id,
                }),
                Duration::from_secs(10),
            )
            .await
        {
            Ok(v) => v,
            Err(e) => {
                let safe = sanitize_single_line(&e, 240, &secrets);
                return panel_json(StatusCode::BAD_GATEWAY, &json!({ "error": safe }));
            }
        };

        if resp.get("ok").and_then(Value::as_bool) != Some(true) {
            let err_raw = resp
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("终止后台任务失败");
            let safe = sanitize_single_line(err_raw, 240, &secrets);
            let code = if err_raw.contains("不存在") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            return panel_json(code, &json!({ "error": safe }));
        }

        let killed = resp.get("killed").and_then(Value::as_bool).unwrap_or(false);
        let qualified_jid = qualify_job_id(routed_node, inner_job_id);
        deps.logs.info(
            "panel.job_kill",
            &[
                ("jobId", json!(qualified_jid)),
                ("node", json!(routed_node)),
                ("killed", json!(killed)),
            ],
        );
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "jobId": qualified_jid,
                "nodeId": routed_node,
                "killed": killed,
                "status": resp.get("status").and_then(Value::as_str).unwrap_or("exited"),
                "exitCode": resp.get("exit_code").and_then(Value::as_i64),
                "terminatedReason": resp.get("terminated_reason").and_then(Value::as_str),
            }),
        );
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个后台进程接口: {pathname}") }),
    )
}
