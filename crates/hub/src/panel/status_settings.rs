use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use nexus_executor::CommandPolicySpec;
use serde_json::{Value, json};

use crate::config::{
    IngressMode, LogLevel, normalize_public_url, save_config_to_path, validate_shell,
};
use crate::log_store::{read_last_hotswap, redact_with_secrets};
use crate::tool_calls::{MAX_TOOL_CALL_QUERY_LIMIT, ToolCallStatus};

use super::{PanelDeps, collect_config_secrets};
use super::guards::{get_query_param, panel_json, parse_query_params, parse_write_json};

pub(super) async fn handle_status_settings_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    if method == Method::GET && pathname == "/api/status" {
        return panel_json(StatusCode::OK, &deps.status_payload().await);
    }
    if method == Method::GET && pathname == "/api/credentials" {
        return panel_json(StatusCode::OK, &deps.credentials_payload().await);
    }
    if method == Method::GET && pathname == "/api/hotswap" {
        let cfg = deps.config.read().await;
        let last = read_last_hotswap(&deps.log_dir, &cfg.token);
        return panel_json(StatusCode::OK, &json!({ "lastHotswap": last }));
    }

    if method == Method::GET && pathname == "/api/logs" {
        let params = parse_query_params(query);
        let mut level: Option<LogLevel> = None;
        if let Some(lv_raw) = get_query_param(&params, "level")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let Some(parsed) = LogLevel::parse_str(lv_raw) else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("不支持的 level 参数：{lv_raw}") }),
                );
            };
            level = Some(parsed);
        }
        let mut limit: Option<usize> = None;
        if let Some(lim_raw) = get_query_param(&params, "limit")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let Ok(parsed) = lim_raw.parse::<usize>() else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("limit 必须是正整数，收到：{lim_raw}") }),
                );
            };
            if parsed < 1 {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("limit 必须是正整数，收到：{lim_raw}") }),
                );
            }
            limit = Some(parsed);
        }
        let mut after_seq: Option<u64> = None;
        if let Some(seq_raw) = get_query_param(&params, "afterSeq")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let Ok(parsed) = seq_raw.parse::<u64>() else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("afterSeq 必须是非负整数，收到：{seq_raw}") }),
                );
            };
            after_seq = Some(parsed);
        }
        let sids_vec: Vec<String> = params
            .iter()
            .filter(|(k, _)| k == "sids" || k == "sid")
            .flat_map(|(_, v)| v.split(','))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        let sids_opt = (!sids_vec.is_empty()).then_some(sids_vec.as_slice());

        let q = get_query_param(&params, "q");
        let secrets = {
            let cfg = deps.config.read().await;
            collect_config_secrets(&cfg)
        };
        let out = deps.logs.query_ext(level, sids_opt, q, after_seq, limit);
        let lines: Vec<String> = out
            .lines
            .into_iter()
            .map(|l| redact_with_secrets(&l, &secrets))
            .collect();
        return panel_json(
            StatusCode::OK,
            &json!({
                "lines": lines,
                "nextSeq": out.next_seq,
                "cursorReset": out.cursor_reset,
            }),
        );
    }

    if method == Method::GET && pathname == "/api/tool-calls" {
        let params = parse_query_params(query);
        let mut status: Option<ToolCallStatus> = None;
        if let Some(st_raw) = get_query_param(&params, "status")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let Some(parsed) = ToolCallStatus::parse_str(st_raw) else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("不支持的 status 参数：{st_raw}") }),
                );
            };
            status = Some(parsed);
        }
        let mut limit: Option<usize> = None;
        if let Some(lim_raw) = get_query_param(&params, "limit")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let Ok(parsed) = lim_raw.parse::<usize>() else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("limit 必须是正整数，收到：{lim_raw}") }),
                );
            };
            if parsed < 1 {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("limit 必须是正整数，收到：{lim_raw}") }),
                );
            }
            limit = Some(parsed.min(MAX_TOOL_CALL_QUERY_LIMIT));
        }
        let sid = get_query_param(&params, "sid")
            .or_else(|| get_query_param(&params, "sessionId"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let sids_vec: Vec<String> = params
            .iter()
            .filter(|(k, _)| k == "sids")
            .flat_map(|(_, v)| v.split(','))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        let sids_opt = (!sids_vec.is_empty()).then_some(sids_vec.as_slice());
        let q = get_query_param(&params, "q");
        let secrets = {
            let cfg = deps.config.read().await;
            collect_config_secrets(&cfg)
        };
        let effective_limit = limit.or_else(|| {
            if sid.is_some() || sids_opt.is_some() {
                Some(1_000)
            } else {
                None
            }
        });
        let calls = deps
            .tool_calls
            .query(sid, sids_opt, status, q, effective_limit, &secrets);
        return panel_json(StatusCode::OK, &json!({ "calls": calls }));
    }

    if method == Method::GET && pathname == "/api/settings" {
        return panel_json(StatusCode::OK, &deps.settings_payload().await);
    }

    if method == Method::POST && pathname == "/api/settings" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };

        let mut next_shell: Option<String> = None;
        let mut next_max_out: Option<u64> = None;
        let mut next_timeout: Option<u64> = None;
        let mut next_log_level: Option<LogLevel> = None;
        let mut next_ingress: Option<IngressMode> = None;
        let mut next_tunnel_url: Option<Option<String>> = None;
        let mut next_cmd_policy: Option<CommandPolicySpec> = None;
        let mut next_retention_days: Option<u32> = None;

        if let Some(v) = body_map.get("shell") {
            let Some(s) = v.as_str() else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "shell 必须是字符串" }),
                );
            };
            if let Err(e) = validate_shell(s) {
                return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e }));
            }
            next_shell = Some(s.trim().to_string());
        }
        if let Some(v) = body_map.get("maxOutputBytes") {
            let Some(n) = v.as_u64().filter(|&n| n >= 1) else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "maxOutputBytes 必须是正整数" }),
                );
            };
            next_max_out = Some(n);
        }
        if let Some(v) = body_map.get("defaultTimeoutMs") {
            let Some(n) = v.as_u64().filter(|&n| n >= 1) else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "defaultTimeoutMs 必须是正整数" }),
                );
            };
            next_timeout = Some(n);
        }
        if let Some(v) = body_map.get("logLevel") {
            let Some(s) = v.as_str().and_then(LogLevel::parse_str) else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "logLevel 只支持 debug / info / warn / error" }),
                );
            };
            next_log_level = Some(s);
        }
        if let Some(v) = body_map.get("ingressMode") {
            let Some(s) = v.as_str() else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "ingressMode 必须是字符串" }),
                );
            };
            match IngressMode::parse_str(s) {
                Ok(m) => next_ingress = Some(m),
                Err(e) => return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
            }
        }
        if let Some(v) = body_map.get("tunnelUrl") {
            match v {
                Value::Null => next_tunnel_url = Some(None),
                Value::String(s) => {
                    let t = s.trim();
                    if t.is_empty() {
                        next_tunnel_url = Some(None);
                    } else if t.chars().any(char::is_whitespace) {
                        return panel_json(
                            StatusCode::BAD_REQUEST,
                            &json!({ "error": "tunnelUrl 不能包含空白字符" }),
                        );
                    } else {
                        next_tunnel_url = Some(Some(t.to_string()));
                    }
                }
                _ => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": "tunnelUrl 必须是字符串" }),
                    );
                }
            }
        }
        if let Some(v) = body_map.get("commandPolicy") {
            let parsed_pol: Result<CommandPolicySpec, String> = match v {
                Value::String(s) => {
                    let t = s.trim();
                    if t.is_empty() {
                        Ok(CommandPolicySpec::default())
                    } else {
                        serde_json::from_str(t)
                            .map_err(|e| format!("commandPolicy JSON 解析失败: {e}"))
                    }
                }
                other => serde_json::from_value(other.clone())
                    .map_err(|e| format!("commandPolicy 格式非法: {e}")),
            };
            match parsed_pol {
                Ok(mut p) => {
                    p.approval_timeout_sec = p.approval_timeout_sec.clamp(15, 600);
                    next_cmd_policy = Some(p);
                }
                Err(e) => return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
            }
        }
        if let Some(v) = body_map.get("historyRetentionDays") {
            let Some(days) = v
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&d| d <= 365)
            else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "historyRetentionDays 必须是 0-365 的整数（默认 7 天）" }),
                );
            };
            next_retention_days = Some(days);
        }

        {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            if let Some(s) = next_shell {
                cfg.shell = s;
            }
            if let Some(n) = next_max_out {
                cfg.max_output_bytes = n;
            }
            if let Some(n) = next_timeout {
                cfg.default_timeout_ms = n;
            }
            if let Some(lv) = next_log_level {
                cfg.log_level = lv;
            }
            if let Some(im) = next_ingress {
                cfg.ingress_mode = im;
            }
            if let Some(tu) = next_tunnel_url {
                cfg.tunnel_url = tu;
            }
            if let Some(cp) = next_cmd_policy {
                cfg.command_policy = cp;
            }
            if let Some(days) = next_retention_days {
                cfg.history_retention_days = days;
                deps.sessions.set_retention_days(days);
                if days > 0 {
                    deps.history_db.enqueue_retention_sweep(days);
                }
            }
            if let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            let secrets = collect_config_secrets(&cfg);
            deps.logs.update_config(cfg.log_level, secrets);
            deps.logs.info(
                "panel.settings",
                &[
                    ("shell", json!(cfg.shell)),
                    ("logLevel", json!(cfg.log_level.as_str())),
                    ("ingressMode", json!(cfg.ingress_mode.as_str())),
                    ("retentionDays", json!(cfg.history_retention_days)),
                ],
            );
        }

        let mut status = deps.status_payload().await;
        if let Some(obj) = status.as_object_mut() {
            obj.insert("settings".into(), deps.settings_payload().await);
        }
        return panel_json(StatusCode::OK, &status);
    }

    if method == Method::GET && pathname == "/api/public-url" {
        let cfg = deps.config.read().await;
        return panel_json(
            StatusCode::OK,
            &json!({ "publicUrl": cfg.public_url.clone().unwrap_or_default() }),
        );
    }

    if method == Method::POST && pathname == "/api/public-url" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let raw_opt: Option<&str> = match body_map.get("publicUrl") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "publicUrl 必须是字符串" }),
                );
            }
        };
        let normalized = match normalize_public_url(raw_opt) {
            Ok(v) => v,
            Err(e) => return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        };
        let out_str = normalized.clone().unwrap_or_default();
        {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            cfg.public_url = normalized.clone();
            if let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
        }
        deps.logs.info(
            "panel.public_url",
            &[("configured", json!(normalized.is_some()))],
        );
        return panel_json(StatusCode::OK, &json!({ "ok": true, "publicUrl": out_str }));
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个接口: {pathname}") }),
    )
}
