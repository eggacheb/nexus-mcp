use std::path::Path;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use nexus_executor::PathGrant;
use serde_json::{Value, json};

use crate::config::{TargetConfig, save_config_to_path, validate_target_id};

use super::PanelDeps;
use super::guards::{
    check_unsafe_origin, decode_path_segment, panel_json, parse_write_json, path_cmp_key,
};

pub(super) async fn handle_targets_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    // 10. 工作目标（Targets）与临时外部授权目录（Allowed Paths）
    if method == Method::GET && pathname == "/api/targets" {
        let cfg = deps.config.read().await;
        let targets: Vec<TargetConfig> = cfg.targets.values().cloned().collect();
        return panel_json(
            StatusCode::OK,
            &json!({
                "targets": targets,
                "allowedPaths": cfg.allowed_paths,
                "defaultRoot": cfg.root,
                "requireTargetBinding": cfg.require_target_binding.unwrap_or(false),
            }),
        );
    }

    if method == Method::POST && pathname == "/api/targets" {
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
                if t.is_empty() {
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
            let p = Path::new(raw_path);
            if !p.is_absolute() {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("本机工作目标需要绝对路径，收到: {raw_path}") }),
                );
            }
            if !p.is_dir() {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("本机目录不存在或不是文件夹: {raw_path}") }),
                );
            }
            raw_path.replace('\\', "/")
        } else {
            // 远端设备节点路径：主控校验 nodeId 已注册即可，不强制本机磁盘存在（兼容跨 Windows / macOS / Linux）
            let exists = deps.config.read().await.nodes.contains_key(&node_id);
            if !exists {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("未注册的设备节点 ID: {node_id}（请先在「设备节点」页接入该设备）") }),
                );
            }
            raw_path.replace('\\', "/")
        };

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
                cfg.targets.values().cloned().collect::<Vec<_>>(),
                cfg.root.clone(),
                cfg.require_target_binding.unwrap_or(false),
            )
        };
        deps.sessions.notify_tools_list_changed();
        return panel_json(
            StatusCode::OK,
            &json!({
                "target": target,
                "targets": targets,
                "defaultRoot": default_root,
                "requireTargetBinding": req_bind,
            }),
        );
    }

    if method == Method::POST && pathname == "/api/targets/policy" {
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
            (
                existed,
                cfg.targets.values().cloned().collect::<Vec<_>>(),
                cfg.root.clone(),
                cfg.require_target_binding.unwrap_or(false),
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

    if method == Method::GET && pathname == "/api/allowed-paths" {
        let cfg = deps.config.read().await;
        return panel_json(StatusCode::OK, &json!({ "allowedPaths": cfg.allowed_paths }));
    }

    if method == Method::POST && pathname == "/api/allowed-paths" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let raw_path = body_map
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if raw_path.is_empty() {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "授权目录 path 不能为空" }),
            );
        }
        let p = Path::new(raw_path);
        if !p.is_absolute() {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": format!("外部授权目录必须是绝对路径: {raw_path}") }),
            );
        }
        if !p.is_dir() {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": format!("目录不存在或不是文件夹: {raw_path}") }),
            );
        }
        let readonly = body_map
            .get("readonly")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let label = body_map
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let norm_path = raw_path.replace('\\', "/");
        let target_key = path_cmp_key(&norm_path);

        let allowed_paths = {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            cfg.allowed_paths
                .retain(|item| path_cmp_key(&item.path) != target_key);
            cfg.allowed_paths.push(PathGrant {
                path: norm_path,
                readonly,
                label,
            });
            if let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            cfg.allowed_paths.clone()
        };
        deps.logs
            .info("panel.allowed_path_add", &[("readonly", json!(readonly))]);
        return panel_json(
            StatusCode::OK,
            &json!({ "ok": true, "allowedPaths": allowed_paths }),
        );
    }

    if method == Method::POST && pathname == "/api/allowed-paths/remove" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let raw_path = body_map
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if raw_path.is_empty() {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "请提供要移除的目录 path" }),
            );
        }
        let target_key = path_cmp_key(raw_path);
        let (removed, allowed_paths) = {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            let before = cfg.allowed_paths.len();
            cfg.allowed_paths
                .retain(|item| path_cmp_key(&item.path) != target_key);
            let changed = cfg.allowed_paths.len() != before;
            if changed && let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            (changed, cfg.allowed_paths.clone())
        };
        if !removed {
            return panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("未找到授权目录: {raw_path}") }),
            );
        }
        deps.logs.info("panel.allowed_path_remove", &[]);
        return panel_json(
            StatusCode::OK,
            &json!({ "ok": true, "allowedPaths": allowed_paths }),
        );
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个接口: {pathname}") }),
    )
}
