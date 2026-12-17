use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, FromRequestParts, Request, State, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use nexus_executor::wire::{KnockPollRequest, KnockStartRequest, PairRedeemRequest};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::sync::RwLock;
use tokio_util::io::ReaderStream;

use crate::approvals::ApprovalBroker;
use crate::config::{AppConfig, get_runtime_identity};
use crate::history_db::HistoryDb;
use crate::ingress::{IngressGuard, extract_client_ip, handle_icon_request, is_public_request};
use crate::log_store::LogStore;
use crate::mcp::{McpDispatchDeps, handle_authenticated_mcp};
use crate::media::{MediaLinkStore, MediaRecord, parse_media_token};
use crate::node_dist::handle_node_dist_request;
use crate::node_hub::{NodeHub, wrap_upload_body_with_ack};
use crate::oauth::{OAuthProvider, now_ms, safe_equal, stealth_404_response};
use crate::panel::{PanelDeps, PanelServiceControl, dispatch_panel_api_request};
use crate::router::ExecutorRouter;
use crate::sessions::SessionRegistry;
use crate::tool_calls::ToolCallStore;
use crate::tunnels::TunnelCoordinator;
use crate::upstreams::UpstreamManager;

const MAX_OAUTH_BODY_BYTES: usize = 64 * 1024;
const MAX_MCP_BODY_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone)]
pub(crate) struct MainHttpState {
    pub(crate) config: Arc<RwLock<AppConfig>>,
    pub(crate) config_path: PathBuf,
    pub(crate) config_write_lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) data_dir: PathBuf,
    pub(crate) log_dir: PathBuf,
    pub(crate) logs: Arc<LogStore>,
    pub(crate) history_db: Arc<HistoryDb>,
    pub(crate) approvals: Arc<ApprovalBroker>,
    pub(crate) ingress: Arc<IngressGuard>,
    pub(crate) oauth: Arc<OAuthProvider>,
    pub(crate) sessions: Arc<SessionRegistry>,
    pub(crate) tool_calls: Arc<ToolCallStore>,
    pub(crate) media_store: Arc<MediaLinkStore>,
    pub(crate) upstreams: Arc<UpstreamManager>,
    pub(crate) node_hub: Arc<NodeHub>,
    pub(crate) router: Arc<ExecutorRouter>,
    pub(crate) tunnels: Arc<TunnelCoordinator>,
    pub(crate) mcp_port: Arc<AtomicU16>,
    pub(crate) panel_port: Arc<AtomicU16>,
    pub(crate) service_ctrl: Arc<OnceLock<Weak<dyn PanelServiceControl>>>,
}

fn json_simple(status: StatusCode, val: &Value) -> Response {
    let bytes = serde_json::to_vec(val).unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = Response::new(Body::from(bytes));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn resolve_request_public_base_url(
    headers: &HeaderMap,
    cfg: &AppConfig,
    tun_pub: &str,
    mcp_port: u16,
) -> String {
    if let Some(ref pub_u) = cfg.public_url
        && !pub_u.trim().is_empty()
    {
        return pub_u
            .trim()
            .trim_end_matches("/mcp")
            .trim_end_matches('/')
            .to_string();
    }
    if !tun_pub.trim().is_empty() {
        return tun_pub
            .trim()
            .trim_end_matches("/mcp")
            .trim_end_matches('/')
            .to_string();
    }
    if let Some(ref tu) = cfg.tunnel_url
        && !tu.trim().is_empty()
    {
        return tu
            .trim()
            .trim_end_matches("/mcp")
            .trim_end_matches('/')
            .to_string();
    }
    if let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok())
        && !host.trim().is_empty()
    {
        let proto = headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.split(',').next().unwrap_or("http").trim())
            .filter(|&s| s == "https" || s == "http")
            .unwrap_or("http");
        return format!("{proto}://{}", host.trim());
    }
    format!("http://127.0.0.1:{mcp_port}")
}

pub(crate) async fn handle_main_port_request(
    State(state): State<MainHttpState>,
    ConnectInfo(remote_addr): ConnectInfo<SocketAddr>,
    req: Request,
) -> Response {
    let pathname = req.uri().path().to_string();
    let method = req.method().clone();

    // ========================================================================
    // A. 多节点控制面、零落盘流式数据面与客户端自托管分发（/node/*）
    // ========================================================================
    if method == Method::GET
        && (pathname == "/node/install.ps1" || pathname == "/node/install.sh" || pathname == "/node/bin")
    {
        let query = req.uri().query().map(String::from);
        let headers = req.headers().clone();
        let cfg_snapshot = state.config.read().await.clone();
        let tun_pub = state.tunnels.active_public_url().await;
        let mcp_port = state.mcp_port.load(Ordering::Relaxed);
        let hub_base = resolve_request_public_base_url(&headers, &cfg_snapshot, &tun_pub, mcp_port);
        return handle_node_dist_request(
            &pathname,
            query.as_deref(),
            Some(remote_addr),
            &headers,
            &hub_base,
            &state.data_dir,
            &state.node_hub,
        )
        .await;
    }

    if method == Method::POST
        && let Some(ticket) = pathname.strip_prefix("/node/stream/")
        && !ticket.is_empty()
        && !ticket.contains('/')
    {
        return state
            .node_hub
            .handle_stream_upload(ticket, Some(remote_addr), req, &state.ingress)
            .await;
    }

    if method == Method::GET
        && let Some(ticket) = pathname.strip_prefix("/node/stream/")
        && !ticket.is_empty()
        && !ticket.contains('/')
    {
        return state
            .node_hub
            .handle_stream_download(ticket, Some(remote_addr), req.headers(), &state.ingress)
            .await;
    }

    if method == Method::GET && pathname == "/node/ws" {
        let (mut parts, _body) = req.into_parts();
        return match WebSocketUpgrade::from_request_parts(&mut parts, &state).await {
            Ok(ws) => {
                state
                    .node_hub
                    .handle_ws_upgrade(ws, Some(remote_addr), parts.headers, &state.ingress)
                    .await
            }
            Err(_) => json_simple(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "需要合法的 WebSocket Upgrade 请求" }),
            ),
        };
    }

    if method == Method::POST && pathname == "/node/pair" {
        let (parts, body) = req.into_parts();
        let Ok(bytes) = to_bytes(body, MAX_OAUTH_BODY_BYTES).await else {
            return json_simple(
                StatusCode::PAYLOAD_TOO_LARGE,
                &json!({ "error": "配对请求体过大" }),
            );
        };
        let Ok(pair_req) = serde_json::from_slice::<PairRedeemRequest>(&bytes) else {
            return json_simple(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "配对请求 JSON 格式无效" }),
            );
        };
        return state
            .node_hub
            .handle_pair_redeem(Some(remote_addr), &parts.headers, pair_req)
            .await;
    }

    if method == Method::POST && pathname == "/node/knock" {
        let (parts, body) = req.into_parts();
        let Ok(bytes) = to_bytes(body, MAX_OAUTH_BODY_BYTES).await else {
            return json_simple(
                StatusCode::PAYLOAD_TOO_LARGE,
                &json!({ "error": "敲门请求体过大" }),
            );
        };
        let Ok(knock_req) = serde_json::from_slice::<KnockStartRequest>(&bytes) else {
            return json_simple(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "敲门请求 JSON 格式无效" }),
            );
        };
        return state
            .node_hub
            .handle_knock_start(Some(remote_addr), &parts.headers, knock_req);
    }

    if method == Method::POST && pathname == "/node/knock/poll" {
        let (parts, body) = req.into_parts();
        let Ok(bytes) = to_bytes(body, MAX_OAUTH_BODY_BYTES).await else {
            return json_simple(
                StatusCode::PAYLOAD_TOO_LARGE,
                &json!({ "error": "轮询请求体过大" }),
            );
        };
        let Ok(poll_req) = serde_json::from_slice::<KnockPollRequest>(&bytes) else {
            return json_simple(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "轮询请求 JSON 格式无效" }),
            );
        };
        return state
            .node_hub
            .handle_knock_poll(Some(remote_addr), &parts.headers, poll_req);
    }

    // ========================================================================
    // A2. 远程桌面客户端管理 API（/api/* — 静态 Bearer Token 常量时间鉴权 + IP 防爆破锁）
    // ========================================================================
    if pathname == "/api" || pathname.starts_with("/api/") {
        let client_ip = extract_client_ip(Some(remote_addr), req.headers())
            .unwrap_or_else(|| "unknown".to_string());
        let now = now_ms();
        if state.ingress.is_ip_locked(&client_ip, now) {
            state
                .logs
                .warn("api.brute_lock", &[("ip", json!(client_ip)), ("path", json!(pathname))]);
            return json_simple(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({ "error": "管理令牌错误尝试过于频繁，请稍后再试" }),
            );
        }

        let expected_token = state.config.read().await.token.trim().to_string();
        let auth_ok = if expected_token.is_empty() {
            false
        } else {
            req.headers()
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|raw| {
                    let mut parts = raw.trim().splitn(2, char::is_whitespace);
                    let scheme = parts.next()?;
                    let creds = parts.next()?.trim();
                    if scheme.eq_ignore_ascii_case("bearer") && !creds.is_empty() {
                        Some(creds)
                    } else {
                        None
                    }
                })
                .is_some_and(|provided| safe_equal(provided, &expected_token))
        };

        if !auth_ok {
            if state.ingress.record_invalid_token(&client_ip, now) {
                state
                    .logs
                    .warn("api.brute_lock", &[("ip", json!(client_ip)), ("path", json!(pathname))]);
                return json_simple(
                    StatusCode::TOO_MANY_REQUESTS,
                    &json!({ "error": "管理令牌错误尝试过于频繁，请稍后再试" }),
                );
            }
            state
                .logs
                .warn("api.auth_deny", &[("ip", json!(client_ip)), ("path", json!(pathname))]);
            let mut resp = json_simple(
                StatusCode::UNAUTHORIZED,
                &json!({ "error": "未授权：缺少或无效的 Bearer Token" }),
            );
            resp.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer realm=\"nexus-mcp\""),
            );
            return resp;
        }

        let Some(service_ctrl) = state.service_ctrl.get().and_then(Weak::upgrade) else {
            return json_simple(
                StatusCode::SERVICE_UNAVAILABLE,
                &json!({ "error": "主控服务尚未就绪或正在关闭" }),
            );
        };

        let panel_deps = Arc::new(PanelDeps {
            panel_port: state.panel_port.load(Ordering::Relaxed),
            local_panel_token: String::new(),
            config: Arc::clone(&state.config),
            config_path: state.config_path.clone(),
            config_write_lock: Arc::clone(&state.config_write_lock),
            log_dir: state.log_dir.clone(),
            logs: Arc::clone(&state.logs),
            history_db: Arc::clone(&state.history_db),
            approvals: Arc::clone(&state.approvals),
            sessions: Arc::clone(&state.sessions),
            tool_calls: Arc::clone(&state.tool_calls),
            oauth: Arc::clone(&state.oauth),
            ingress: Arc::clone(&state.ingress),
            upstreams: Arc::clone(&state.upstreams),
            media_store: Arc::clone(&state.media_store),
            node_hub: Arc::clone(&state.node_hub),
            router: Arc::clone(&state.router),
            tunnels: Arc::clone(&state.tunnels),
            service_ctrl,
        });
        return dispatch_panel_api_request(&panel_deps, req, true).await;
    }

    // ========================================================================
    // B. 阶段 ①：公网隐身门禁（Google CIDR + User-Agent + Probe 穿透）
    // ========================================================================
    let (parts, body) = req.into_parts();
    let headers = parts.headers;
    let query = parts.uri.query().map(String::from);
    let cfg_snapshot = state.config.read().await.clone();

    if let Some(gate_resp) = state.ingress.enforce_ingress_gate(
        Some(remote_addr),
        &headers,
        &pathname,
        cfg_snapshot.ingress_mode,
        &state.logs,
    ) {
        return gate_resp;
    }

    // ========================================================================
    // C. 本机 /health 与连接器品牌图标
    // ========================================================================
    if method == Method::GET && pathname == "/health" {
        let id = get_runtime_identity();
        return json_simple(
            StatusCode::OK,
            &json!({
                "ok": true,
                "version": id.version,
                "buildId": id.build_id,
                "startedAt": id.started_at,
                "pid": id.pid,
                "sessions": state.sessions.active_count(),
                "onlineNodes": 1 + state.node_hub.online_count(),
            }),
        );
    }

    if let Some(icon_resp) = handle_icon_request(&method, &pathname) {
        return icon_resp;
    }

    let tun_pub = state.tunnels.active_public_url().await;
    let mcp_port = state.mcp_port.load(Ordering::Relaxed);
    let public_base_url =
        resolve_request_public_base_url(&headers, &cfg_snapshot, &tun_pub, mcp_port);

    // ========================================================================
    // D. 阶段 ② & ③：OAuth 2.1 动态注册、PKCE 授权与并发宽限期刷新
    // ========================================================================
    if OAuthProvider::is_oauth_path(&pathname) {
        if let Some(lock_resp) = state.ingress.enforce_pairing_lock(
            Some(remote_addr),
            &headers,
            &pathname,
            state.oauth.is_pairing_open(),
            &state.logs,
        ) {
            return lock_resp;
        }
        let Ok(body_bytes) = to_bytes(body, MAX_OAUTH_BODY_BYTES).await else {
            return json_simple(
                StatusCode::PAYLOAD_TOO_LARGE,
                &json!({ "error": "invalid_request", "error_description": "请求体超过上限" }),
            );
        };
        let client_ip = extract_client_ip(Some(remote_addr), &headers)
            .unwrap_or_else(|| "unknown".to_string());
        return state.oauth.handle_request(
            &method,
            &pathname,
            query.as_deref(),
            &headers,
            &body_bytes,
            &client_ip,
            &cfg_snapshot.token,
            &public_base_url,
            &state.ingress,
            &state.logs,
        );
    }

    // ========================================================================
    // E. 阶段 ④：一次性媒体下载链接（/media/:token — 本机与远端零落盘流式代理）
    // ========================================================================
    if let Some(media_tok) = parse_media_token(&pathname) {
        if method != Method::GET {
            return stealth_404_response();
        }
        return serve_ephemeral_media(&state, media_tok).await;
    }

    // ========================================================================
    // F. 阶段 ⑤–⑧：MCP Streamable HTTP 核心端点（/mcp）
    // ========================================================================
    if pathname == "/mcp" {
        let configured_urls = [
            cfg_snapshot.public_url.as_deref(),
            cfg_snapshot.tunnel_url.as_deref(),
            cfg_snapshot.tailscale_url.as_deref(),
        ];
        if let Some(host_err) = state.ingress.enforce_mcp_host_and_origin(
            Some(remote_addr),
            &headers,
            cfg_snapshot.ingress_mode,
            &configured_urls,
            &state.logs,
        ) {
            return host_err;
        }

        let mcp_deps = McpDispatchDeps {
            config: Arc::clone(&state.config),
            sessions: Arc::clone(&state.sessions),
            router: Arc::clone(&state.router),
            upstreams: Arc::clone(&state.upstreams),
            media_store: Arc::clone(&state.media_store),
            tool_calls: Arc::clone(&state.tool_calls),
            logs: Arc::clone(&state.logs),
            approvals: Arc::clone(&state.approvals),
            history_db: Some(Arc::clone(&state.history_db)),
        };

        if let Some(auth_err) = state.ingress.enforce_mcp_auth(
            &method,
            Some(remote_addr),
            &headers,
            &cfg_snapshot.token,
            &public_base_url,
            &state.oauth,
            &state.logs,
        ) {
            return auth_err;
        }

        let body_bytes = if method == Method::POST {
            match to_bytes(body, MAX_MCP_BODY_BYTES).await {
                Ok(b) => b,
                Err(_) => {
                    return json_simple(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        &json!({
                            "jsonrpc": "2.0",
                            "error": { "code": -32600, "message": "MCP 请求体超过 4MiB 上限" },
                            "id": Value::Null,
                        }),
                    );
                }
            }
        } else {
            bytes::Bytes::new()
        };

        let active_media_origin = state.tunnels.active_media_url().await;
        return handle_authenticated_mcp(
            &mcp_deps,
            method,
            headers,
            body_bytes,
            public_base_url,
            active_media_origin,
        )
        .await;
    }

    if is_public_request(Some(remote_addr), &headers) {
        stealth_404_response()
    } else {
        json_simple(
            StatusCode::NOT_FOUND,
            &json!({ "error": format!("未找到端点: {pathname}") }),
        )
    }
}

async fn serve_ephemeral_media(state: &MainHttpState, token: &str) -> Response {
    let Some(record) = state.media_store.consume(token) else {
        return stealth_404_response();
    };

    match record {
        MediaRecord::Buffer { data, mime_type } => {
            let len = data.len();
            let mut resp = Response::new(Body::from(data));
            *resp.status_mut() = StatusCode::OK;
            if let Ok(ct) = HeaderValue::from_str(&mime_type) {
                resp.headers_mut().insert(header::CONTENT_TYPE, ct);
            }
            if let Ok(cl) = HeaderValue::from_str(&len.to_string()) {
                resp.headers_mut().insert(header::CONTENT_LENGTH, cl);
            }
            resp.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            resp.headers_mut().insert(
                HeaderName::from_static("x-content-type-options"),
                HeaderValue::from_static("nosniff"),
            );
            resp
        }
        MediaRecord::File {
            node_id,
            root,
            target_path,
            mime_type,
            expected_bytes,
        } => {
            if node_id == "local" {
                const MAX_LOCAL_MEDIA_BYTES: u64 = 40 * 1024 * 1024;
                let verify_res = tokio::task::spawn_blocking(move || {
                    nexus_executor::open_verified_file_for_stream(&root, &target_path, None)
                })
                .await;
                let Ok(Ok(verified)) = verify_res else {
                    return stealth_404_response();
                };
                if verified.sniffed_mime.is_none() || verified.bytes > MAX_LOCAL_MEDIA_BYTES {
                    return stealth_404_response();
                }
                let len = verified.bytes;
                let effective_mime = verified.sniffed_mime.unwrap_or(mime_type.as_str());
                let bounded_file =
                    tokio::fs::File::from_std(verified.file).take(MAX_LOCAL_MEDIA_BYTES);
                let stream = ReaderStream::with_capacity(bounded_file, 64 * 1024);
                let mut resp = Response::new(Body::from_stream(stream));
                *resp.status_mut() = StatusCode::OK;
                if let Ok(ct) = HeaderValue::from_str(effective_mime) {
                    resp.headers_mut().insert(header::CONTENT_TYPE, ct);
                }
                if len > 0
                    && let Ok(cl) = HeaderValue::from_str(&len.to_string())
                {
                    resp.headers_mut().insert(header::CONTENT_LENGTH, cl);
                }
                resp.headers_mut().insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("private, no-store"),
                );
                resp.headers_mut().insert(
                    HeaderName::from_static("x-content-type-options"),
                    HeaderValue::from_static("nosniff"),
                );
                resp
            } else {
                let max_b = expected_bytes
                    .saturating_add(1024 * 1024)
                    .max(64 * 1024 * 1024);
                let Ok((size_bytes, _mime_opt, incoming, _done_rx)) = state
                    .node_hub
                    .request_node_upload_stream(&node_id, root, target_path, Some(max_b))
                    .await
                else {
                    return json_simple(
                        StatusCode::BAD_GATEWAY,
                        &json!({ "error": "远端节点离线或拒绝打开媒体流" }),
                    );
                };
                let content_len = incoming.content_length.or(Some(size_bytes));
                let stream_body = wrap_upload_body_with_ack(incoming);
                let mut resp = Response::new(stream_body);
                *resp.status_mut() = StatusCode::OK;
                if let Ok(ct) = HeaderValue::from_str(&mime_type) {
                    resp.headers_mut().insert(header::CONTENT_TYPE, ct);
                }
                if let Some(cl_num) = content_len
                    && let Ok(cl) = HeaderValue::from_str(&cl_num.to_string())
                {
                    resp.headers_mut().insert(header::CONTENT_LENGTH, cl);
                }
                resp.headers_mut().insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("private, no-store"),
                );
                resp.headers_mut().insert(
                    HeaderName::from_static("x-content-type-options"),
                    HeaderValue::from_static("nosniff"),
                );
                resp
            }
        }
    }
}
