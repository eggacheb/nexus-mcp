use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};

use crate::config::TunnelMode;
use crate::log_store::sanitize_single_line;
use crate::tunnels::{TunnelOpError, probe_public_tunnel};

use super::{PanelDeps, collect_effective_secrets};
use super::guards::{panel_json, parse_write_json, reject_if_remote};

async fn tunnel_error_response(
    deps: &Arc<PanelDeps>,
    action: &str,
    target_mode: Option<&str>,
    err: TunnelOpError,
) -> Response {
    let secrets = {
        let cfg = deps.config.read().await;
        collect_effective_secrets(&cfg, &deps.logs)
    };
    let safe = sanitize_single_line(&err.message, 240, &secrets);
    if let Some(to) = target_mode {
        deps.logs.warn(
            "panel.tunnel_error",
            &[
                ("action", json!(action)),
                ("to", json!(to)),
                ("err", json!(safe)),
            ],
        );
    } else {
        deps.logs.warn(
            "panel.tunnel_error",
            &[("action", json!(action)), ("err", json!(safe))],
        );
    }
    let code = if err.bad_request {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    panel_json(code, &json!({ "error": safe }))
}

pub(super) async fn handle_service_tunnel_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    // 6. 服务控制（/api/service）
    if method == Method::POST && pathname == "/api/service" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let action = body_map.get("action").and_then(Value::as_str).unwrap_or("");
        if deps.is_tenant() && matches!(action, "start" | "stop" | "restart") {
            return panel_json(
                StatusCode::FORBIDDEN,
                &json!({ "error": "租户空间禁止启停共享主控服务" }),
            );
        }
        if deps.is_pure_relay_space() && matches!(action, "start" | "stop" | "restart") {
            return panel_json(
                StatusCode::FORBIDDEN,
                &json!({ "error": "纯中继空间禁止启停共享主控服务" }),
            );
        }
        if action == "stop"
            && let Err(r) = reject_if_remote("停止主控服务（避免远程管理自锁）")
        {
            return r;
        }
        let op_res = match action {
            "stop" => {
                let r = deps.service_ctrl.stop_mcp().await;
                if r.is_ok() {
                    deps.logs.info("panel.service", &[("action", json!("stop"))]);
                }
                r
            }
            "start" => {
                let r = deps.service_ctrl.start_mcp().await;
                if r.is_ok() {
                    deps.logs.info("panel.service", &[("action", json!("start"))]);
                }
                r
            }
            "restart" => {
                let _ = deps.service_ctrl.stop_mcp().await;
                let r = deps.service_ctrl.start_mcp().await;
                if r.is_ok() {
                    deps.logs.info("panel.service", &[("action", json!("restart"))]);
                }
                r
            }
            "reload" => match deps.service_ctrl.reload_runtime_config().await {
                Ok(loaded_panel_port) => {
                    let cfg = deps.config.read().await;
                    deps.logs.info(
                        "panel.service",
                        &[
                            ("action", json!("reload")),
                            ("root", json!(cfg.root)),
                            ("logLevel", json!(cfg.log_level.as_str())),
                        ],
                    );
                    drop(cfg);
                    if loaded_panel_port != deps.panel_port {
                        deps.logs.warn(
                            "panel.reload_port_pending",
                            &[("panelPort", json!(loaded_panel_port))],
                        );
                    }
                    Ok(())
                }
                Err(e) => Err(e),
            },
            _ => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("未知操作: {action}") }),
                );
            }
        };

        if let Err(err) = op_res {
            let secrets = {
                let cfg = deps.config.read().await;
                collect_effective_secrets(&cfg, &deps.logs)
            };
            let safe = sanitize_single_line(&err, 240, &secrets);
            deps.logs
                .error("panel.service_error", &[("action", json!(action)), ("err", json!(safe))]);
            return panel_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({ "error": format!("操作失败: {safe}") }),
            );
        }
        return panel_json(StatusCode::OK, &deps.status_payload().await);
    }

    // 7. 内置隧道控制（/api/tunnel）
    if method == Method::POST && pathname == "/api/tunnel" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let action = body_map.get("action").and_then(Value::as_str).unwrap_or("");
        if deps.is_tenant() && action != "probe" {
            return panel_json(
                StatusCode::FORBIDDEN,
                &json!({ "error": "租户空间的公网入口由管理员统一管理" }),
            );
        }
        if action != "probe" {
            if deps.is_pure_relay_space() {
                return panel_json(
                    StatusCode::FORBIDDEN,
                    &json!({ "error": "纯中继空间禁止通过管理接口修改或启停宿主机隧道" }),
                );
            }
            if let Err(r) = reject_if_remote("修改或启停公网隧道") {
                return r;
            }
        }
        let mcp_port = deps.service_ctrl.mcp_port();

        match action {
            "mode" => {
                let Some(mode_raw) = body_map.get("mode").and_then(Value::as_str) else {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": "缺少合法的 mode 参数（none / relay / external / quick / tailscale / named）" }),
                    );
                };
                let next_mode = match TunnelMode::parse_str(mode_raw) {
                    Ok(m) => m,
                    Err(e) => return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
                };
                let _lock = deps.config_write_lock.lock().await;
                match deps.tunnels.switch_mode(next_mode, mcp_port).await {
                    Ok((from, to)) => {
                        deps.logs.info(
                            "panel.tunnel",
                            &[
                                ("action", json!("mode")),
                                ("from", json!(from.as_str())),
                                ("to", json!(to.as_str())),
                            ],
                        );
                    }
                    Err(e) => {
                        return tunnel_error_response(deps, "mode", Some(next_mode.as_str()), e)
                            .await;
                    }
                }
            }
            "detect-tailscale" => {
                let ts = deps.tunnels.detect_tailscale(mcp_port).await;
                return panel_json(
                    StatusCode::OK,
                    &json!({
                        "tailscale": ts,
                        "status": deps.status_payload().await,
                    }),
                );
            }
            "start" => {
                let _lock = deps.config_write_lock.lock().await;
                match deps.tunnels.start(mcp_port).await {
                    Ok(res) => {
                        let m = deps.tunnels.active_mode().await;
                        deps.logs.info(
                            "panel.tunnel",
                            &[
                                ("action", json!("start")),
                                ("mode", json!(m.as_str())),
                                ("started", json!(res.started)),
                                ("pid", json!(res.pid)),
                                ("reason", json!(res.reason)),
                            ],
                        );
                    }
                    Err(e) => {
                        return tunnel_error_response(deps, "start", None, e).await;
                    }
                }
            }
            "stop" => match deps.tunnels.stop().await {
                Ok(()) => {
                    let m = deps.tunnels.active_mode().await;
                    deps.logs.info(
                        "panel.tunnel",
                        &[("action", json!("stop")), ("mode", json!(m.as_str()))],
                    );
                }
                Err(e) => {
                    return tunnel_error_response(deps, "stop", None, e).await;
                }
            },
            "configure-named-route" => {
                let _lock = deps.config_write_lock.lock().await;
                let req_url = body_map
                    .get("publicUrl")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                let target_url = match req_url {
                    Some(u) => u,
                    None => {
                        let cfg = deps.config.read().await;
                        cfg.public_url
                            .clone()
                            .or_else(|| cfg.tunnel_url.clone())
                            .unwrap_or_default()
                    }
                };
                match deps
                    .tunnels
                    .configure_named_route(&target_url, mcp_port)
                    .await
                {
                    Ok(route) => {
                        deps.logs.info(
                            "panel.tunnel",
                            &[
                                ("action", json!("configure-named-route")),
                                ("host", json!(route.hostname)),
                                ("port", json!(route.local_port)),
                                ("dnsRouted", json!(route.dns_routed)),
                                ("restarted", json!(route.restarted)),
                            ],
                        );
                        return panel_json(
                            StatusCode::OK,
                            &json!({
                                "ok": true,
                                "route": route,
                                "status": deps.status_payload().await,
                            }),
                        );
                    }
                    Err(e) => {
                        return tunnel_error_response(deps, "configure-named-route", None, e).await;
                    }
                }
            }
            "probe" => {
                let target = if let Some(ref slug) = deps.tenant_slug {
                    // 租户探测严禁回退到请求头 Host（防止 Host SSRF），仅采信静态配置或活跃内置隧道基址
                    let strip_mcp = |u: &str| -> String {
                        u.trim()
                            .trim_end_matches('/')
                            .trim_end_matches("/mcp")
                            .trim_end_matches('/')
                            .to_string()
                    };
                    let tun_pub = deps.tunnels.active_public_url().await;
                    let trusted_root = if !tun_pub.trim().is_empty() {
                        Some(strip_mcp(&tun_pub))
                    } else if let Some(media_pub) = deps.tunnels.active_media_url().await {
                        Some(strip_mcp(&media_pub))
                    } else {
                        let cfg = deps.config.read().await;
                        cfg.public_url
                            .as_deref()
                            .or(cfg.tunnel_url.as_deref())
                            .map(strip_mcp)
                    }
                    .filter(|s| !s.is_empty());
                    trusted_root.map(|base| format!("{base}/t/{slug}"))
                } else {
                    let tun_pub = deps.tunnels.active_public_url().await;
                    let cfg_pub = {
                        let cfg = deps.config.read().await;
                        cfg.public_url
                            .clone()
                            .or_else(|| cfg.tunnel_url.clone())
                    };
                    if !tun_pub.trim().is_empty() {
                        Some(tun_pub)
                    } else {
                        cfg_pub
                    }
                };
                let mut probe =
                    probe_public_tunnel(target.as_deref(), deps.ingress.probe_token()).await;
                if probe.ok {
                    deps.logs.info(
                        "tunnel.probe",
                        &[
                            ("ok", json!(true)),
                            ("status", json!(probe.status)),
                            ("ms", json!(probe.ms)),
                        ],
                    );
                } else {
                    if !deps.is_tenant()
                        && let Some(ref target_url) = target
                        && let Some(hint) = deps.tunnels.named_ingress_hint(target_url, mcp_port).await
                    {
                        let base = probe.error.take().unwrap_or_default();
                        probe.error = Some(if base.is_empty() {
                            hint
                        } else {
                            format!("{base}；{hint}")
                        });
                    }
                    if let Some(ref raw_err) = probe.error {
                        let secrets = {
                            let cfg = deps.config.read().await;
                            collect_effective_secrets(&cfg, &deps.logs)
                        };
                        probe.error = Some(sanitize_single_line(raw_err, 240, &secrets));
                    }
                    deps.logs.warn(
                        "tunnel.probe",
                        &[
                            ("ok", json!(false)),
                            ("ms", json!(probe.ms)),
                            ("err", json!(probe.error)),
                        ],
                    );
                }
                return panel_json(StatusCode::OK, &json!({ "probe": probe }));
            }
            _ => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("未知操作: {action}") }),
                );
            }
        }
        return panel_json(StatusCode::OK, &deps.status_payload().await);
    }

    // 14. 进程优雅关停（/api/shutdown — 立即 200 返回以支持托盘 <800ms 热切换）
    if method == Method::POST && pathname == "/api/shutdown" {
        if deps.is_tenant() {
            return panel_json(
                StatusCode::FORBIDDEN,
                &json!({ "error": "租户空间禁止关停共享主控进程" }),
            );
        }
        if let Err(r) = reject_if_remote("关停主控进程") {
            return r;
        }
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let include_tunnel = match body_map.get("includeTunnel") {
            None => true,
            Some(Value::Bool(b)) => *b,
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "includeTunnel 必须是布尔值" }),
                );
            }
        };
        deps.logs
            .info("panel.shutdown", &[("includeTunnel", json!(include_tunnel))]);
        deps.service_ctrl.trigger_shutdown(include_tunnel);
        return panel_json(
            StatusCode::OK,
            &json!({ "ok": true, "includeTunnel": include_tunnel }),
        );
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个接口: {pathname}") }),
    )
}
