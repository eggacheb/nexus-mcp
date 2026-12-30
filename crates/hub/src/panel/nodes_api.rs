use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use nexus_executor::PathGrant;
use serde_json::{Value, json};

use crate::config::TunnelMode;
use crate::node_dist::sanitize_hub_base_url;
use crate::node_hub::detect_lan_ipv4_urls;

use super::PanelDeps;
use super::guards::{
    check_unsafe_origin, decode_path_segment, is_remote_authenticated, panel_json,
    parse_write_json, reject_if_remote, validate_safe_directory_path,
};

async fn resolve_node_hub_base_url(deps: &PanelDeps) -> String {
    let is_relay_mode = !deps.is_tenant()
        && deps.config.read().await.effective_tunnel_mode() == TunnelMode::Relay;
    if is_relay_mode {
        // 云端纯中继白名单严格封堵 `/node/*`，节点配对与回连地址不能指向云端中继域名，
        // 优先选用本机局域网地址，未检测到局域网网卡时回退至本机回环地址。
        let mcp_port = deps.service_ctrl.mcp_port();
        return detect_lan_ipv4_urls(mcp_port)
            .into_iter()
            .next()
            .unwrap_or_else(|| format!("http://127.0.0.1:{mcp_port}"));
    }
    deps.effective_hub_base_url().await
}

pub(super) async fn handle_nodes_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    // 1) GET /api/nodes -> { nodes, knocks, hubUrl, lanUrls }
    if method == Method::GET && pathname == "/api/nodes" {
        let (nodes, knocks) = deps.node_hub.list_nodes_and_knocks().await;
        let hub_url = resolve_node_hub_base_url(deps).await;
        let lan_urls = if deps.is_tenant() || !deps.router.is_local_enabled() {
            Vec::new()
        } else {
            detect_lan_ipv4_urls(deps.service_ctrl.mcp_port())
        };
        return panel_json(
            StatusCode::OK,
            &json!({
                "nodes": nodes,
                "knocks": knocks,
                "hubUrl": hub_url,
                "lanUrls": lan_urls,
                "localExecutorDisabled": !deps.router.is_local_enabled(),
                "nodeDistDisabled": deps.disable_node_dist,
            }),
        );
    }

    // 2) POST /api/nodes/pair-code -> PairCodeView
    if method == Method::POST && pathname == "/api/nodes/pair-code" {
        if !deps.is_pure_relay_space()
            && let Err(r) = reject_if_remote("签发工作节点配对码")
        {
            return r;
        }
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let preset_label = body_map
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let hub_url = match body_map
            .get("hubUrl")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => match sanitize_hub_base_url(raw) {
                Some(clean) => clean,
                None => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": "hubUrl 格式非法，仅允许不含引号与查询串的 http(s) 地址" }),
                    );
                }
            },
            None => resolve_node_hub_base_url(deps).await,
        };
        let pair_view = deps.node_hub.issue_pair_code_with_dist(
            &hub_url,
            preset_label,
            !deps.disable_node_dist,
        );
        return panel_json(
            StatusCode::OK,
            &serde_json::to_value(pair_view).unwrap_or_else(|_| json!({})),
        );
    }

    // 3) POST /api/nodes/knocks/:id/approve
    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/nodes/knocks/")
        && let Some(raw_id) = rest.strip_suffix("/approve")
    {
        if let Err(r) = reject_if_remote("批准局域网敲门设备接入") {
            return r;
        }
        let _body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(knock_id) = decode_path_segment(raw_id) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的敲门请求 ID" }));
        };
        let hub_url = resolve_node_hub_base_url(deps).await;
        return match deps.node_hub.approve_knock(&knock_id, &hub_url).await {
            Ok(node) => panel_json(
                StatusCode::OK,
                &json!({
                    "ok": true,
                    "node": {
                        "id": node.id,
                        "label": node.label,
                        "restricted": node.restricted,
                        "grants": node.grants,
                    }
                }),
            ),
            Err(e) => panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        };
    }

    // 4) POST /api/nodes/knocks/:id/reject
    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/nodes/knocks/")
        && let Some(raw_id) = rest.strip_suffix("/reject")
    {
        if !deps.is_pure_relay_space()
            && let Err(r) = reject_if_remote("拒绝局域网敲门设备")
        {
            return r;
        }
        let _body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(knock_id) = decode_path_segment(raw_id) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的敲门请求 ID" }));
        };
        return match deps.node_hub.reject_knock(&knock_id) {
            Ok(()) => panel_json(StatusCode::OK, &json!({ "ok": true })),
            Err(e) => panel_json(StatusCode::NOT_FOUND, &json!({ "error": e })),
        };
    }

    // 5) POST /api/nodes/:id/update
    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/nodes/")
        && let Some(raw_id) = rest.strip_suffix("/update")
    {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(node_id) = decode_path_segment(raw_id) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的节点 ID" }));
        };
        if is_remote_authenticated()
            && !deps.is_pure_relay_space()
            && (body_map.contains_key("grants") || body_map.contains_key("restricted"))
        {
            return panel_json(
                StatusCode::FORBIDDEN,
                &json!({ "error": "远程管理模式禁止修改工作节点目录白名单或限制开关，请在本机面板操作" }),
            );
        }
        let label = body_map
            .get("label")
            .and_then(Value::as_str)
            .map(String::from);
        let restricted = body_map.get("restricted").and_then(Value::as_bool);
        let grants: Option<Vec<PathGrant>> = match body_map.get("grants") {
            None => None,
            Some(v) => match serde_json::from_value::<Vec<PathGrant>>(v.clone()) {
                Ok(mut list) => {
                    for g in &mut list {
                        match validate_safe_directory_path(&g.path, false) {
                            Ok(clean) => g.path = clean,
                            Err(e) => {
                                return panel_json(
                                    StatusCode::BAD_REQUEST,
                                    &json!({ "error": format!("节点白名单路径非法: {e}") }),
                                );
                            }
                        }
                    }
                    Some(list)
                }
                Err(e) => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": format!("grants 格式非法: {e}") }),
                    );
                }
            },
        };
        return match deps
            .node_hub
            .update_node_settings(&node_id, label, restricted, grants)
            .await
        {
            Ok(updated) => panel_json(
                StatusCode::OK,
                &json!({
                    "ok": true,
                    "node": {
                        "id": updated.id,
                        "label": updated.label,
                        "restricted": updated.restricted,
                        "grants": updated.grants,
                    }
                }),
            ),
            Err(e) => panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        };
    }

    // 6) POST /api/nodes/:id/browse -> 远程或本机目录树浏览
    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/nodes/")
        && let Some(raw_id) = rest.strip_suffix("/browse")
    {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(node_id) = decode_path_segment(raw_id) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的节点 ID" }));
        };
        if node_id.eq_ignore_ascii_case("local") {
            if !deps.router.is_local_enabled() {
                return panel_json(
                    StatusCode::FORBIDDEN,
                    &json!({ "error": "当前主控已禁用本机执行器，禁止浏览宿主机目录" }),
                );
            }
            if let Err(r) = reject_if_remote("浏览主控宿主机目录") {
                return r;
            }
        }
        let path_opt = body_map
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let bypass_grants = if is_remote_authenticated() {
            false
        } else {
            body_map
                .get("bypassGrants")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };
        return match deps.router.browse_dir(&node_id, path_opt, bypass_grants).await {
            Ok(resp) => panel_json(StatusCode::OK, &resp),
            Err(e) => panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        };
    }

    // 7) DELETE /api/nodes/:id
    if method == Method::DELETE && let Some(rest) = pathname.strip_prefix("/api/nodes/") {
        if !deps.is_pure_relay_space()
            && let Err(r) = reject_if_remote("移除工作节点")
        {
            return r;
        }
        if let Err(r) = check_unsafe_origin(headers, deps.panel_port) {
            return r;
        }
        let Some(node_id) = decode_path_segment(rest) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的节点 ID" }));
        };
        return match deps.node_hub.remove_node(&node_id).await {
            Ok(true) => panel_json(
                StatusCode::OK,
                &json!({ "ok": true, "removed": true, "id": node_id }),
            ),
            Ok(false) => panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("设备节点不存在: {node_id}") }),
            ),
            Err(e) => panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        };
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个多节点接口: {pathname}") }),
    )
}
