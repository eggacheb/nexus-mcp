//! 本机面板云端中继账号接入与管理 API（`/api/relay/*`）：
//! - `POST /api/relay/login`：用账号密码登录云端纯中继，落盘 `config.relay` 并切换为 `TunnelMode::Relay`；
//! - `POST /api/relay/logout`：清除中继凭据、断开反向 WSS 隧道并切回 `TunnelMode::None`；
//! - `POST /api/relay/change-password`：代向云端中继提交改密请求，更新轮换后的 `sessionToken` 并重连隧道。

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};

use crate::config::{RelayConfig, TunnelMode, VERSION, normalize_public_url, save_config_to_path};
use crate::updater::{CLIENT_VERSION_HEADER, is_version_below};

use super::guards::{check_unsafe_origin, panel_json, parse_write_json, reject_if_remote};
use super::{PanelDeps, collect_config_secrets};

fn sanitize_relay_err(deps: &PanelDeps, err: &dyn std::fmt::Display) -> String {
    let secrets = deps.logs.effective_secrets();
    crate::log_store::sanitize_single_line(&err.to_string(), 160, &secrets)
}

fn build_relay_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| format!("初始化 HTTP 客户端失败: {e}"))
}

pub(super) async fn handle_relay_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    if let Err(r) = reject_if_remote("管理本机云端服务登录配置") {
        return r;
    }

    if method == Method::POST && pathname == "/api/relay/login" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let raw_server = body_map
            .get("serverUrl")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let username = body_map
            .get("username")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let password = body_map
            .get("password")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        if raw_server.is_empty() || username.is_empty() || password.is_empty() {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "请填写服务器地址、账号与密码" }),
            );
        }
        let server_url = match normalize_public_url(Some(raw_server)) {
            Ok(Some(u)) => u,
            Ok(None) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "请填写合法的云端服务地址" }),
                );
            }
            Err(e) => return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        };

        let client = match build_relay_http_client() {
            Ok(c) => c,
            Err(e) => return panel_json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "error": e })),
        };

        let login_url = format!("{}/api/auth/login", server_url.trim_end_matches('/'));
        let resp = match client
            .post(&login_url)
            .header(CLIENT_VERSION_HEADER, VERSION)
            .json(&json!({
                "username": username,
                "password": password,
                "clientVersion": VERSION,
            }))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                let msg = if e.is_timeout() {
                    "连接云端服务超时，请检查网络或服务器地址".to_string()
                } else {
                    let safe = sanitize_relay_err(deps, &e);
                    format!("无法连接云端服务: {safe}")
                };
                return panel_json(StatusCode::BAD_GATEWAY, &json!({ "error": msg }));
            }
        };

        let status_code = resp.status();
        let payload: Value = resp.json().await.unwrap_or_else(|_| json!({}));
        if !status_code.is_success() {
            let err_msg = payload
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("账号或密码错误");
            if status_code == reqwest::StatusCode::UPGRADE_REQUIRED {
                return panel_json(
                    StatusCode::UPGRADE_REQUIRED,
                    &json!({
                        "error": err_msg,
                        "code": "CLIENT_UPDATE_REQUIRED",
                        "minClientVersion": payload.get("minClientVersion"),
                        "serverVersion": payload.get("serverVersion"),
                    }),
                );
            }
            let out_code = if status_code == reqwest::StatusCode::TOO_MANY_REQUESTS {
                StatusCode::TOO_MANY_REQUESTS
            } else if status_code == reqwest::StatusCode::UNAUTHORIZED {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::BAD_REQUEST
            };
            return panel_json(out_code, &json!({ "error": err_msg }));
        }

        let Some(session_token) = payload
            .get("sessionToken")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
        else {
            return panel_json(
                StatusCode::BAD_GATEWAY,
                &json!({ "error": "云端服务返回缺少 sessionToken，请确认目标为 Nexus MCP 云端服务" }),
            );
        };

        let resp_username = payload
            .get("username")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&username)
            .to_string();
        let role = payload
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("user")
            .to_string();
        let slug = payload
            .get("slug")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                payload
                    .get("tenantSlug")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(String::from);
        let space_url = payload
            .get("spaceUrl")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| match slug.as_deref() {
                Some(s) => format!("{}/t/{s}", server_url.trim_end_matches('/')),
                None => server_url.clone(),
            });

        let relay_cfg = RelayConfig {
            server_url: server_url.clone(),
            username: resp_username.clone(),
            role: role.clone(),
            slug: slug.clone(),
            space_url: Some(space_url.clone()),
            session_token: session_token.clone(),
        };

        {
            let _lock = deps.config_write_lock.lock().await;
            let mut candidate = deps.config.read().await.clone();
            candidate.relay = Some(relay_cfg);
            candidate.tunnel_mode = Some(TunnelMode::Relay);
            let cfg_path = deps.config_path.clone();
            let to_save = candidate.clone();
            let save_res =
                tokio::task::spawn_blocking(move || save_config_to_path(&cfg_path, &to_save))
                    .await
                    .map_err(|e| format!("保存配置异常: {e}"))
                    .and_then(|r| r);
            if let Err(e) = save_res {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存云端配置失败: {e}") }),
                );
            }
            let secrets = collect_config_secrets(&candidate);
            let log_level = candidate.log_level;
            {
                let mut cfg = deps.config.write().await;
                *cfg = candidate;
            }
            deps.logs.update_config(log_level, secrets);
            deps.logs.add_pinned_secret(session_token);
        }

        let mcp_port = deps.service_ctrl.mcp_port();
        if let Err(e) = deps.tunnels.switch_mode(TunnelMode::Relay, mcp_port).await {
            deps.logs
                .warn("panel.relay_switch_failed", &[("err", json!(e.message))]);
        }
        deps.logs.info(
            "panel.relay_login",
            &[
                ("server", json!(server_url)),
                ("username", json!(resp_username)),
                ("role", json!(role)),
            ],
        );

        let status = deps.status_payload().await;
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "username": resp_username,
                "role": role,
                "slug": slug,
                "spaceUrl": space_url,
                "status": status,
            }),
        );
    }

    if method == Method::POST && pathname == "/api/relay/logout" {
        if let Err(r) = check_unsafe_origin(headers, deps.panel_port) {
            return r;
        }
        {
            let _lock = deps.config_write_lock.lock().await;
            let mut candidate = deps.config.read().await.clone();
            candidate.relay = None;
            if candidate.effective_tunnel_mode() == TunnelMode::Relay {
                candidate.tunnel_mode = Some(TunnelMode::None);
            }
            let cfg_path = deps.config_path.clone();
            let to_save = candidate.clone();
            let save_res =
                tokio::task::spawn_blocking(move || save_config_to_path(&cfg_path, &to_save))
                    .await
                    .map_err(|e| format!("保存配置异常: {e}"))
                    .and_then(|r| r);
            if let Err(e) = save_res {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("清除云端配置失败: {e}") }),
                );
            }
            let secrets = collect_config_secrets(&candidate);
            let log_level = candidate.log_level;
            {
                let mut cfg = deps.config.write().await;
                *cfg = candidate;
            }
            deps.logs.update_config(log_level, secrets);
        }

        deps.tunnels.disconnect_relay().await;
        deps.logs.info("panel.relay_logout", &[]);
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "status": deps.status_payload().await,
            }),
        );
    }

    if method == Method::POST && pathname == "/api/relay/change-password" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let current_pw = body_map
            .get("currentPassword")
            .and_then(Value::as_str)
            .unwrap_or("");
        let new_pw = body_map
            .get("newPassword")
            .and_then(Value::as_str)
            .unwrap_or("");
        if current_pw.is_empty() || new_pw.is_empty() {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "请填写当前密码与新密码" }),
            );
        }

        let relay_cfg = {
            let cfg = deps.config.read().await;
            cfg.relay.clone()
        };
        let Some(mut relay_cfg) = relay_cfg else {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "当前未登录云端账号" }),
            );
        };

        let client = match build_relay_http_client() {
            Ok(c) => c,
            Err(e) => return panel_json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "error": e })),
        };
        let url = format!(
            "{}/api/auth/change-password",
            relay_cfg.server_url.trim_end_matches('/')
        );
        let resp = match client
            .post(&url)
            .bearer_auth(&relay_cfg.session_token)
            .json(&json!({
                "currentPassword": current_pw,
                "newPassword": new_pw,
            }))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                let safe = sanitize_relay_err(deps, &e);
                return panel_json(
                    StatusCode::BAD_GATEWAY,
                    &json!({ "error": format!("请求云端服务改密失败: {safe}") }),
                );
            }
        };

        let status_code = resp.status();
        let payload: Value = resp.json().await.unwrap_or_else(|_| json!({}));
        if !status_code.is_success() {
            let err_msg = payload
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("修改密码失败");
            let code = StatusCode::from_u16(status_code.as_u16()).unwrap_or(StatusCode::BAD_REQUEST);
            return panel_json(code, &json!({ "error": err_msg }));
        }

        if let Some(new_tok) = payload
            .get("sessionToken")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            relay_cfg.session_token = new_tok.to_string();
            let _lock = deps.config_write_lock.lock().await;
            let mut candidate = deps.config.read().await.clone();
            candidate.relay = Some(relay_cfg);
            let cfg_path = deps.config_path.clone();
            let to_save = candidate.clone();
            let save_res =
                tokio::task::spawn_blocking(move || save_config_to_path(&cfg_path, &to_save))
                    .await
                    .map_err(|e| format!("保存配置异常: {e}"))
                    .and_then(|r| r);
            if let Err(e) = save_res {
                let safe = sanitize_relay_err(deps, &e);
                deps.logs
                    .warn("panel.relay_password_save_failed", &[("err", json!(safe))]);
            }
            let secrets = collect_config_secrets(&candidate);
            let log_level = candidate.log_level;
            {
                let mut cfg = deps.config.write().await;
                *cfg = candidate;
            }
            deps.logs.update_config(log_level, secrets);
            deps.logs.add_pinned_secret(new_tok.to_string());
        }

        let mcp_port = deps.service_ctrl.mcp_port();
        if deps.tunnels.active_mode().await == TunnelMode::Relay {
            deps.tunnels.reconnect_relay(mcp_port).await;
        }
        deps.logs.warn("panel.relay_password_changed", &[]);
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "status": deps.status_payload().await,
            }),
        );
    }

    if pathname == "/api/relay/policy" && matches!(method, Method::GET | Method::POST) {
        let post_body = if method == Method::POST {
            match parse_write_json(headers, body, deps.panel_port).await {
                Ok(m) => Some(m),
                Err(r) => return r,
            }
        } else {
            None
        };
        let relay_cfg = {
            let cfg = deps.config.read().await;
            cfg.relay.clone()
        };
        let Some(relay_cfg) = relay_cfg else {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "当前未登录云端账号" }),
            );
        };
        let client = match build_relay_http_client() {
            Ok(c) => c,
            Err(e) => return panel_json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "error": e })),
        };
        let url = format!("{}/relay/policy", relay_cfg.server_url.trim_end_matches('/'));
        let resp = if let Some(body_map) = post_body {
            client
                .post(&url)
                .bearer_auth(&relay_cfg.session_token)
                .header(CLIENT_VERSION_HEADER, VERSION)
                .json(&body_map)
                .send()
                .await
        } else {
            client
                .get(&url)
                .bearer_auth(&relay_cfg.session_token)
                .header(CLIENT_VERSION_HEADER, VERSION)
                .send()
                .await
        };
        let resp = match resp {
            Ok(r) => r,
            Err(e) => {
                let safe = sanitize_relay_err(deps, &e);
                return panel_json(
                    StatusCode::BAD_GATEWAY,
                    &json!({ "error": format!("请求云端版本策略失败: {safe}") }),
                );
            }
        };
        let code = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        let payload: Value = match resp.json().await {
            Ok(v) => v,
            Err(_) if code.is_success() => {
                return panel_json(
                    StatusCode::BAD_GATEWAY,
                    &json!({ "error": "云端服务返回了非 JSON 响应" }),
                );
            }
            Err(_) => {
                json!({ "error": format!("云端服务返回异常状态（HTTP {}）", code.as_u16()) })
            }
        };
        if method == Method::POST && code == StatusCode::OK {
            let next_min = payload
                .get("minClientVersion")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let client_allowed = next_min.is_none_or(|min_v| !is_version_below(VERSION, min_v));
            if client_allowed && deps.tunnels.active_mode().await == TunnelMode::Relay {
                let info = deps.tunnels.relay_info().await;
                if !info.connected || info.update_required {
                    deps.tunnels
                        .reconnect_relay(deps.service_ctrl.mcp_port())
                        .await;
                }
            }
        }
        return panel_json(code, &payload);
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个接口: {pathname}") }),
    )
}
