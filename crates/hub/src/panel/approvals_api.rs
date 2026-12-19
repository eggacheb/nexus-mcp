//! 客户端高危命令弹窗授权面板接口（`GET /api/approvals`、`POST /api/approvals/:id/decide`、`POST /api/approvals/clear-grants`）。

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};

use crate::approvals::ApprovalDecisionKind;
use crate::log_store::redact_with_secrets;

use super::guards::{decode_path_segment, panel_json, parse_write_json};
use super::{PanelDeps, collect_effective_secrets};

pub(super) async fn handle_approvals_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    if method == Method::GET && pathname == "/api/approvals" {
        let secrets = {
            let cfg = deps.config.read().await;
            collect_effective_secrets(&cfg, &deps.logs)
        };
        let (pending, recent, active_grants) = deps.approvals.list_snapshot_redacted(&secrets);
        return panel_json(
            StatusCode::OK,
            &json!({
                "pending": pending,
                "recent": recent,
                "activeGrants": active_grants,
            }),
        );
    }

    if method == Method::POST && pathname == "/api/approvals/clear-grants" {
        let _body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        deps.approvals.clear_all_grants();
        deps.logs.info("panel.approval_grants_cleared", &[]);
        let secrets = {
            let cfg = deps.config.read().await;
            collect_effective_secrets(&cfg, &deps.logs)
        };
        let (pending, recent, active_grants) = deps.approvals.list_snapshot_redacted(&secrets);
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "pending": pending,
                "recent": recent,
                "activeGrants": active_grants,
            }),
        );
    }

    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/approvals/")
        && let Some(raw_id) = rest.strip_suffix("/decide")
    {
        let Some(approval_id) = decode_path_segment(raw_id) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的授权请求 ID" }));
        };
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(dec_str) = body_map.get("decision").and_then(Value::as_str) else {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "decision 必须是 allow_once、allow_session 或 deny" }),
            );
        };
        let Some(decision) = ApprovalDecisionKind::parse_str(dec_str) else {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": format!("不支持的 decision 取值: {dec_str}") }),
            );
        };
        let note = body_map
            .get("note")
            .and_then(Value::as_str)
            .map(String::from);

        match deps.approvals.decide(&approval_id, decision, note) {
            Ok(mut resolved) => {
                let secrets = {
                    let cfg = deps.config.read().await;
                    collect_effective_secrets(&cfg, &deps.logs)
                };
                resolved.command_summary = redact_with_secrets(&resolved.command_summary, &secrets);
                if let Some(ref n) = resolved.note {
                    resolved.note = Some(redact_with_secrets(n, &secrets));
                }
                let (pending, recent, active_grants) =
                    deps.approvals.list_snapshot_redacted(&secrets);
                return panel_json(
                    StatusCode::OK,
                    &json!({
                        "ok": true,
                        "resolved": resolved,
                        "pending": pending,
                        "recent": recent,
                        "activeGrants": active_grants,
                    }),
                );
            }
            Err(e) => {
                return panel_json(StatusCode::NOT_FOUND, &json!({ "error": e }));
            }
        }
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个授权接口: {pathname}") }),
    )
}
