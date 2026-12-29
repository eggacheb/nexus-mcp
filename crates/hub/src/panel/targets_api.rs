use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};

use crate::config::{TargetConfig, save_config_to_path, validate_target_id};

use super::PanelDeps;
use super::guards::{
    check_unsafe_origin, decode_path_segment, is_remote_authenticated, panel_json,
    parse_write_json, reject_if_remote, validate_safe_directory_path,
};

pub(super) async fn handle_targets_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    // 10. 工作目标（Targets）
    if method == Method::GET && pathname == "/api/targets" {
        let cfg = deps.config.read().await;
        let local_disabled = !deps.router.is_local_enabled();
        let targets: Vec<TargetConfig> = cfg
            .targets
            .values()
            .filter(|t| !local_disabled || t.node_id != "local")
            .cloned()
            .collect();
        return panel_json(
            StatusCode::OK,
            &json!({
                "targets": targets,
                "allowedPaths": if local_disabled { Vec::new() } else { cfg.allowed_paths.clone() },
                "defaultRoot": if local_disabled { String::new() } else { cfg.root.clone() },
                "requireTargetBinding": cfg.effective_require_target_binding() || local_disabled,
                "localExecutorDisabled": local_disabled,
            }),
        );
    }

    if method == Method::POST && pathname == "/api/targets" {
        let local_disabled = !deps.router.is_local_enabled();
        if !local_disabled
            && let Err(r) = reject_if_remote("新增或修改工作目标")
        {
            return r;
        }
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let id = body_map
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if let Err(e) = validate_target_id(id) {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e }));
        }
        let raw_path = body_map
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if raw_path.is_empty() {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "工作目标目录 path 不能为空" }),
            );
        }
        let node_id = match body_map.get("nodeId") {
            None | Some(Value::Null) => "local".to_string(),
            Some(Value::String(s)) => {
                let t = s.trim();
                if t.is_empty() || t.eq_ignore_ascii_case("local") {
                    "local".to_string()
                } else {
                    t.to_string()
                }
            }
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "nodeId 必须是字符串" }),
                );
            }
        };
        if local_disabled && node_id == "local" {
            return panel_json(
                StatusCode::FORBIDDEN,
                &json!({ "error": "当前主控已禁用本机执行器，仅允许为已配对的远端设备节点创建工作目标" }),
            );
        }
        let label = match body_map.get("label") {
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
                    &json!({ "error": "label 必须是字符串或 null" }),
                );
            }
        };

        let resolved_path = if node_id == "local" {
            match validate_safe_directory_path(raw_path, true) {
                Ok(c) => c,
                Err(e) => return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
            }
        } else {
            // 远端设备节点路径：主控校验 nodeId 已注册及路径安全边界，不强制本机磁盘存在（兼容跨 Windows / macOS / Linux）
            let exists = deps.config.read().await.nodes.contains_key(&node_id);
            if !exists {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("未注册的设备节点 ID: {node_id}（请先在「设备节点」页接入该设备）") }),
                );
            }
            match validate_safe_directory_path(raw_path, false) {
                Ok(c) => c,
                Err(e) => return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
            }
        };

        let auto_grant = body_map
            .get("autoGrant")
            .and_then(Value::as_bool)
            .unwrap_or(local_disabled);

        let target = TargetConfig {
            id: id.to_string(),
            node_id,
            path: resolved_path,
            label,
        };

        let (targets, default_root, req_bind) = {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            cfg.targets.insert(target.id.clone(), target.clone());
            if let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            (
                cfg.targets
                    .values()
                    .filter(|t| !local_disabled || t.node_id != "local")
                    .cloned()
                    .collect::<Vec<_>>(),
                if local_disabled {
                    String::new()
                } else {
                    cfg.root.clone()
                },
                cfg.effective_require_target_binding() || local_disabled,
            )
        };
        let can_auto_grant = !is_remote_authenticated() || deps.is_pure_relay_space();
        let auto_granted = if auto_grant && can_auto_grant && target.node_id != "local" {
            deps.node_hub
                .ensure_path_granted(&target.node_id, &target.path, false)
                .await
                .unwrap_or(false)
        } else {
            false
        };
        deps.sessions.notify_tools_list_changed();
        return panel_json(
            StatusCode::OK,
            &json!({
                "target": target,
                "targets": targets,
                "defaultRoot": default_root,
                "requireTargetBinding": req_bind,
                "autoGranted": auto_granted,
            }),
        );
    }

    if method == Method::POST && pathname == "/api/targets/policy" {
        if !deps.router.is_local_enabled() {
            return panel_json(
                StatusCode::FORBIDDEN,
                &json!({ "error": "当前主控已禁用本机执行器，已强制锁定目标绑定策略，不可关闭" }),
            );
        }
        if let Err(r) = reject_if_remote("修改工作目标绑定策略") {
            return r;
        }
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(req_bind) = body_map.get("requireTargetBinding").and_then(Value::as_bool) else {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "requireTargetBinding 必须是布尔值" }),
            );
        };
        let (targets, default_root) = {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            cfg.require_target_binding = Some(req_bind);
            if let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            (
                cfg.targets.values().cloned().collect::<Vec<_>>(),
                cfg.root.clone(),
            )
        };
        deps.logs
            .info("panel.targets_policy", &[("requireTargetBinding", json!(req_bind))]);
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "requireTargetBinding": req_bind,
                "defaultRoot": default_root,
                "targets": targets,
            }),
        );
    }

    if method == Method::DELETE && let Some(rest) = pathname.strip_prefix("/api/targets/") {
        if deps.router.is_local_enabled()
            && let Err(r) = reject_if_remote("删除工作目标")
        {
            return r;
        }
        if let Err(r) = check_unsafe_origin(headers, deps.panel_port) {
            return r;
        }
        let Some(id) = decode_path_segment(rest) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的目标 ID" }));
        };
        let (removed, targets, default_root, req_bind) = {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            let existed = cfg.targets.remove(&id).is_some();
            if existed && let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            let local_disabled = !deps.router.is_local_enabled();
            (
                existed,
                cfg.targets
                    .values()
                    .filter(|t| !local_disabled || t.node_id != "local")
                    .cloned()
                    .collect::<Vec<_>>(),
                if local_disabled {
                    String::new()
                } else {
                    cfg.root.clone()
                },
                cfg.effective_require_target_binding() || local_disabled,
            )
        };
        if !removed {
            return panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("目标不存在: {id}") }),
            );
        }
        for s in deps.sessions.list_sessions() {
            if s.target_id.as_deref() == Some(id.as_str()) {
                let _ = deps.sessions.set_session_target(&s.session_id, None);
            }
        }
        deps.sessions.notify_tools_list_changed();
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "removed": true,
                "id": id,
                "targets": targets,
                "defaultRoot": default_root,
                "requireTargetBinding": req_bind,
            }),
        );
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个接口: {pathname}") }),
    )
}
