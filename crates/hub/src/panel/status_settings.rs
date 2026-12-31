use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use nexus_executor::CommandPolicySpec;
use serde_json::{Value, json};

const CHANGE_PW_FAIL_WINDOW_MS: u64 = 60_000;
const CHANGE_PW_FAIL_LIMIT: usize = 5;

fn change_pw_failures() -> &'static Mutex<HashMap<String, Vec<u64>>> {
    static MAP: OnceLock<Mutex<HashMap<String, Vec<u64>>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn is_change_pw_throttled(scope_key: &str, now: u64) -> bool {
    let Ok(mut map) = change_pw_failures().lock() else {
        return false;
    };
    let cutoff = now.saturating_sub(CHANGE_PW_FAIL_WINDOW_MS);
    let Some(hits) = map.get_mut(scope_key) else {
        return false;
    };
    hits.retain(|&ts| ts > cutoff);
    hits.len() >= CHANGE_PW_FAIL_LIMIT
}

fn record_change_pw_failure(scope_key: &str, now: u64) {
    let Ok(mut map) = change_pw_failures().lock() else {
        return;
    };
    let cutoff = now.saturating_sub(CHANGE_PW_FAIL_WINDOW_MS);
    map.retain(|_, v| {
        v.retain(|&ts| ts > cutoff);
        !v.is_empty()
    });
    if map.len() < 512 || map.contains_key(scope_key) {
        map.entry(scope_key.to_string()).or_default().push(now);
    }
}

fn clear_change_pw_failures(scope_key: &str) {
    if let Ok(mut map) = change_pw_failures().lock() {
        map.remove(scope_key);
    }
}

use crate::config::{
    IngressMode, LogLevel, MAX_AUTO_ARCHIVE_IDLE_HOURS, MAX_HISTORY_RETENTION_DAYS,
    MAX_LOG_RETENTION_DAYS, MIN_LOG_RETENTION_DAYS, ToolAnnotationMode, TunnelMode,
    normalize_log_retention_days, normalize_public_url, save_config_to_path, validate_shell,
};
use crate::log_store::{read_last_hotswap, redact_with_secrets};

use super::guards::{
    get_query_param, is_remote_authenticated, panel_json, parse_query_params, parse_write_json,
    reject_if_remote,
};
use super::history_queries_api::handle_tool_calls_query;
use super::{PanelDeps, collect_config_secrets, collect_effective_secrets};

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
        let (token, secrets) = {
            let cfg = deps.config.read().await;
            (cfg.token.clone(), collect_effective_secrets(&cfg, &deps.logs))
        };
        let log_dir = deps.log_dir.clone();
        let mut last = tokio::task::spawn_blocking(move || read_last_hotswap(&log_dir, &token))
            .await
            .ok()
            .flatten();
        if let Some(ref mut hs) = last
            && let Some(ref d) = hs.detail
        {
            hs.detail = Some(redact_with_secrets(d, &secrets));
        }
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
            collect_effective_secrets(&cfg, &deps.logs)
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
        return handle_tool_calls_query(deps, query).await;
    }

    if method == Method::POST && pathname == "/api/auth/change-password" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let scope_key = deps.config_path.to_string_lossy().into_owned();
        let now = crate::oauth::now_ms();
        if is_change_pw_throttled(&scope_key, now) {
            return panel_json(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({ "error": "原密码验证失败次数过多，请一分钟后再试" }),
            );
        }
        let current_pw = body_map
            .get("currentPassword")
            .and_then(Value::as_str)
            .unwrap_or("");
        let new_pw = body_map
            .get("newPassword")
            .and_then(Value::as_str)
            .unwrap_or("");
        if current_pw.is_empty() || current_pw.len() > crate::auth::MAX_PASSWORD_LEN {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "请填写有效的当前密码" }),
            );
        }
        if current_pw == new_pw {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "新密码不能与当前密码相同" }),
            );
        }
        let (existing_hash, active_username) = {
            let cfg = deps.config.read().await;
            let Some(h) = cfg.admin_password_hash.clone() else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "当前空间未启用账号密码登录" }),
                );
            };
            let user = deps
                .tenant_slug
                .clone()
                .or_else(|| cfg.admin_username.clone());
            (h, user)
        };
        if let Err(e) =
            crate::auth::validate_password_for_user(new_pw, active_username.as_deref())
        {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e }));
        }
        if !crate::auth::verify_password_async(current_pw.to_string(), existing_hash.clone()).await
        {
            record_change_pw_failure(&scope_key, now);
            return panel_json(
                StatusCode::UNAUTHORIZED,
                &json!({ "error": "当前密码不正确" }),
            );
        }
        clear_change_pw_failures(&scope_key);
        let new_session_token = crate::oauth::random_token_b64url("nxr_");
        let new_hash = crate::auth::hash_password_async(new_pw.to_string()).await;
        {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            if cfg.admin_password_hash.as_deref() != Some(existing_hash.as_str()) {
                return panel_json(
                    StatusCode::CONFLICT,
                    &json!({ "error": "密码状态已变更，请重试" }),
                );
            }
            let mut next = cfg.clone();
            next.admin_password_hash = Some(new_hash);
            next.remote_admin_token = Some(new_session_token.clone());
            if let Err(e) = save_config_to_path(&deps.config_path, &next) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存密码配置失败: {e}") }),
                );
            }
            let secrets = collect_config_secrets(&next);
            deps.logs.update_config(next.log_level, secrets);
            deps.logs.add_pinned_secret(new_session_token.clone());
            *cfg = next;
        }
        deps.logs.warn("auth.password_changed", &[]);
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "sessionToken": new_session_token,
            }),
        );
    }

    if method == Method::GET && pathname == "/api/settings" {
        return panel_json(StatusCode::OK, &deps.settings_payload().await);
    }

    if method == Method::POST && pathname == "/api/settings" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };

        if deps.is_tenant() && body_map.contains_key("tunnelUrl") {
            return panel_json(
                StatusCode::FORBIDDEN,
                &json!({ "error": "租户空间的公网入口由管理员统一管理，禁止修改 tunnelUrl" }),
            );
        }

        if is_remote_authenticated() {
            const LOCKED_PURE_ROOT_FIELDS: &[&str] =
                &["token", "remoteAdminToken", "tunnelUrl"];
            const LOCKED_PURE_TENANT_FIELDS: &[&str] =
                &["ingressMode", "token", "remoteAdminToken", "tunnelUrl"];
            const LOCKED_HOST_REMOTE_FIELDS: &[&str] = &[
                "commandPolicy",
                "ingressMode",
                "toolAnnotationMode",
                "shell",
                "localAutoAllowNonSensitive",
                "token",
                "remoteAdminToken",
                "tunnelUrl",
            ];
            let locked_fields: &[&str] = if deps.is_pure_relay_space() {
                if deps.is_tenant() {
                    LOCKED_PURE_TENANT_FIELDS
                } else {
                    LOCKED_PURE_ROOT_FIELDS
                }
            } else {
                LOCKED_HOST_REMOTE_FIELDS
            };
            if let Some(field) = locked_fields.iter().find(|&&k| body_map.contains_key(k)) {
                return panel_json(
                    StatusCode::FORBIDDEN,
                    &json!({
                        "error": format!("远程管理模式禁止修改安全策略字段（{field}），请在本机面板操作")
                    }),
                );
            }
        }

        let mut next_shell: Option<String> = None;
        let mut next_max_out: Option<u64> = None;
        let mut next_timeout: Option<u64> = None;
        let mut next_log_level: Option<LogLevel> = None;
        let mut next_ingress: Option<IngressMode> = None;
        let mut next_tool_annotation_mode: Option<ToolAnnotationMode> = None;
        let mut next_tunnel_url: Option<Option<String>> = None;
        let mut next_cmd_policy: Option<CommandPolicySpec> = None;
        let mut next_history_retention_days: Option<u32> = None;
        let mut next_log_retention_days: Option<u32> = None;
        let mut next_auto_archive_idle_hours: Option<u32> = None;
        let mut next_local_auto_allow: Option<bool> = None;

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
        if let Some(v) = body_map.get("toolAnnotationMode") {
            let Some(s) = v.as_str() else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "toolAnnotationMode 必须是字符串" }),
                );
            };
            match ToolAnnotationMode::parse_str(s) {
                Ok(m) => next_tool_annotation_mode = Some(m),
                Err(e) => return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
            }
        }
        if let Some(v) = body_map.get("tunnelUrl") {
            match v {
                Value::Null => next_tunnel_url = Some(None),
                Value::String(s) => match normalize_public_url(Some(s.as_str())) {
                    Ok(norm) => next_tunnel_url = Some(norm),
                    Err(e) => {
                        let msg = e.replace("publicUrl", "tunnelUrl");
                        return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": msg }));
                    }
                },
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
                .filter(|&d| d <= MAX_HISTORY_RETENTION_DAYS)
            else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "historyRetentionDays 必须是 0-3650 的整数（0 表示关闭历史自动清理）" }),
                );
            };
            next_history_retention_days = Some(days);
        }
        if let Some(v) = body_map.get("logRetentionDays") {
            let Some(raw_days) = v.as_u64().filter(|&n| {
                (MIN_LOG_RETENTION_DAYS as u64..=MAX_LOG_RETENTION_DAYS as u64).contains(&n)
            }) else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "logRetentionDays 必须是 1-365 的整数" }),
                );
            };
            next_log_retention_days = Some(normalize_log_retention_days(raw_days));
        }
        if let Some(v) = body_map.get("autoArchiveIdleHours") {
            let Some(hours) = v
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&h| h <= MAX_AUTO_ARCHIVE_IDLE_HOURS)
            else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "autoArchiveIdleHours 必须是 0-8760 的整数（0 表示关闭空闲自动归档）" }),
                );
            };
            next_auto_archive_idle_hours = Some(hours);
        }

        if let Some(v) = body_map.get("localAutoAllowNonSensitive") {
            let Some(b) = v.as_bool() else {
                return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "localAutoAllowNonSensitive 必须是布尔值" }));
            };
            next_local_auto_allow = Some(b);
        }

        let trigger_sweep = next_history_retention_days.is_some()
            || next_log_retention_days.is_some()
            || next_auto_archive_idle_hours.is_some();

        let notify_tools_changed = {
            let _lock = deps.config_write_lock.lock().await;
            let mut candidate = deps.config.read().await.clone();
            let prev_annotation_mode = candidate.tool_annotation_mode;
            if let Some(s) = next_shell {
                candidate.shell = s;
            }
            if let Some(n) = next_max_out {
                candidate.max_output_bytes = n;
            }
            if let Some(n) = next_timeout {
                candidate.default_timeout_ms = n;
            }
            if let Some(lv) = next_log_level {
                candidate.log_level = lv;
            }
            if let Some(im) = next_ingress {
                candidate.ingress_mode = im;
            }
            if let Some(am) = next_tool_annotation_mode {
                candidate.tool_annotation_mode = am;
            }
            if let Some(tu) = next_tunnel_url {
                candidate.tunnel_url = tu;
            }
            if let Some(cp) = next_cmd_policy {
                candidate.command_policy = cp;
            }
            if let Some(days) = next_history_retention_days {
                candidate.history_retention_days = Some(days);
            }
            if let Some(log_days) = next_log_retention_days {
                candidate.log_retention_days = Some(log_days);
            }
            if let Some(idle_hours) = next_auto_archive_idle_hours {
                candidate.auto_archive_idle_hours = Some(idle_hours);
            }
            if let Some(b) = next_local_auto_allow {
                candidate.local_auto_allow_non_sensitive = b;
            }
            let cfg_path = deps.config_path.clone();
            let to_save = candidate.clone();
            let save_res =
                tokio::task::spawn_blocking(move || save_config_to_path(&cfg_path, &to_save))
                    .await
                    .map_err(|e| format!("配置写盘任务异常: {e}"))
                    .and_then(|r| r);
            if let Err(e) = save_res {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            let secrets = collect_config_secrets(&candidate);
            let pinned_remote = candidate.remote_admin_token.clone();
            let log_level = candidate.log_level;
            let log_fields = [
                ("shell", json!(candidate.shell)),
                ("logLevel", json!(candidate.log_level.as_str())),
                ("ingressMode", json!(candidate.ingress_mode.as_str())),
                (
                    "toolAnnotationMode",
                    json!(candidate.tool_annotation_mode.as_str()),
                ),
                ("historyRetentionDays", json!(candidate.effective_history_retention_days())),
                ("logRetentionDays", json!(candidate.effective_log_retention_days())),
                ("autoArchiveIdleHours", json!(candidate.effective_auto_archive_idle_hours())),
                ("localAutoAllowNonSensitive", json!(candidate.local_auto_allow_non_sensitive)),
            ];
            let changed = prev_annotation_mode != candidate.tool_annotation_mode;
            {
                let mut cfg = deps.config.write().await;
                *cfg = candidate;
            }
            if let Some(days) = next_history_retention_days {
                deps.sessions.set_retention_days(days);
            }
            deps.logs.update_config(log_level, secrets);
            if let Some(rat) = pinned_remote {
                deps.logs.add_pinned_secret(rat);
            }
            deps.logs.info("panel.settings", &log_fields);
            changed
        };

        if let Some(im) = next_ingress {
            deps.tunnels.sync_relay_ingress(im);
        }

        if notify_tools_changed {
            deps.sessions.notify_tools_list_changed();
        }

        if trigger_sweep {
            let ctrl = Arc::clone(&deps.service_ctrl);
            tokio::spawn(async move {
                let _ = ctrl.run_lifecycle_sweep_now(None).await;
            });
        }

        let mut status = deps.status_payload().await;
        if let Some(obj) = status.as_object_mut() {
            obj.insert("settings".into(), deps.settings_payload().await);
        }
        return panel_json(StatusCode::OK, &status);
    }

    if method == Method::GET && pathname == "/api/public-url" {
        if deps.is_tenant() {
            return panel_json(
                StatusCode::OK,
                &json!({ "publicUrl": deps.effective_hub_base_url().await }),
            );
        }
        let cfg = deps.config.read().await;
        let current = if cfg.effective_tunnel_mode() == TunnelMode::External {
            cfg.external_public_url().unwrap_or("").to_string()
        } else {
            cfg.public_url.clone().unwrap_or_default()
        };
        return panel_json(StatusCode::OK, &json!({ "publicUrl": current }));
    }

    if method == Method::POST && pathname == "/api/public-url" {
        if deps.is_tenant() {
            return panel_json(
                StatusCode::FORBIDDEN,
                &json!({ "error": "租户空间的公网入口由管理员统一管理" }),
            );
        }
        if deps.is_pure_relay_space() {
            return panel_json(
                StatusCode::FORBIDDEN,
                &json!({ "error": "纯中继空间禁止通过管理接口修改宿主机公网入口" }),
            );
        }
        if let Err(r) = reject_if_remote("修改自定义公网入口（publicUrl）") {
            return r;
        }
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
            let mut candidate = deps.config.read().await.clone();
            let prev_mode = candidate.effective_tunnel_mode();
            candidate.public_url = normalized.clone();
            if normalized.is_some() && prev_mode == TunnelMode::None {
                // 未启用内置隧道时保存自定义公网 URL，自动启用外部中转模式以打通状态灯与临时媒体链
                candidate.tunnel_mode = Some(TunnelMode::External);
            } else if normalized.is_none()
                && prev_mode == TunnelMode::External
                && candidate.tunnel.is_none()
            {
                // 清空外部中转入口时同步清理遗留的独立 tunnelUrl，避免旧地址继续生效
                candidate.tunnel_url = None;
            }
            let cfg_path = deps.config_path.clone();
            let to_save = candidate.clone();
            let save_res =
                tokio::task::spawn_blocking(move || save_config_to_path(&cfg_path, &to_save))
                    .await
                    .map_err(|e| format!("配置写盘任务异常: {e}"))
                    .and_then(|r| r);
            if let Err(e) = save_res {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            let mut cfg = deps.config.write().await;
            *cfg = candidate;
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
