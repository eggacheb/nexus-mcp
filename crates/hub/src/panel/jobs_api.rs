use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};

use crate::history_db::{PersistedJobRow, make_job_history_key};
use crate::log_store::{redact_with_secrets, sanitize_single_line};
use crate::oauth::now_ms;
use crate::router::{qualify_job_id, split_namespaced_job_id};

use crate::history_db::codec::{MAX_JOB_OUTPUT_STORAGE_BYTES, sanitize_and_cap_for_storage};
use super::{PanelDeps, collect_effective_secrets};
use super::guards::{
    decode_path_segment, get_query_param, panel_json, parse_query_params, parse_write_json,
};

fn slice_utf8_by_offset(full: &str, offset: u64, max_bytes: u64) -> (String, u64, u64) {
    let bytes = full.as_bytes();
    let total = bytes.len() as u64;
    if offset >= total {
        return (String::new(), total, total);
    }
    let mut start = offset as usize;
    while start < bytes.len() && !full.is_char_boundary(start) {
        start += 1;
    }
    let mut end = start.saturating_add(max_bytes as usize).min(bytes.len());
    while end > start && !full.is_char_boundary(end) {
        end -= 1;
    }
    (full[start..end].to_string(), end as u64, total)
}

fn parse_hist_job_token(raw_job_id: &str) -> Option<(&str, &str)> {
    let rest = raw_job_id.strip_prefix("hist~")?;
    rest.split_once('~')
}

pub(super) async fn handle_jobs_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    let params = parse_query_params(query);

    // 1) GET /api/jobs -> 并发汇聚实时节点后台进程 + SQLite history.db 历史归档任务
    if method == Method::GET && pathname == "/api/jobs" {
        let include_archives = matches!(
            get_query_param(&params, "includeArchives").map(str::trim),
            Some("1" | "true" | "yes")
        );
        let (targets_map, secrets) = {
            let cfg = deps.config.read().await;
            (cfg.targets.clone(), collect_effective_secrets(&cfg, &deps.logs))
        };
        let (remote_nodes, _) = deps.node_hub.list_nodes_and_knocks().await;
        let mut nodes_to_query: Vec<(String, String)> = if deps.router.is_local_enabled() {
            vec![("local".to_string(), "本机主控".to_string())]
        } else {
            Vec::new()
        };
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
        deps.history_db.flush_sync(Duration::from_millis(40));
        let db_rows = deps.history_db.query_jobs_history(include_archives, 400);
        let mut db_by_pair: HashMap<(String, String), Vec<&PersistedJobRow>> = HashMap::new();
        for row in &db_rows {
            db_by_pair
                .entry((row.node_id.clone(), row.job_id.clone()))
                .or_default()
                .push(row);
        }

        let mut merged: Vec<(bool, u64, String, Value)> = Vec::new();
        let mut live_pairs: HashMap<(String, String), u64> = HashMap::new();
        let mut need_output_backfill: Vec<(String, String, PersistedJobRow, bool)> = Vec::new();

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
                let (_, inner_jid_str) = split_namespaced_job_id(raw_jid, &node_id);
                let inner_jid = inner_jid_str.to_string();
                let qualified_jid = qualify_job_id(&node_id, &inner_jid);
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
                let started_at_ms = item
                    .get("started_at_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let total_bytes = item.get("total_bytes").and_then(Value::as_u64).unwrap_or(0);
                let raw_cmd_sum = item
                    .get("command_summary")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let raw_cmd_full = item
                    .get("command")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(raw_cmd_sum);
                let command_summary = redact_with_secrets(raw_cmd_sum, &secrets);
                let command_full = redact_with_secrets(raw_cmd_full, &secrets);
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

                live_pairs.insert((node_id.clone(), inner_jid.clone()), started_at_ms);

                let matched_existing = db_by_pair
                    .get(&(node_id.clone(), inner_jid.clone()))
                    .and_then(|rows| {
                        rows.iter()
                            .find(|r| r.started_at_ms.abs_diff(started_at_ms) <= 5_000)
                            .copied()
                    });
                let job_key = matched_existing
                    .map(|r| r.job_key.clone())
                    .unwrap_or_else(|| make_job_history_key(&node_id, &inner_jid, started_at_ms));

                let upsert_row = PersistedJobRow {
                    job_key: job_key.clone(),
                    job_id: inner_jid.clone(),
                    node_id: node_id.clone(),
                    node_label: node_label.clone(),
                    pid,
                    origin: origin.to_string(),
                    status: status.to_string(),
                    exit_code,
                    terminated_reason: terminated_reason.map(String::from),
                    started_at_ms,
                    updated_at_ms: now_ms(),
                    elapsed_ms,
                    total_bytes,
                    omitted_bytes: 0,
                    spill_capped: false,
                    cwd: cwd.clone(),
                    scope: scope.map(String::from),
                    target_id: target_id.clone(),
                    target_label: target_label.clone(),
                    session_id: session_id.map(String::from),
                    command_summary: command_summary.clone(),
                    command: command_full.clone(),
                    output_raw_len: 0,
                    output: None,
                };

                if !is_running
                    && total_bytes > 0
                    && matched_existing
                        .is_none_or(|r| r.status == "running" || r.output_raw_len == 0)
                {
                    let had_running_head = matched_existing
                        .is_some_and(|r| r.status == "running" && r.output_raw_len > 0);
                    need_output_backfill.push((
                        node_id.clone(),
                        inner_jid.clone(),
                        upsert_row,
                        had_running_head,
                    ));
                } else {
                    deps.history_db.upsert_job(upsert_row);
                }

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
                        "command": command_full,
                        "cwd": cwd,
                        "scope": scope,
                        "targetId": target_id,
                        "targetLabel": target_label,
                        "sessionId": session_id,
                    }),
                ));
            }
        }

        // 异步补抓刚刚退出的实时任务完整输出并归档至 history.db（不阻塞当前 /api/jobs 响应）
        if !need_output_backfill.is_empty() {
            let router_bg = Arc::clone(&deps.router);
            let db_bg = Arc::clone(&deps.history_db);
            let secrets_bg = secrets.clone();
            tokio::spawn(async move {
                for (nid, jid, mut row, had_running_head) in need_output_backfill {
                    let mut filled = false;
                    if let Ok(snap) = router_bg
                        .exec(
                            &nid,
                            json!({
                                "op": "job_output",
                                "job_id": jid,
                                "offset": 0,
                                "wait_ms": 0,
                                "max_output_bytes": MAX_JOB_OUTPUT_STORAGE_BYTES,
                            }),
                            Duration::from_secs(4),
                        )
                        .await
                        && snap.get("ok").and_then(Value::as_bool) == Some(true)
                        && let Some(out) = snap.get("output").and_then(Value::as_str)
                        && !out.is_empty()
                    {
                        let capped = sanitize_and_cap_for_storage(
                            out,
                            MAX_JOB_OUTPUT_STORAGE_BYTES,
                            &secrets_bg,
                        )
                        .0;
                        row.output_raw_len = capped.len();
                        row.output = Some(capped);
                        row.omitted_bytes = snap
                            .get("omitted_bytes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        row.spill_capped = snap
                            .get("spill_capped")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        filled = true;
                    }
                    if !filled && had_running_head {
                        row.status = "running".to_string();
                    }
                    db_bg.upsert_job(row);
                }
            });
        }

        // 合并 SQLite 冷历史任务（跨重启保留；若远端节点重启导致 job-1 撞号则自动命名空间化为 hist~<job_key>~<qualified>）
        for row in db_rows {
            let pair = (row.node_id.clone(), row.job_id.clone());
            let base_qualified = qualify_job_id(&row.node_id, &row.job_id);
            let exposed_jid = if let Some(&live_started) = live_pairs.get(&pair) {
                if live_started.abs_diff(row.started_at_ms) <= 5_000 {
                    continue;
                }
                format!("hist~{}~{}", row.job_key, base_qualified)
            } else {
                base_qualified
            };
            let cmd_sum = redact_with_secrets(&row.command_summary, &secrets);
            let cmd_full = if row.command.is_empty() {
                cmd_sum.clone()
            } else {
                redact_with_secrets(&row.command, &secrets)
            };
            merged.push((
                false,
                row.started_at_ms,
                exposed_jid.clone(),
                json!({
                    "jobId": exposed_jid,
                    "nodeId": row.node_id,
                    "nodeLabel": row.node_label,
                    "pid": row.pid,
                    "origin": row.origin,
                    "status": "exited",
                    "exitCode": row.exit_code,
                    "terminatedReason": row.terminated_reason,
                    "startedAtMs": row.started_at_ms,
                    "elapsedMs": row.elapsed_ms,
                    "totalBytes": row.total_bytes,
                    "commandSummary": cmd_sum,
                    "command": cmd_full,
                    "cwd": row.cwd,
                    "scope": row.scope,
                    "targetId": row.target_id,
                    "targetLabel": row.target_label,
                    "sessionId": row.session_id,
                    "fromHistory": true,
                }),
            ));
        }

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

    // 2) GET /api/jobs/:id/output?offset=0&maxBytes=65536 -> 实时进程优先，淘汰/重启后自动回落 SQLite history.db
    if method == Method::GET
        && let Some(rest) = pathname.strip_prefix("/api/jobs/")
        && let Some(raw_id) = rest.strip_suffix("/output")
    {
        let Some(job_id) = decode_path_segment(raw_id) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的任务 ID" }));
        };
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
                Ok(n) => n.clamp(1_024, MAX_JOB_OUTPUT_STORAGE_BYTES as u64),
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
            collect_effective_secrets(&cfg, &deps.logs)
        };

        if let Some((hist_key, orig_qualified)) = parse_hist_job_token(&job_id) {
            let (routed_node, inner_job_id) = split_namespaced_job_id(orig_qualified, "local");
            deps.history_db.flush_sync(Duration::from_millis(40));
            if let Some(row) =
                deps.history_db
                    .get_job_with_output(Some(hist_key), routed_node, inner_job_id)
            {
                return respond_historical_job_output(&job_id, row, offset, max_bytes, &secrets);
            }
            return panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("历史任务记录不存在: {job_id}") }),
            );
        }

        let (routed_node, inner_job_id) = split_namespaced_job_id(&job_id, "local");
        if inner_job_id.is_empty() {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "任务 ID 格式无效" }));
        }

        let live_res = deps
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
            .await;

        match live_res {
            Ok(resp) if resp.get("ok").and_then(Value::as_bool) == Some(true) => {
                let qualified_jid = qualify_job_id(
                    routed_node,
                    resp.get("job_id")
                        .and_then(Value::as_str)
                        .unwrap_or(inner_job_id),
                );
                let raw_output = resp.get("output").and_then(Value::as_str).unwrap_or("");
                let safe_output = redact_with_secrets(raw_output, &secrets);
                let raw_cmd_sum = resp
                    .get("command_summary")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let raw_cmd_full = resp
                    .get("command")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(raw_cmd_sum);
                let safe_cmd_sum = redact_with_secrets(raw_cmd_sum, &secrets);
                let safe_cmd_full = redact_with_secrets(raw_cmd_full, &secrets);
                let started_ms = resp
                    .get("started_at_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);

                let status_str = resp
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("exited");
                let total_bytes_val = resp
                    .get("total_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);

                if offset == 0 || status_str == "exited" {
                    let (node_label, target_id_row, target_label_row) = {
                        let cfg = deps.config.read().await;
                        let nl = if routed_node == "local" {
                            "本机主控".to_string()
                        } else {
                            cfg.nodes
                                .get(routed_node)
                                .map(|n| n.label.clone())
                                .unwrap_or_else(|| routed_node.to_string())
                        };
                        let (tid_r, tlbl_r) = match resp
                            .get("scope")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .and_then(|sc| cfg.targets.get(sc))
                        {
                            Some(t) => (Some(t.id.clone()), t.label.clone()),
                            None => (None, None),
                        };
                        (nl, tid_r, tlbl_r)
                    };
                    deps.history_db.flush_sync(Duration::from_millis(40));
                    let existing_row = deps
                        .history_db
                        .get_job_with_output(None, routed_node, inner_job_id)
                        .filter(|r| r.started_at_ms.abs_diff(started_ms) <= 5_000);
                    let existing_key = existing_row
                        .as_ref()
                        .map(|r| r.job_key.clone())
                        .unwrap_or_else(|| {
                            make_job_history_key(routed_node, inner_job_id, started_ms)
                        });
                    let needs_terminal_backfill = status_str == "exited"
                        && total_bytes_val > 0
                        && existing_row
                            .as_ref()
                            .is_none_or(|r| r.status == "running" || r.output_raw_len == 0);

                    let mut omitted_row = resp
                        .get("omitted_bytes")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let mut spill_capped_row = resp
                        .get("spill_capped")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let mut backfill_failed = false;

                    let capture_out = if offset > 0 {
                        if needs_terminal_backfill {
                            match deps
                                .router
                                .exec(
                                    routed_node,
                                    json!({
                                        "op": "job_output",
                                        "job_id": inner_job_id,
                                        "offset": 0,
                                        "wait_ms": 0,
                                        "max_output_bytes": MAX_JOB_OUTPUT_STORAGE_BYTES,
                                    }),
                                    Duration::from_secs(6),
                                )
                                .await
                            {
                                Ok(snap)
                                    if snap.get("ok").and_then(Value::as_bool) == Some(true)
                                        && snap
                                            .get("output")
                                            .and_then(Value::as_str)
                                            .is_some_and(|s| !s.is_empty()) =>
                                {
                                    let full_out = snap["output"].as_str().unwrap_or("");
                                    omitted_row = snap
                                        .get("omitted_bytes")
                                        .and_then(Value::as_u64)
                                        .unwrap_or(omitted_row);
                                    spill_capped_row = snap
                                        .get("spill_capped")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(spill_capped_row);
                                    Some(
                                        sanitize_and_cap_for_storage(
                                            full_out,
                                            MAX_JOB_OUTPUT_STORAGE_BYTES,
                                            &secrets,
                                        )
                                        .0,
                                    )
                                }
                                _ => {
                                    backfill_failed = true;
                                    None
                                }
                            }
                        } else {
                            None
                        }
                    } else if needs_terminal_backfill
                        && resp
                            .get("next_offset")
                            .and_then(Value::as_u64)
                            .unwrap_or(total_bytes_val)
                            < total_bytes_val
                        && (max_bytes as usize) < MAX_JOB_OUTPUT_STORAGE_BYTES
                    {
                        match deps
                            .router
                            .exec(
                                routed_node,
                                json!({
                                    "op": "job_output",
                                    "job_id": inner_job_id,
                                    "offset": 0,
                                    "wait_ms": 0,
                                    "max_output_bytes": MAX_JOB_OUTPUT_STORAGE_BYTES,
                                }),
                                Duration::from_secs(6),
                            )
                            .await
                        {
                            Ok(snap)
                                if snap.get("ok").and_then(Value::as_bool) == Some(true)
                                    && snap
                                        .get("output")
                                        .and_then(Value::as_str)
                                        .is_some_and(|s| !s.is_empty()) =>
                            {
                                let full_out = snap["output"].as_str().unwrap_or("");
                                omitted_row = snap
                                    .get("omitted_bytes")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(omitted_row);
                                spill_capped_row = snap
                                    .get("spill_capped")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(spill_capped_row);
                                Some(
                                    sanitize_and_cap_for_storage(
                                        full_out,
                                        MAX_JOB_OUTPUT_STORAGE_BYTES,
                                        &secrets,
                                    )
                                    .0,
                                )
                            }
                            _ if !raw_output.is_empty() => Some(
                                sanitize_and_cap_for_storage(
                                    raw_output,
                                    MAX_JOB_OUTPUT_STORAGE_BYTES,
                                    &secrets,
                                )
                                .0,
                            ),
                            _ => None,
                        }
                    } else if !raw_output.is_empty() {
                        Some(
                            sanitize_and_cap_for_storage(
                                raw_output,
                                MAX_JOB_OUTPUT_STORAGE_BYTES,
                                &secrets,
                            )
                            .0,
                        )
                    } else {
                        None
                    };

                    let persisted_status = if backfill_failed
                        && existing_row
                            .as_ref()
                            .is_some_and(|r| r.status == "running" && r.output_raw_len > 0)
                    {
                        "running".to_string()
                    } else {
                        status_str.to_string()
                    };

                    deps.history_db.upsert_job(PersistedJobRow {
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
                        status: persisted_status,
                        exit_code: resp.get("exit_code").and_then(Value::as_i64),
                        terminated_reason: resp
                            .get("terminated_reason")
                            .and_then(Value::as_str)
                            .map(String::from),
                        started_at_ms: started_ms,
                        updated_at_ms: now_ms(),
                        elapsed_ms: resp.get("elapsed_ms").and_then(Value::as_u64).unwrap_or(0),
                        total_bytes: total_bytes_val,
                        omitted_bytes: omitted_row,
                        spill_capped: spill_capped_row,
                        cwd: resp
                            .get("cwd")
                            .and_then(Value::as_str)
                            .map(|s| s.replace('\\', "/")),
                        scope: resp
                            .get("scope")
                            .and_then(Value::as_str)
                            .map(String::from),
                        target_id: target_id_row,
                        target_label: target_label_row,
                        session_id: resp
                            .get("session_id")
                            .and_then(Value::as_str)
                            .map(String::from),
                        command_summary: safe_cmd_sum.clone(),
                        command: safe_cmd_full.clone(),
                        output_raw_len: capture_out.as_ref().map_or(0, String::len),
                        output: capture_out,
                    });
                }

                return panel_json(
                    StatusCode::OK,
                    &json!({
                        "jobId": qualified_jid,
                        "nodeId": routed_node,
                        "pid": resp.get("pid").and_then(Value::as_u64),
                        "origin": resp.get("origin").and_then(Value::as_str).unwrap_or("job_start"),
                        "commandSummary": safe_cmd_sum,
                        "command": safe_cmd_full,
                        "cwd": resp.get("cwd").and_then(Value::as_str).map(|s| s.replace('\\', "/")),
                        "scope": resp.get("scope").and_then(Value::as_str),
                        "sessionId": resp.get("session_id").and_then(Value::as_str),
                        "status": resp.get("status").and_then(Value::as_str).unwrap_or("exited"),
                        "exitCode": resp.get("exit_code").and_then(Value::as_i64),
                        "terminatedReason": resp.get("terminated_reason").and_then(Value::as_str),
                        "startedAtMs": started_ms,
                        "elapsedMs": resp.get("elapsed_ms").and_then(Value::as_u64).unwrap_or(0),
                        "output": safe_output,
                        "nextOffset": resp.get("next_offset").and_then(Value::as_u64).unwrap_or(offset),
                        "totalBytes": resp.get("total_bytes").and_then(Value::as_u64).unwrap_or(0),
                        "omittedBytes": resp.get("omitted_bytes").and_then(Value::as_u64).unwrap_or(0),
                        "spillCapped": resp.get("spill_capped").and_then(Value::as_bool).unwrap_or(false),
                    }),
                );
            }
            live_err => {
                // 实时内存未命中或远端节点离线时回落查询 SQLite history.db
                deps.history_db.flush_sync(Duration::from_millis(40));
                if let Some(row) =
                    deps.history_db
                        .get_job_with_output(None, routed_node, inner_job_id)
                {
                    let qualified_jid = qualify_job_id(routed_node, inner_job_id);
                    return respond_historical_job_output(
                        &qualified_jid,
                        row,
                        offset,
                        max_bytes,
                        &secrets,
                    );
                }
                match live_err {
                    Ok(resp) => {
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
                    Err(e) => {
                        let safe = sanitize_single_line(&e, 240, &secrets);
                        return panel_json(StatusCode::BAD_GATEWAY, &json!({ "error": safe }));
                    }
                }
            }
        }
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
        if parse_hist_job_token(&job_id).is_some() {
            return panel_json(
                StatusCode::OK,
                &json!({
                    "ok": true,
                    "jobId": job_id,
                    "killed": false,
                    "status": "exited",
                }),
            );
        }
        let (routed_node, inner_job_id) = split_namespaced_job_id(&job_id, "local");
        if inner_job_id.is_empty() {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "任务 ID 格式无效" }));
        }

        let secrets = {
            let cfg = deps.config.read().await;
            collect_effective_secrets(&cfg, &deps.logs)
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

fn respond_historical_job_output(
    exposed_jid: &str,
    row: PersistedJobRow,
    offset: u64,
    max_bytes: u64,
    secrets: &[String],
) -> Response {
    let raw_out = row.output.unwrap_or_default();
    let safe_full_out = redact_with_secrets(&raw_out, secrets);
    let (sliced, next_off, stored_len) = slice_utf8_by_offset(&safe_full_out, offset, max_bytes);
    let safe_cmd_sum = redact_with_secrets(&row.command_summary, secrets);
    let safe_cmd_full = if row.command.is_empty() {
        safe_cmd_sum.clone()
    } else {
        redact_with_secrets(&row.command, secrets)
    };
    let omitted = row
        .omitted_bytes
        .max(row.total_bytes.saturating_sub(stored_len));

    panel_json(
        StatusCode::OK,
        &json!({
            "jobId": exposed_jid,
            "nodeId": row.node_id,
            "pid": row.pid,
            "origin": row.origin,
            "commandSummary": safe_cmd_sum,
            "command": safe_cmd_full,
            "cwd": row.cwd,
            "scope": row.scope,
            "sessionId": row.session_id,
            "status": "exited",
            "exitCode": row.exit_code,
            "terminatedReason": row.terminated_reason,
            "startedAtMs": row.started_at_ms,
            "elapsedMs": row.elapsed_ms,
            "output": sliced,
            "nextOffset": next_off,
            "totalBytes": stored_len,
            "omittedBytes": omitted,
            "spillCapped": row.spill_capped,
            "fromHistory": true,
        }),
    )
}
