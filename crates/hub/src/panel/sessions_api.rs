use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::log_store::redact_with_secrets;
use crate::sessions::{SessionSummary, SessionWebMeta, WebSessionPatch, merge_web_session_meta};

use super::guards::{
    check_unsafe_origin, decode_path_segment, get_query_param, panel_json, parse_query_params,
    parse_write_json,
};
use super::{PanelDeps, collect_effective_secrets};

pub(super) fn redact_web_meta(mut m: SessionWebMeta, secrets: &[String]) -> SessionWebMeta {
    m.web_title = m.web_title.map(|v| redact_with_secrets(&v, secrets));
    m.agent_role = m.agent_role.map(|v| redact_with_secrets(&v, secrets));
    m.web_chat_id = m.web_chat_id.map(|v| redact_with_secrets(&v, secrets));
    m.web_url = m.web_url.map(|v| redact_with_secrets(&v, secrets));
    m.parent_session_id = m.parent_session_id.map(|v| redact_with_secrets(&v, secrets));
    m
}

pub(super) fn redact_session_summary(mut s: SessionSummary, secrets: &[String]) -> SessionSummary {
    s.client_name = s.client_name.map(|v| redact_with_secrets(&v, secrets));
    s.target_id = s.target_id.map(|v| redact_with_secrets(&v, secrets));
    s.meta = redact_web_meta(s.meta, secrets);
    s
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionWithRuntime {
    #[serde(flatten)]
    summary: SessionSummary,
    running_calls: u64,
}

fn redacted_sessions_list(deps: &PanelDeps, secrets: &[String]) -> Vec<SessionWithRuntime> {
    let running_map = deps.tool_calls.running_counts_by_session();
    deps.sessions
        .list_sessions()
        .into_iter()
        .map(|s| {
            let running_calls = running_map.get(&s.session_id).copied().unwrap_or(0);
            SessionWithRuntime {
                summary: redact_session_summary(s, secrets),
                running_calls,
            }
        })
        .collect()
}

fn parse_session_ids_field(body_map: &Map<String, Value>) -> Result<Vec<String>, Response> {
    let Some(arr) = body_map.get("sessionIds").and_then(Value::as_array) else {
        return Err(panel_json(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "sessionIds 必须是非空字符串数组" }),
        ));
    };
    let mut ids = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "sessionIds 中的每一项必须是非空字符串" }),
            ));
        };
        ids.push(s.to_string());
    }
    Ok(ids)
}

pub(super) async fn handle_sessions_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    let secrets = {
        let cfg = deps.config.read().await;
        collect_effective_secrets(&cfg, &deps.logs)
    };

    if method == Method::GET && pathname == "/api/sessions" {
        return panel_json(
            StatusCode::OK,
            &json!({ "sessions": redacted_sessions_list(deps, &secrets) }),
        );
    }

    if method == Method::POST && pathname == "/api/sessions/archive" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let seed_ids = match parse_session_ids_field(&body_map) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let cascade = match body_map.get("cascadeSubagents") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(b)) => *b,
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "cascadeSubagents 必须是布尔值" }),
                );
            }
        };
        let archived_ids = deps.sessions.archive_sessions(&seed_ids, cascade);
        for sid in &archived_ids {
            deps.tool_calls.abort_session(sid, "会话已归档", &secrets);
        }
        let count = archived_ids.len();
        deps.logs
            .info("panel.sessions_archive", &[("count", json!(count))]);
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "archivedIds": archived_ids,
                "count": count,
                "sessions": redacted_sessions_list(deps, &secrets),
            }),
        );
    }

    if method == Method::POST && pathname == "/api/sessions/restore" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let seed_ids = match parse_session_ids_field(&body_map) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let restored_ids = deps.sessions.restore_sessions(&seed_ids);
        let count = restored_ids.len();
        deps.logs
            .info("panel.sessions_restore", &[("count", json!(count))]);
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "restoredIds": restored_ids,
                "count": count,
                "sessions": redacted_sessions_list(deps, &secrets),
            }),
        );
    }

    if method == Method::POST && pathname == "/api/sessions/pin" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let seed_ids = match parse_session_ids_field(&body_map) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let pinned = match body_map.get("pinned") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(b)) => *b,
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "pinned 必须是布尔值" }),
                );
            }
        };
        let updated = deps.sessions.set_sessions_pinned(&seed_ids, pinned);
        deps.logs.info(
            "panel.sessions_pin",
            &[("updated", json!(updated)), ("pinned", json!(pinned))],
        );
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "updated": updated,
                "pinned": pinned,
                "sessions": redacted_sessions_list(deps, &secrets),
            }),
        );
    }

    if method == Method::POST && pathname == "/api/sessions/delete" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let seed_ids = match parse_session_ids_field(&body_map) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let delete_tool_calls = match body_map.get("deleteToolCalls") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(b)) => *b,
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "deleteToolCalls 必须是布尔值" }),
                );
            }
        };
        let expanded = deps
            .history_db
            .expand_session_cluster_ids(&seed_ids, true, false);
        for sid in &expanded {
            deps.tool_calls
                .abort_session(sid, "会话已永久删除", &secrets);
        }
        let deleted = deps.sessions.purge_sessions(&seed_ids, delete_tool_calls);
        if delete_tool_calls {
            deps.tool_calls.remove_sessions(&expanded);
            deps.tool_calls.remove_sessions(&seed_ids);
        }
        deps.logs.info(
            "panel.sessions_delete",
            &[
                ("deleted", json!(deleted)),
                ("deleteToolCalls", json!(delete_tool_calls)),
            ],
        );
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "deleted": deleted,
                "sessions": redacted_sessions_list(deps, &secrets),
            }),
        );
    }

    if method == Method::POST && pathname == "/api/sessions/prune" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let mut pruned = deps.sessions.prune_inactive();
        if let Some(arr) = body_map.get("sessionIds").and_then(Value::as_array) {
            let ids: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            if !ids.is_empty() {
                let archived = deps.sessions.archive_sessions(&ids, true);
                for sid in &archived {
                    deps.tool_calls.abort_session(sid, "会话已归档", &secrets);
                }
                pruned += archived.len();
            }
        }
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "pruned": pruned,
                "sessions": redacted_sessions_list(deps, &secrets),
            }),
        );
    }

    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/sessions/")
        && let Some(raw_sid) = rest.strip_suffix("/target")
    {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(session_id) = decode_path_segment(raw_sid) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的会话 ID" }));
        };
        let target_id: Option<String> = match body_map.get("targetId") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                let t = s.trim();
                (!t.is_empty()).then(|| t.to_string())
            }
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "targetId 必须是字符串或 null" }),
                );
            }
        };
        if let Some(ref tid) = target_id
            && !deps.config.read().await.targets.contains_key(tid)
        {
            return panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("目标不存在: {tid}") }),
            );
        }
        if !deps
            .sessions
            .set_session_target(&session_id, target_id.clone())
        {
            return panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("会话不存在: {session_id}") }),
            );
        }
        let sid_short: String = session_id.chars().take(8).collect();
        deps.logs.info(
            "panel.session_target",
            &[
                ("sid", json!(sid_short)),
                ("targetId", json!(target_id.as_deref().unwrap_or("default"))),
            ],
        );
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "sessionId": session_id,
                "targetId": target_id,
                "sessions": redacted_sessions_list(deps, &secrets),
            }),
        );
    }

    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/sessions/")
        && let Some(raw_sid) = rest.strip_suffix("/meta")
    {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(session_id) = decode_path_segment(raw_sid) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的会话 ID" }));
        };

        let parse_opt_field = |key: &str| -> Result<Option<Option<String>>, Response> {
            match body_map.get(key) {
                None => Ok(None),
                Some(Value::Null) => Ok(Some(None)),
                Some(Value::String(s)) => Ok(Some(Some(s.clone()))),
                Some(_) => Err(panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("{key} 必须是字符串或 null") }),
                )),
            }
        };

        let web_url = match parse_opt_field("webUrl") {
            Ok(v) => v,
            Err(r) => return r,
        };
        let web_chat_id = match parse_opt_field("webChatId") {
            Ok(v) => v,
            Err(r) => return r,
        };
        let web_provider = match parse_opt_field("webProvider") {
            Ok(v) => v,
            Err(r) => return r,
        };
        let web_title = match parse_opt_field("webTitle") {
            Ok(v) => v,
            Err(r) => return r,
        };
        let agent_role = match parse_opt_field("agentRole") {
            Ok(v) => v,
            Err(r) => return r,
        };
        let parent_session_id = match parse_opt_field("parentSessionId") {
            Ok(v) => v,
            Err(r) => return r,
        };
        let is_subagent = match body_map.get("isSubagent") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::Bool(b)) => Some(Some(*b)),
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "isSubagent 必须是布尔值或 null" }),
                );
            }
        };

        let clear = match body_map.get("clear") {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "clear 必须是布尔值" }),
                );
            }
        };

        if clear {
            return match deps.sessions.set_session_meta(&session_id, None) {
                Ok(true) => {
                    let meta = redact_web_meta(
                        deps.sessions.get_session_meta(&session_id).unwrap_or_default(),
                        &secrets,
                    );
                    panel_json(
                        StatusCode::OK,
                        &json!({
                            "ok": true,
                            "sessionId": session_id,
                            "meta": meta,
                            "sessions": redacted_sessions_list(deps, &secrets),
                        }),
                    )
                }
                Ok(false) => panel_json(
                    StatusCode::NOT_FOUND,
                    &json!({ "error": format!("会话不存在: {session_id}") }),
                ),
                Err(e) => panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
            };
        }

        let patch = WebSessionPatch {
            web_url,
            web_chat_id,
            web_provider,
            web_title,
            web_title_auto: None,
            agent_role,
            is_subagent,
            parent_session_id,
        };
        if let Err(e) = merge_web_session_meta(&Default::default(), Some(&patch)) {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e }));
        }
        return match deps.sessions.set_session_meta(&session_id, Some(&patch)) {
            Ok(true) => {
                let meta = redact_web_meta(
                    deps.sessions.get_session_meta(&session_id).unwrap_or_default(),
                    &secrets,
                );
                panel_json(
                    StatusCode::OK,
                    &json!({
                        "ok": true,
                        "sessionId": session_id,
                        "meta": meta,
                        "sessions": redacted_sessions_list(deps, &secrets),
                    }),
                )
            }
            Ok(false) => panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("会话不存在: {session_id}") }),
            ),
            Err(e) => panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        };
    }

    if method == Method::DELETE && let Some(rest) = pathname.strip_prefix("/api/sessions/") {
        if let Err(r) = check_unsafe_origin(headers, deps.panel_port) {
            return r;
        }
        let Some(session_id) = decode_path_segment(rest) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的会话 ID" }));
        };
        let q_params = parse_query_params(query);
        let permanent = matches!(
            get_query_param(&q_params, "permanent").map(str::trim),
            Some("1" | "true" | "yes")
        );

        let existed = if permanent {
            let n = deps
                .sessions
                .purge_sessions(std::slice::from_ref(&session_id), true);
            deps.tool_calls
                .abort_session(&session_id, "会话已永久删除", &secrets);
            deps.tool_calls
                .remove_sessions(std::slice::from_ref(&session_id));
            n > 0
        } else {
            let closed = deps.sessions.close_session(&session_id);
            if closed {
                deps.tool_calls
                    .abort_session(&session_id, "会话已由面板终止", &secrets);
            }
            closed
        };

        if !existed {
            return panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("会话不存在: {session_id}") }),
            );
        }

        let sid_short: String = session_id.chars().take(8).collect();
        deps.logs.info(
            if permanent {
                "panel.session_purged"
            } else {
                "panel.session_closed"
            },
            &[("sid", json!(sid_short)), ("permanent", json!(permanent))],
        );
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "sessionId": session_id,
                "terminated": true,
                "permanent": permanent,
                "sessions": redacted_sessions_list(deps, &secrets),
            }),
        );
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个接口: {pathname}") }),
    )
}
