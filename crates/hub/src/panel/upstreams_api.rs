use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};

use crate::config::{
    UpstreamConfig, UpstreamMediaConfig, UpstreamTransport, save_config_to_path,
    validate_upstream_headers, validate_upstream_id, validate_upstream_media,
    validate_upstream_url,
};

use super::{PanelDeps, collect_config_secrets};
use super::guards::{panel_json, parse_write_json, reject_if_remote};

pub(super) async fn handle_upstreams_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    if method == Method::GET && pathname == "/api/upstreams" {
        let cfg = deps.config.read().await;
        let snap = deps.upstreams.snapshot(&cfg);
        return panel_json(
            StatusCode::OK,
            &serde_json::to_value(snap).unwrap_or_else(|_| json!({})),
        );
    }

    if deps.is_tenant() {
        return panel_json(
            StatusCode::FORBIDDEN,
            &json!({ "error": "租户空间禁止自行增改或触发上游 MCP 代理请求，以防止服务端内网探测（SSRF）" }),
        );
    }

    if method == Method::POST && (pathname == "/api/upstreams/create" || pathname == "/api/upstreams/update") {
        if let Err(r) = reject_if_remote("新增或修改上游 MCP 配置") {
            return r;
        }
        let is_create = pathname.ends_with("/create");
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let id = body_map
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if let Err(e) = validate_upstream_id(id) {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e }));
        }

        let cfg_clone = {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            if is_create && cfg.upstreams.contains_key(id) {
                return panel_json(
                    StatusCode::CONFLICT,
                    &json!({ "error": format!("上游 MCP ID \"{id}\" 已存在") }),
                );
            }
            if !is_create && !cfg.upstreams.contains_key(id) {
                return panel_json(
                    StatusCode::NOT_FOUND,
                    &json!({ "error": format!("上游 MCP \"{id}\" 不存在") }),
                );
            }

            let existing = cfg.upstreams.get(id).cloned();
            let url_str = match body_map.get("url") {
                Some(Value::String(u)) => match validate_upstream_url(u) {
                    Ok(valid) => valid,
                    Err(e) => {
                        return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e }));
                    }
                },
                None if !is_create => existing.as_ref().map(|e| e.url.clone()).unwrap_or_default(),
                _ => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": "必须提供合法的 url 字符串" }),
                    );
                }
            };

            let enabled = body_map
                .get("enabled")
                .and_then(Value::as_bool)
                .or_else(|| existing.as_ref().map(|e| e.enabled))
                .unwrap_or(true);

            let transport = match body_map.get("transport") {
                None => existing
                    .as_ref()
                    .map(|e| e.transport)
                    .unwrap_or(UpstreamTransport::StreamableHttp),
                Some(Value::String(s)) if s.trim() == "streamable-http" => {
                    UpstreamTransport::StreamableHttp
                }
                Some(Value::String(s)) if s.trim() == "sse" => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": "按 ADR-0017 仅支持 streamable-http 传输，不再支持已废弃的 sse" }),
                    );
                }
                _ => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": "transport 仅支持 streamable-http" }),
                    );
                }
            };

            let mut merged_headers: BTreeMap<String, String> = existing
                .as_ref()
                .and_then(|e| e.headers.clone())
                .unwrap_or_default();
            if let Some(hdr_val) = body_map.get("headers") {
                match hdr_val {
                    Value::Null => merged_headers.clear(),
                    Value::Object(obj) => {
                        for (hk, hv) in obj {
                            let k_trim = hk.trim();
                            if k_trim.is_empty() {
                                continue;
                            }
                            match hv {
                                Value::Null => {
                                    merged_headers.remove(k_trim);
                                }
                                Value::String(sv) => {
                                    if !sv.trim().is_empty() {
                                        merged_headers.insert(k_trim.to_string(), sv.clone());
                                    }
                                }
                                _ => {
                                    return panel_json(
                                        StatusCode::BAD_REQUEST,
                                        &json!({ "error": format!("headers.{k_trim} 必须是字符串或 null") }),
                                    );
                                }
                            }
                        }
                    }
                    _ => {
                        return panel_json(
                            StatusCode::BAD_REQUEST,
                            &json!({ "error": "headers 必须是对象或 null" }),
                        );
                    }
                }
            }
            if let Err(e) = validate_upstream_headers(&merged_headers) {
                return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e }));
            }

            let timeout_ms = match body_map.get("timeoutMs") {
                None => existing.as_ref().and_then(|e| e.timeout_ms),
                Some(Value::Null) => None,
                Some(v) => match v.as_u64() {
                    Some(n) if n >= 500 => Some(n),
                    _ => {
                        return panel_json(
                            StatusCode::BAD_REQUEST,
                            &json!({ "error": "timeoutMs 必须是 >= 500 的正整数或 null" }),
                        );
                    }
                },
            };

            let parse_opt_str = |key: &str, prev: Option<String>| -> Result<Option<String>, Response> {
                match body_map.get(key) {
                    None => Ok(prev),
                    Some(Value::Null) => Ok(None),
                    Some(Value::String(s)) => {
                        let t = s.trim();
                        Ok(if t.is_empty() { None } else { Some(t.to_string()) })
                    }
                    _ => Err(panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": format!("{key} 必须是字符串或 null") }),
                    )),
                }
            };

            // prefix 语义：省略保持原值；null 恢复默认（使用上游 ID）；"" 显式免前缀；非空字符串为自定义前缀
            let prefix = match body_map.get("prefix") {
                None => existing.as_ref().and_then(|e| e.prefix.clone()),
                Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.trim().to_string()),
                _ => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": "prefix 必须是字符串或 null" }),
                    );
                }
            };
            let description_hint = match parse_opt_str(
                "descriptionHint",
                existing.as_ref().and_then(|e| e.description_hint.clone()),
            ) {
                Ok(v) => v,
                Err(r) => return r,
            };

            let parse_str_list = |key: &str, prev: Option<Vec<String>>| -> Result<Option<Vec<String>>, Response> {
                match body_map.get(key) {
                    None => Ok(prev),
                    Some(Value::Null) => Ok(None),
                    Some(Value::Array(arr)) => {
                        let mut list = Vec::new();
                        for item in arr {
                            let Some(s) = item.as_str() else {
                                return Err(panel_json(
                                    StatusCode::BAD_REQUEST,
                                    &json!({ "error": format!("{key} 数组元素必须是字符串") }),
                                ));
                            };
                            let t = s.trim();
                            if !t.is_empty() {
                                list.push(t.to_string());
                            }
                        }
                        Ok(if list.is_empty() { None } else { Some(list) })
                    }
                    _ => Err(panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": format!("{key} 必须是字符串数组或 null") }),
                    )),
                }
            };

            let allow = match parse_str_list("allow", existing.as_ref().and_then(|e| e.allow.clone())) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let deny = match parse_str_list("deny", existing.as_ref().and_then(|e| e.deny.clone())) {
                Ok(v) => v,
                Err(r) => return r,
            };

            let next_up = UpstreamConfig {
                url: url_str,
                enabled,
                transport,
                headers: if merged_headers.is_empty() {
                    None
                } else {
                    Some(merged_headers)
                },
                timeout_ms,
                prefix,
                description_hint,
                allow,
                deny,
            };
            cfg.upstreams.insert(id.to_string(), next_up);
            if let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            let secrets = collect_config_secrets(&cfg);
            deps.logs.update_config(cfg.log_level, secrets);
            cfg.clone()
        };

        if deps.upstreams.refresh_tools(&cfg_clone, Some(id)).await {
            deps.sessions.notify_tools_list_changed();
        }
        let snap = deps.upstreams.snapshot(&cfg_clone);
        return panel_json(
            StatusCode::OK,
            &serde_json::to_value(snap).unwrap_or_else(|_| json!({})),
        );
    }

    if method == Method::POST && pathname == "/api/upstreams/delete" {
        if let Err(r) = reject_if_remote("删除上游 MCP 配置") {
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
        if id.is_empty() {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "id 不能为空" }));
        }
        let cfg_clone = {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            if cfg.upstreams.remove(id).is_none() {
                return panel_json(
                    StatusCode::NOT_FOUND,
                    &json!({ "error": format!("上游 MCP \"{id}\" 不存在") }),
                );
            }
            if let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            cfg.clone()
        };
        if deps.upstreams.refresh_tools(&cfg_clone, None).await {
            deps.sessions.notify_tools_list_changed();
        }
        let snap = deps.upstreams.snapshot(&cfg_clone);
        return panel_json(
            StatusCode::OK,
            &serde_json::to_value(snap).unwrap_or_else(|_| json!({})),
        );
    }

    if method == Method::POST && pathname == "/api/upstreams/toggle" {
        if let Err(r) = reject_if_remote("启停上游 MCP 配置") {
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
        let Some(enabled) = body_map.get("enabled").and_then(Value::as_bool) else {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "enabled 必须是布尔值" }),
            );
        };
        let cfg_clone = {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            let Some(up) = cfg.upstreams.get_mut(id) else {
                return panel_json(
                    StatusCode::NOT_FOUND,
                    &json!({ "error": format!("上游 MCP \"{id}\" 不存在") }),
                );
            };
            up.enabled = enabled;
            if let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            cfg.clone()
        };
        if deps.upstreams.refresh_tools(&cfg_clone, Some(id)).await {
            deps.sessions.notify_tools_list_changed();
        }
        let snap = deps.upstreams.snapshot(&cfg_clone);
        return panel_json(
            StatusCode::OK,
            &serde_json::to_value(snap).unwrap_or_else(|_| json!({})),
        );
    }

    if method == Method::POST && pathname == "/api/upstreams/refresh" {
        if let Err(r) = reject_if_remote("刷新上游 MCP 工具清单") {
            return r;
        }
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let only_id = match body_map.get("id") {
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
                    &json!({ "error": "id 必须是字符串" }),
                );
            }
        };
        let cfg_clone = deps.config.read().await.clone();
        if let Some(ref oid) = only_id
            && !cfg_clone.upstreams.contains_key(oid)
        {
            return panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("上游 MCP \"{oid}\" 不存在") }),
            );
        }
        if deps
            .upstreams
            .refresh_tools(&cfg_clone, only_id.as_deref())
            .await
        {
            deps.sessions.notify_tools_list_changed();
        }
        let snap = deps.upstreams.snapshot(&cfg_clone);
        return panel_json(
            StatusCode::OK,
            &serde_json::to_value(snap).unwrap_or_else(|_| json!({})),
        );
    }

    if method == Method::POST && pathname == "/api/upstreams/media-limits" {
        if let Err(r) = reject_if_remote("修改上游 MCP 媒体缓存上限") {
            return r;
        }
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(max_image_mb) = body_map.get("maxImageMb").and_then(Value::as_u64) else {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "maxImageMb 必须是正整数（1-40）" }),
            );
        };
        let Some(max_total_mb) = body_map.get("maxTotalMb").and_then(Value::as_u64) else {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "maxTotalMb 必须是正整数（1-512）" }),
            );
        };
        let max_text_kb = match body_map.get("maxTextKb") {
            None | Some(Value::Null) => Some(64),
            Some(v) => match v.as_u64() {
                Some(kb) => Some(kb),
                None => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": "maxTextKb 必须是正整数（4..=1024）" }),
                    );
                }
            },
        };
        let next_media = UpstreamMediaConfig {
            max_image_mb,
            max_total_mb,
            max_text_kb,
        };
        if let Err(e) = validate_upstream_media(&next_media) {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e }));
        }
        deps.media_store.update_limits(
            next_media.resolved_max_image_bytes(),
            next_media.resolved_max_total_bytes(),
        );
        let cfg_clone = {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            cfg.upstream_media = Some(next_media);
            if let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            cfg.clone()
        };
        let snap = deps.upstreams.snapshot(&cfg_clone);
        return panel_json(
            StatusCode::OK,
            &serde_json::to_value(snap).unwrap_or_else(|_| json!({})),
        );
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个接口: {pathname}") }),
    )
}
