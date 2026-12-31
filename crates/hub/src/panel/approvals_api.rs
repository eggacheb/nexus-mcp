//! 客户端高危命令弹窗授权面板接口（`GET /api/approvals`、`POST /api/approvals/:id/decide`、`POST /api/approvals/clear-grants`）。

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};

use nexus_executor::PathGrant;
use crate::approvals::{ApprovalDecisionKind, normalize_scope_key_for_node};
use crate::config::save_config_to_path;
use crate::log_store::redact_with_secrets;

use super::guards::{decode_path_segment, is_remote_authenticated, panel_json, parse_write_json};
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
                &json!({ "error": "decision 必须是 allow_once、allow_session、allow_permanent 或 deny" }),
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

        if decision == ApprovalDecisionKind::AllowPermanent {
            if is_remote_authenticated() || deps.is_tenant() {
                return panel_json(
                    StatusCode::FORBIDDEN,
                    &json!({ "error": "远程管理或租户模式禁止永久信任目录写入 config.json，请在本机面板操作" }),
                );
            }
            match deps.approvals.can_persist_approval(&approval_id) {
                Some(true) => {}
                Some(false) => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": "该审批请求不支持永久信任（仅限本机非敏感普通目录），请选择仅允许本次或仅允许本会话" }),
                    );
                }
                None => {
                    return panel_json(
                        StatusCode::NOT_FOUND,
                        &json!({ "error": format!("授权请求 {approval_id} 不存在、已超时或已被处理") }),
                    );
                }
            }
        }
        match deps.approvals.decide_ext(&approval_id, decision, note) {
            Ok(res) => {
                let mut resolved = res.record;
                if let Some(dir) = res.persist_local_dir {
                    let _lock = deps.config_write_lock.lock().await;
                    let mut candidate = deps.config.read().await.clone();
                    let norm_dir = normalize_scope_key_for_node("local", &dir);
                    let exists = candidate.allowed_paths.iter().any(|g| normalize_scope_key_for_node("local", &g.path) == norm_dir);
                    if !exists {
                        candidate.allowed_paths.push(PathGrant { path: dir.clone(), readonly: false, label: Some("永久信任目录".to_string()) });
                        let cfg_path = deps.config_path.clone();
                        let to_save = candidate.clone();
                        let save_res = tokio::task::spawn_blocking(move || save_config_to_path(&cfg_path, &to_save)).await.map_err(|e| format!("配置写盘任务异常: {e}")).and_then(|r| r);
                        if let Err(e) = save_res {
                            deps.logs.warn("panel.approval_permanent_save_err", &[("dir", json!(dir)), ("err", json!(e))]);
                        } else {
                            let mut cfg = deps.config.write().await;
                            *cfg = candidate;
                            deps.logs.info("panel.approval_permanent_allowed", &[("dir", json!(dir))]);
                        }
                    }
                }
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
