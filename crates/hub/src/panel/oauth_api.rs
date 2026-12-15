use std::sync::Arc;

use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};

use super::{PanelDeps, collect_config_secrets};
use super::guards::{check_unsafe_origin, check_unsafe_write, decode_path_segment, panel_json};

pub(super) async fn handle_oauth_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    headers: &HeaderMap,
) -> Response {
    // 8. OAuth 配对窗口与客户端管理
    if method == Method::POST && pathname == "/api/pairing/open" {
        if let Err(r) = check_unsafe_write(headers, deps.panel_port) {
            return r;
        }
        let pairing = deps.oauth.open_pairing_window(None);
        deps.logs.info(
            "panel.pairing",
            &[("action", json!("open")), ("openUntil", json!(pairing.open_until))],
        );
        let mut st = deps.status_payload().await;
        if let Some(obj) = st.as_object_mut()
            && let Ok(Value::Object(p_obj)) = serde_json::to_value(&pairing)
        {
            for (k, v) in p_obj {
                obj.insert(k, v);
            }
        }
        return panel_json(StatusCode::OK, &st);
    }

    if method == Method::POST && pathname == "/api/pairing/lock" {
        if let Err(r) = check_unsafe_write(headers, deps.panel_port) {
            return r;
        }
        let pairing = deps.oauth.lock_pairing();
        deps.logs
            .info("panel.pairing", &[("action", json!("lock"))]);
        let mut st = deps.status_payload().await;
        if let Some(obj) = st.as_object_mut()
            && let Ok(Value::Object(p_obj)) = serde_json::to_value(&pairing)
        {
            for (k, v) in p_obj {
                obj.insert(k, v);
            }
        }
        return panel_json(StatusCode::OK, &st);
    }

    if method == Method::POST && pathname == "/api/oauth/revoke-all" {
        if let Err(r) = check_unsafe_write(headers, deps.panel_port) {
            return r;
        }
        let revoked = deps.oauth.revoke_all();
        let revoked_sessions = deps.sessions.revoke_all();
        deps.approvals.clear_all_grants();
        let secrets = {
            let cfg = deps.config.read().await;
            collect_config_secrets(&cfg)
        };
        deps.tool_calls
            .abort_all("授权已全部吊销", &secrets);
        deps.media_store.clear();
        deps.logs.warn(
            "panel.oauth_revoke_all",
            &[
                ("revokedClients", json!(revoked.revoked_clients)),
                ("revokedTokens", json!(revoked.revoked_tokens)),
                ("revokedSessions", json!(revoked_sessions)),
            ],
        );
        let mut st = deps.status_payload().await;
        if let Some(obj) = st.as_object_mut() {
            obj.insert(
                "revoked".into(),
                json!({
                    "revokedClients": revoked.revoked_clients,
                    "revokedTokens": revoked.revoked_tokens,
                    "revokedCodes": revoked.revoked_codes,
                    "revokedSessions": revoked_sessions,
                }),
            );
        }
        return panel_json(StatusCode::OK, &st);
    }

    if method == Method::GET && pathname == "/api/oauth/clients" {
        return panel_json(
            StatusCode::OK,
            &json!({ "clients": deps.oauth.list_authorized_clients() }),
        );
    }

    if method == Method::DELETE && let Some(rest) = pathname.strip_prefix("/api/oauth/clients/") {
        if let Err(r) = check_unsafe_origin(headers, deps.panel_port) {
            return r;
        }
        let Some(client_id) = decode_path_segment(rest) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的客户端 ID" }));
        };
        if !deps.oauth.revoke_client(&client_id) {
            return panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("客户端不存在: {client_id}") }),
            );
        }
        deps.logs
            .warn("panel.oauth_client_revoked", &[("client_id", json!(client_id))]);
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "clientId": client_id,
                "revoked": true,
                "clients": deps.oauth.list_authorized_clients(),
            }),
        );
    }

    if method == Method::POST && pathname == "/api/oauth/prune" {
        if let Err(r) = check_unsafe_origin(headers, deps.panel_port) {
            return r;
        }
        let pruned = deps.oauth.prune_inactive_clients();
        deps.logs
            .info("panel.oauth_clients_pruned", &[("pruned", json!(pruned))]);
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "pruned": pruned,
                "clients": deps.oauth.list_authorized_clients(),
            }),
        );
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个接口: {pathname}") }),
    )
}
