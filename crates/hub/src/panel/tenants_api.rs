//! 主控级多租户管理 API（`/api/tenants*`）：
//! - 当本机面板以管理员身份登录云端纯中继时，透明代理至 `{relay.serverUrl}/relay/accounts*`；
//! - 否则仅在根主控（legacy `deps.tenants.is_some()`）上生效，租户空间不可见、不可调用。

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};

use crate::config::{IngressMode, RelayConfig};
use crate::tenants::{CreateTenantInput, UpdateTenantInput};

use super::PanelDeps;
use super::guards::{check_unsafe_origin, decode_path_segment, panel_json, parse_write_json};

async fn proxy_tenants_to_relay(
    deps: &Arc<PanelDeps>,
    relay: &RelayConfig,
    method: Method,
    pathname: &str,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    if !relay.role.eq_ignore_ascii_case("admin") {
        return panel_json(
            StatusCode::FORBIDDEN,
            &json!({ "error": "仅云端中继管理员账号可管理多用户账号" }),
        );
    }

    let suffix = pathname.strip_prefix("/api/tenants").unwrap_or("");
    let target_path = if suffix.is_empty() {
        "/relay/accounts".to_string()
    } else {
        format!("/relay/accounts{suffix}")
    };
    let target_url = format!("{}{}", relay.server_url.trim_end_matches('/'), target_path);

    let Ok(client) = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
    else {
        return panel_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": "初始化中继管理请求客户端失败" }),
        );
    };

    let req_builder = match method {
        Method::GET => client.get(&target_url),
        Method::DELETE => {
            if let Err(r) = check_unsafe_origin(headers, deps.panel_port) {
                return r;
            }
            client.delete(&target_url)
        }
        Method::POST => {
            let body_map = match parse_write_json(headers, body, deps.panel_port).await {
                Ok(m) => m,
                Err(r) => return r,
            };
            client.post(&target_url).json(&Value::Object(body_map))
        }
        _ => {
            return panel_json(
                StatusCode::METHOD_NOT_ALLOWED,
                &json!({ "error": "不支持的请求方法" }),
            );
        }
    };

    let resp = match req_builder.bearer_auth(&relay.session_token).send().await {
        Ok(r) => r,
        Err(e) => {
            return panel_json(
                StatusCode::BAD_GATEWAY,
                &json!({ "error": format!("连接云端中继账号管理接口失败: {e}") }),
            );
        }
    };

    let status_code =
        StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let payload: Value = resp
        .json()
        .await
        .unwrap_or_else(|_| json!({ "error": "云端中继返回了非 JSON 响应" }));
    panel_json(status_code, &payload)
}

pub(super) async fn handle_tenants_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    let relay_opt = { deps.config.read().await.relay.clone() };
    if let Some(ref relay) = relay_opt {
        return proxy_tenants_to_relay(deps, relay, method, pathname, headers, body).await;
    }

    let Some(ref manager) = deps.tenants else {
        return panel_json(
            StatusCode::FORBIDDEN,
            &json!({ "error": "仅根主控管理员可管理多租户空间" }),
        );
    };

    // 1) GET /api/tenants -> { hubBaseUrl, localExecutorDisabled, tenants }
    if method == Method::GET && pathname == "/api/tenants" {
        let base_url = deps.effective_hub_base_url().await;
        let tenants = manager.list_summaries(Some(&base_url)).await;
        return panel_json(
            StatusCode::OK,
            &json!({
                "hubBaseUrl": base_url,
                "localExecutorDisabled": !deps.router.is_local_enabled(),
                "nodeDistDisabled": deps.disable_node_dist,
                "tenants": tenants,
            }),
        );
    }

    // 2) POST /api/tenants -> 创建新租户空间并返回一次性凭据与可选节点配对码
    if method == Method::POST && pathname == "/api/tenants" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let slug = body_map
            .get("slug")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let label = body_map
            .get("label")
            .and_then(Value::as_str)
            .map(String::from);
        let note = body_map
            .get("note")
            .and_then(Value::as_str)
            .map(String::from);
        let password = body_map
            .get("password")
            .and_then(Value::as_str)
            .map(String::from);
        let ingress_mode = match body_map.get("ingressMode") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.trim().is_empty() => None,
            Some(Value::String(s)) => match IngressMode::parse_str(s) {
                Ok(m) => Some(m),
                Err(e) => return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
            },
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "ingressMode 必须是字符串（google / any）" }),
                );
            }
        };
        let open_pairing_minutes = match body_map.get("openPairingMinutes") {
            None | Some(Value::Null) => None,
            Some(v) => match v.as_u64() {
                Some(n) => Some(n),
                None => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": "openPairingMinutes 必须是非负整数" }),
                    );
                }
            },
        };
        let issue_pair_code = body_map
            .get("issuePairCode")
            .and_then(Value::as_bool)
            .unwrap_or(!deps.disable_node_dist);

        let base_url = deps.effective_hub_base_url().await;
        return match manager
            .create_tenant(
                CreateTenantInput {
                    slug,
                    label,
                    note,
                    password,
                    ingress_mode,
                    open_pairing_minutes,
                    issue_pair_code,
                },
                &base_url,
            )
            .await
        {
            Ok(payload) => panel_json(StatusCode::CREATED, &payload),
            Err(e) => panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        };
    }

    // 3) POST /api/tenants/:slug/pairing -> 开关租户 OAuth 配对窗口
    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/tenants/")
        && let Some(raw_slug) = rest.strip_suffix("/pairing")
    {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(slug) = decode_path_segment(raw_slug) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的租户标识" }));
        };
        let action = body_map
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("");
        let open = match action {
            "open" => true,
            "lock" => false,
            _ => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "action 必须是 \"open\" 或 \"lock\"" }),
                );
            }
        };
        let minutes = body_map.get("minutes").and_then(Value::as_u64);
        let base_url = deps.effective_hub_base_url().await;
        return match manager.set_tenant_pairing(&slug, open, minutes, &base_url).await {
            Ok(payload) => panel_json(StatusCode::OK, &payload),
            Err(e) => panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        };
    }

    // 4) POST /api/tenants/:slug/pair-code -> 为指定租户签发 10 分钟节点配对码
    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/tenants/")
        && let Some(raw_slug) = rest.strip_suffix("/pair-code")
    {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(slug) = decode_path_segment(raw_slug) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的租户标识" }));
        };
        let preset_label = body_map
            .get("label")
            .and_then(Value::as_str)
            .map(String::from);
        let base_url = deps.effective_hub_base_url().await;
        return match manager
            .issue_tenant_pair_code(&slug, preset_label, &base_url)
            .await
        {
            Ok(payload) => panel_json(StatusCode::OK, &payload),
            Err(e) => panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        };
    }

    // 5) POST /api/tenants/:slug/rotate-tokens -> 轮换租户凭据（可选同时吊销 OAuth 令牌）
    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/tenants/")
        && let Some(raw_slug) = rest.strip_suffix("/rotate-tokens")
    {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(slug) = decode_path_segment(raw_slug) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的租户标识" }));
        };
        let rotate_mcp = body_map
            .get("rotateMcp")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let rotate_remote = body_map
            .get("rotateRemote")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let revoke_oauth = body_map
            .get("revokeOAuth")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let base_url = deps.effective_hub_base_url().await;
        return match manager
            .rotate_tenant_tokens(&slug, rotate_mcp, rotate_remote, revoke_oauth, &base_url)
            .await
        {
            Ok(payload) => panel_json(StatusCode::OK, &payload),
            Err(e) => panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        };
    }

    // 5b) POST /api/tenants/:slug/reset-password -> 重置租户登录密码并轮换会话令牌
    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/tenants/")
        && let Some(raw_slug) = rest.strip_suffix("/reset-password")
    {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(slug) = decode_path_segment(raw_slug) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的租户标识" }));
        };
        let password = body_map
            .get("password")
            .and_then(Value::as_str)
            .map(String::from);
        let revoke_oauth = body_map
            .get("revokeOAuth")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let base_url = deps.effective_hub_base_url().await;
        return match manager
            .reset_tenant_password(&slug, password, revoke_oauth, &base_url)
            .await
        {
            Ok(payload) => panel_json(StatusCode::OK, &payload),
            Err(e) => panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        };
    }

    // 6) POST /api/tenants/:slug -> 修改租户名称、备注、启停状态或门禁模式
    if method == Method::POST && let Some(rest) = pathname.strip_prefix("/api/tenants/") {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(slug) = decode_path_segment(rest) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的租户标识" }));
        };
        let label = body_map
            .get("label")
            .and_then(Value::as_str)
            .map(String::from);
        let note = match body_map.get("note") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::String(s)) => Some(Some(s.clone())),
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "note 必须是字符串或 null" }),
                );
            }
        };
        let enabled = match body_map.get("enabled") {
            None => None,
            Some(Value::Bool(b)) => Some(*b),
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "enabled 必须是布尔值" }),
                );
            }
        };
        let ingress_mode = match body_map.get("ingressMode") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => match IngressMode::parse_str(s) {
                Ok(m) => Some(m),
                Err(e) => return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
            },
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "ingressMode 必须是字符串（google / any）" }),
                );
            }
        };
        let base_url = deps.effective_hub_base_url().await;
        return match manager
            .update_tenant(
                &slug,
                UpdateTenantInput {
                    label,
                    note,
                    enabled,
                    ingress_mode,
                },
                &base_url,
            )
            .await
        {
            Ok(payload) => panel_json(StatusCode::OK, &payload),
            Err(e) => panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        };
    }

    // 7) DELETE /api/tenants/:slug -> 断开节点并彻底删除租户数据目录
    if method == Method::DELETE && let Some(rest) = pathname.strip_prefix("/api/tenants/") {
        if let Err(r) = check_unsafe_origin(headers, deps.panel_port) {
            return r;
        }
        let Some(slug) = decode_path_segment(rest) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的租户标识" }));
        };
        return match manager.delete_tenant(&slug).await {
            Ok(true) => panel_json(
                StatusCode::OK,
                &json!({ "ok": true, "removed": true, "slug": slug }),
            ),
            Ok(false) => panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("租户空间不存在: {slug}") }),
            ),
            Err(e) => panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        };
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个多租户接口: {pathname}") }),
    )
}
