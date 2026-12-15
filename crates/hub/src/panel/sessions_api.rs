use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};

use crate::sessions::{WebSessionPatch, merge_web_session_meta};

use super::{PanelDeps, collect_config_secrets};
use super::guards::{check_unsafe_origin, decode_path_segment, panel_json, parse_write_json};

pub(super) async fn handle_sessions_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    // 11. 会话管理（/api/sessions）
    if method == Method::GET && pathname == "/api/sessions" {
        return panel_json(
            StatusCode::OK,
            &json!({ "sessions": deps.sessions.list_sessions() }),
        );
    }

    if method == Method::POST && pathname == "/api/sessions/prune" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let mut pruned = deps.sessions.prune_inactive();
        if let Some(arr) = body_map.get("sessionIds").and_then(Value::as_array) {
            for item in arr {
                if let Some(sid) = item.as_str().map(str::trim).filter(|s| !s.is_empty())
                    && deps.sessions.terminate_session(sid)
                {
                    pruned += 1;
                }
            }
        }
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "pruned": pruned,
                "sessions": deps.sessions.list_sessions(),
            }),
        );
    }

    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/sessions/")
        && let Some(raw_sid) = rest.strip_suffix("/target")
    {
        let Some(session_id) = decode_path_segment(raw_sid) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的会话 ID" }));
        };
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let target_id: Option<String> = match body_map.get("targetId") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                let t = s.trim();
                if t.is_empty() {
                    None
                } else {
                    Some(t.to_string())
                }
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
                "sessions": deps.sessions.list_sessions(),
            }),
        );
    }

    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/sessions/")
        && let Some(raw_sid) = rest.strip_suffix("/meta")
    {
        let Some(session_id) = decode_path_segment(raw_sid) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的会话 ID" }));
        };
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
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
            match deps.sessions.set_session_meta(&session_id, None) {
                Ok(true) => {
                    let meta = deps.sessions.get_session_meta(&session_id).unwrap_or_default();
                    let sid_short: String = session_id.chars().take(8).collect();
                    deps.logs.info(
                        "panel.session_meta",
                        &[("sid", json!(sid_short)), ("action", json!("clear"))],
                    );
                    return panel_json(
                        StatusCode::OK,
                        &json!({
                            "ok": true,
                            "sessionId": session_id,
                            "meta": meta,
                            "sessions": deps.sessions.list_sessions(),
                        }),
                    );
                }
                Ok(false) => {
                    return panel_json(
                        StatusCode::NOT_FOUND,
                        &json!({ "error": format!("会话不存在: {session_id}") }),
                    );
                }
                Err(e) => return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
            }
        }

        let patch = WebSessionPatch {
            web_url,
            web_chat_id,
            web_provider,
            web_title,
            agent_role,
            is_subagent,
            parent_session_id,
        };
        // 先验证输入合法性，防止不存在会话时跳过格式检查
        if let Err(e) = merge_web_session_meta(&Default::default(), Some(&patch)) {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e }));
        }
        match deps.sessions.set_session_meta(&session_id, Some(&patch)) {
            Ok(true) => {
                let meta = deps.sessions.get_session_meta(&session_id).unwrap_or_default();
                let sid_short: String = session_id.chars().take(8).collect();
                deps.logs.info(
                    "panel.session_meta",
                    &[
                        ("sid", json!(sid_short)),
                        ("provider", json!(meta.web_provider.as_deref().unwrap_or("none"))),
                    ],
                );
                return panel_json(
                    StatusCode::OK,
                    &json!({
                        "ok": true,
                        "sessionId": session_id,
                        "meta": meta,
                        "sessions": deps.sessions.list_sessions(),
                    }),
                );
            }
            Ok(false) => {
                return panel_json(
                    StatusCode::NOT_FOUND,
                    &json!({ "error": format!("会话不存在: {session_id}") }),
                );
            }
            Err(e) => return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        }
    }

    if method == Method::DELETE && let Some(rest) = pathname.strip_prefix("/api/sessions/") {
        if let Err(r) = check_unsafe_origin(headers, deps.panel_port) {
            return r;
        }
        let Some(session_id) = decode_path_segment(rest) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的会话 ID" }));
        };
        if !deps.sessions.terminate_session(&session_id) {
            return panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("会话不存在: {session_id}") }),
            );
        }
        let secrets = {
            let cfg = deps.config.read().await;
            collect_config_secrets(&cfg)
        };
        deps.tool_calls
            .abort_session(&session_id, "会话已由面板终止", &secrets);
        let sid_short: String = session_id.chars().take(8).collect();
        deps.logs
            .info("panel.session_terminated", &[("sid", json!(sid_short))]);
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "sessionId": session_id,
                "terminated": true,
                "sessions": deps.sessions.list_sessions(),
            }),
        );
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个接口: {pathname}") }),
    )
}
