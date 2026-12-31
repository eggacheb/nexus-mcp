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
use crate::ingress::{
    ICON_PNG, ICON_SVG, IngressGuard, is_lan_direct_request, is_public_request,
};
use crate::log_store::LogStore;
use crate::mcp::{McpDispatchDeps, handle_authenticated_mcp};
use crate::media::{MediaLinkStore, MediaRecord, parse_media_token};
use crate::node_dist::{build_dist_manifest_json_with_urls, etag_matches, handle_node_dist_request_with_mode, load_or_init_dist_secret, sign_dist_ticket_bucketed};
use crate::node_hub::{NodeHub, wrap_upload_body_with_ack};
use crate::oauth::{OAuthProvider, now_ms, safe_equal, stealth_404_response};
use crate::panel::{PanelDeps, PanelServiceControl, dispatch_panel_api_request};
use crate::router::ExecutorRouter;
use crate::sessions::SessionRegistry;
use crate::tenants::{TenantManager, extract_tenant_route};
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
    pub(crate) shared_node_dist_dir: PathBuf,
    pub(crate) disable_node_dist: bool,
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
    pub(crate) tenant_slug: Option<String>,
    pub(crate) tenants: Option<Arc<TenantManager>>,
    pub(crate) root_config: Option<Arc<RwLock<AppConfig>>>,
    pub(crate) root_tunnels: Option<Arc<TunnelCoordinator>>,
}

fn json_simple(status: StatusCode, val: &Value) -> Response {
    let bytes = serde_json::to_vec(val).unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = Response::new(Body::from(bytes));
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(
        header::X_FRAME_OPTIONS,
        HeaderValue::from_static("DENY"),
    );
    h.insert(
        header::PRAGMA,
        HeaderValue::from_static("no-cache"),
    );
    h.insert(
        HeaderName::from_static("x-robots-tag"),
        HeaderValue::from_static("noindex, nofollow"),
    );
    resp
}

struct CachedStaticAsset {
    etag: String,
    gzip: Option<Vec<u8>>,
}

fn build_cached_static_asset(raw: &[u8], compress: bool) -> CachedStaticAsset {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(raw);
    let mut hex16 = String::with_capacity(16);
    for b in &digest[..8] {
        hex16.push_str(&format!("{b:02x}"));
    }
    let gzip = if compress {
        use std::io::Write as _;
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        if enc.write_all(raw).is_ok() {
            enc.finish().ok().filter(|gz| gz.len() < raw.len())
        } else {
            None
        }
    } else {
        None
    };
    CachedStaticAsset {
        etag: format!("\"{hex16}\""),
        gzip,
    }
}

fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|val| {
            val.split(',').any(|item| {
                let mut parts = item.trim().split(';');
                let enc = parts.next().unwrap_or("").trim();
                if !enc.eq_ignore_ascii_case("gzip") {
                    return false;
                }
                !parts.any(|p| p.trim().eq_ignore_ascii_case("q=0"))
            })
        })
}

fn serve_cached_static_asset(
    method: &Method,
    req_headers: &HeaderMap,
    content_type: &'static str,
    raw: &'static [u8],
    meta: &CachedStaticAsset,
    cache_control: &'static str,
) -> Response {
    if *method != Method::GET && *method != Method::HEAD {
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
        resp.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return resp;
    }
    let use_gzip = meta.gzip.is_some() && accepts_gzip(req_headers);
    let apply_headers = |resp: &mut Response, len: usize| {
        let h = resp.headers_mut();
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache_control));
        h.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        if let Ok(ev) = HeaderValue::from_str(&meta.etag) {
            h.insert(header::ETAG, ev);
        }
        if use_gzip {
            h.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        }
        if let Ok(cl) = HeaderValue::from_str(&len.to_string()) {
            h.insert(header::CONTENT_LENGTH, cl);
        }
    };
    if let Some(inm) = req_headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok())
        && etag_matches(inm, &meta.etag)
    {
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::NOT_MODIFIED;
        apply_headers(&mut resp, 0);
        return resp;
    }
    let payload: &[u8] = if use_gzip {
        meta.gzip.as_deref().unwrap_or(raw)
    } else {
        raw
    };
    let len = payload.len();
    let body = if *method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(payload.to_vec())
    };
    let mut resp = Response::new(body);
    *resp.status_mut() = StatusCode::OK;
    apply_headers(&mut resp, len);
    resp
}

fn handle_cached_icon_request(method: &Method, req_headers: &HeaderMap, pathname: &str) -> Option<Response> {
    static SVG_META: OnceLock<CachedStaticAsset> = OnceLock::new();
    static PNG_META: OnceLock<CachedStaticAsset> = OnceLock::new();
    match pathname {
        "/favicon.svg" => {
            let meta = SVG_META.get_or_init(|| build_cached_static_asset(ICON_SVG.as_bytes(), true));
            Some(serve_cached_static_asset(
                method,
                req_headers,
                "image/svg+xml; charset=utf-8",
                ICON_SVG.as_bytes(),
                meta,
                "public, max-age=604800, immutable",
            ))
        }
        "/icon.png" | "/apple-touch-icon.png" | "/favicon.ico" => {
            let meta = PNG_META.get_or_init(|| build_cached_static_asset(ICON_PNG, false));
            Some(serve_cached_static_asset(
                method,
                req_headers,
                "image/png",
                ICON_PNG,
                meta,
                "public, max-age=604800, immutable",
            ))
        }
        _ => None,
    }
}

fn is_cross_site_login_request(headers: &HeaderMap, expected_origin: &str) -> bool {
    for val in headers.get_all("sec-fetch-site") {
        let Ok(sfs) = val.to_str() else {
            return true;
        };
        let v = sfs.trim().to_ascii_lowercase();
        if !v.is_empty() && v != "same-origin" && v != "none" {
            return true;
        }
    }
    for val in headers.get_all(header::ORIGIN) {
        let Ok(origin) = val.to_str() else {
            return true;
        };
        let raw = origin.trim();
        if raw.is_empty() {
            return true;
        }
        let Ok(parsed_orig) = url::Url::parse(raw) else {
            return true;
        };
        let Ok(parsed_exp) = url::Url::parse(expected_origin) else {
            return true;
        };
        if parsed_orig.origin() != parsed_exp.origin() {
            return true;
        }
    }
    false
}

fn resolve_request_public_base_url(
    headers: &HeaderMap,
    cfg: &AppConfig,
    tun_pub: &str,
    mcp_port: u16,
    trust_forwarded_proto: bool,
) -> String {
    if cfg.effective_tunnel_mode() == crate::config::TunnelMode::Relay && !tun_pub.trim().is_empty()
    {
        return tun_pub
            .trim()
            .trim_end_matches("/mcp")
            .trim_end_matches('/')
            .to_string();
    }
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
    if let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
        let trimmed = host.trim();
        if !trimmed.is_empty()
            && !trimmed.chars().any(|c| {
                c.is_control()
                    || c.is_whitespace()
                    || matches!(c, '/' | '\\' | '@' | '?' | '#')
            })
        {
            let proto = if trust_forwarded_proto {
                headers
                    .get("x-forwarded-proto")
                    .and_then(|v| v.to_str().ok())
                    .map(|s| s.split(',').next().unwrap_or("http").trim())
                    .filter(|&s| s == "https" || s == "http")
                    .unwrap_or("http")
            } else {
                "http"
            };
            let candidate = format!("{proto}://{trimmed}");
            if let Ok(parsed) = url::Url::parse(&candidate)
                && parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.path() == "/"
                && parsed.query().is_none()
                && parsed.fragment().is_none()
            {
                return candidate;
            }
        }
    }
    format!("http://127.0.0.1:{mcp_port}")
}

fn rewrite_request_path(req: &mut Request, new_path: &str) {
    let path_and_query = match req.uri().query() {
        Some(q) if !q.is_empty() => format!("{new_path}?{q}"),
        _ => new_path.to_string(),
    };
    if let Ok(parsed_uri) = path_and_query.parse::<axum::http::Uri>() {
        *req.uri_mut() = parsed_uri;
    }
}

async fn resolve_scoped_base_urls(
    state: &MainHttpState,
    remote_addr: SocketAddr,
    headers: &HeaderMap,
    cfg_snapshot: &AppConfig,
) -> (String, String) {
    let mcp_port = state.mcp_port.load(Ordering::Relaxed);
    let trust_forwarded_proto = state.ingress.is_trusted_proxy_peer(Some(remote_addr));
    let root_origin = if let Some(ref root_cfg_lock) = state.root_config {
        let root_cfg = root_cfg_lock.read().await.clone();
        let root_tun = match state.root_tunnels {
            Some(ref rt) => rt.active_public_url().await,
            None => state.tunnels.active_public_url().await,
        };
        resolve_request_public_base_url(
            headers,
            &root_cfg,
            &root_tun,
            mcp_port,
            trust_forwarded_proto,
        )
    } else {
        let tun_pub = state.tunnels.active_public_url().await;
        resolve_request_public_base_url(
            headers,
            cfg_snapshot,
            &tun_pub,
            mcp_port,
            trust_forwarded_proto,
        )
    };
    let clean_origin = root_origin.trim_end_matches('/').to_string();
    let effective_base = match state.tenant_slug.as_deref() {
        Some(slug) => format!("{clean_origin}/t/{slug}"),
        None => clean_origin.clone(),
    };
    (clean_origin, effective_base)
}

pub(crate) async fn handle_main_port_request(
    State(state): State<MainHttpState>,
    ConnectInfo(remote_addr): ConnectInfo<SocketAddr>,
    mut req: Request,
) -> Response {
    let raw_pathname = req.uri().path().to_string();
    let is_pub_req = is_public_request(Some(remote_addr), req.headers());

    // 前置校验：拒绝包含多个 Origin 请求头的请求（覆盖根主控与所有租户全路径）
    let origin_count = req.headers().get_all(header::ORIGIN).iter().count();
    if origin_count > 1 {
        let client_ip = state
            .ingress
            .extract_client_ip(Some(remote_addr), req.headers())
            .unwrap_or_else(|| "unknown".to_string());
        state.logs.warn(
            "http.multi_origin_reject",
            &[
                ("ip", json!(client_ip)),
                ("path", json!(raw_pathname)),
                ("count", json!(origin_count)),
            ],
        );
        if is_pub_req {
            return stealth_404_response();
        }
        return json_simple(
            StatusCode::FORBIDDEN,
            &json!({ "error": "拒绝包含多个 Origin 请求头的请求" }),
        );
    }

    // 单域名多租户路径前缀路由（/t/<slug>/* 与 RFC 9728 / RFC 8414 路径插入式 /.well-known/*/t/<slug>*）
    if let Some(route) = extract_tenant_route(&raw_pathname) {
        let Some(ref mgr) = state.tenants else {
            return stealth_404_response();
        };
        let Some(tenant_state) = mgr.get_enabled_state(&route.slug).await else {
            if is_pub_req {
                return stealth_404_response();
            }
            return json_simple(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("租户空间不存在或已停用: {}", route.slug) }),
            );
        };
        rewrite_request_path(&mut req, &route.inner_pathname);
        return handle_scoped_request(tenant_state, remote_addr, req).await;
    }

    handle_scoped_request(state, remote_addr, req).await
}

async fn handle_scoped_request(
    state: MainHttpState,
    remote_addr: SocketAddr,
    req: Request,
) -> Response {
    let pathname = req.uri().path().to_string();
    let method = req.method().clone();
    let is_pub_req = is_public_request(Some(remote_addr), req.headers());

    // ========================================================================
    // A. 多节点控制面、零落盘流式数据面与客户端自托管分发（/node/*）
    // ========================================================================
    if (method == Method::GET || method == Method::HEAD)
        && (pathname == "/node/install.ps1"
            || pathname == "/node/install.sh"
            || pathname == "/node/bin"
            || pathname == "/node/pkg"
            || pathname == "/node/manifest"
            || pathname.starts_with("/node/dl/"))
    {
        // 纯服务端/多租户中继模式可显式关闭安装包与脚本分发；/node/manifest 仍对已授权请求返回 available:false 供回退 GitHub Releases
        if state.disable_node_dist
            && pathname != "/node/manifest"
            && pathname != "/node/install.sh"
            && pathname != "/node/install.ps1"
        {
            return stealth_404_response();
        }
        let query = req.uri().query().map(String::from);
        let headers = req.headers().clone();
        let cfg_snapshot = state.config.read().await.clone();
        let (_, hub_base) =
            resolve_scoped_base_urls(&state, remote_addr, &headers, &cfg_snapshot).await;
        return handle_node_dist_request_with_mode(
            &pathname,
            query.as_deref(),
            Some(remote_addr),
            &headers,
            &hub_base,
            &state.shared_node_dist_dir,
            &state.node_hub,
            state.disable_node_dist,
            method == Method::HEAD,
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
            Err(_) => {
                if is_pub_req {
                    state.logs.warn("node.ws.bad_upgrade", &[("path", json!(pathname))]);
                    return stealth_404_response();
                }
                json_simple(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "需要合法的 WebSocket Upgrade 请求" }),
                )
            }
        };
    }

    if method == Method::POST && pathname == "/node/pair" {
        let (parts, body) = req.into_parts();
        let Ok(bytes) = to_bytes(body, MAX_OAUTH_BODY_BYTES).await else {
            if is_pub_req {
                state.logs.warn("node.pair.body_too_large", &[]);
                return stealth_404_response();
            }
            return json_simple(
                StatusCode::PAYLOAD_TOO_LARGE,
                &json!({ "error": "配对请求体过大" }),
            );
        };
        let Ok(pair_req) = serde_json::from_slice::<PairRedeemRequest>(&bytes) else {
            if is_pub_req {
                state.logs.warn("node.pair.invalid_json", &[]);
                return stealth_404_response();
            }
            return json_simple(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "配对请求 JSON 格式无效" }),
            );
        };
        return state
            .node_hub
            .handle_pair_redeem_with_ingress(
                Some(remote_addr),
                &parts.headers,
                pair_req,
                &state.ingress,
            )
            .await;
    }

    if method == Method::POST && pathname == "/node/knock" {
        // 租户空间禁用局域网免码敲门，且读体前先判定局域网直连，公网请求进门即回隐身 404
        if state.tenant_slug.is_some() || !is_lan_direct_request(Some(remote_addr), req.headers()) {
            state.logs.warn("node.knock.non_lan_reject", &[("path", json!(pathname))]);
            return stealth_404_response();
        }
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
        // 租户空间禁用局域网免码敲门，且读体前先判定局域网直连，公网请求进门即回隐身 404
        if state.tenant_slug.is_some() || !is_lan_direct_request(Some(remote_addr), req.headers()) {
            state.logs.warn("node.knock_poll.non_lan_reject", &[("path", json!(pathname))]);
            return stealth_404_response();
        }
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
    // A1. 统一账号密码登录入口（POST /api/auth/login 与 /t/<slug>/api/auth/login）
    //     使用 PBKDF2-HMAC-SHA256 恒定时间校验 + 防枚举虚拟耗时 + IP 防爆破锁，
    //     按账号自动路由到管理员根空间或租户隔离空间并返回可吊销会话令牌。
    // ========================================================================
    if method == Method::POST && pathname == "/api/auth/login" {
        let client_ip = state
            .ingress
            .extract_client_ip(Some(remote_addr), req.headers())
            .unwrap_or_else(|| "unknown".to_string());
        let now = now_ms();
        if state.ingress.is_ip_locked(&client_ip, now) {
            state
                .logs
                .warn("auth.login.brute_lock", &[("ip", json!(client_ip))]);
            return json_simple(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({ "error": "登录失败次数过多，请稍后再试" }),
            );
        }

        let (parts, body) = req.into_parts();
        let Ok(bytes) = to_bytes(body, 8 * 1024).await else {
            return json_simple(
                StatusCode::PAYLOAD_TOO_LARGE,
                &json!({ "error": "登录请求体过大" }),
            );
        };
        let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&bytes) else {
            return json_simple(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "登录请求格式无效" }),
            );
        };
        let raw_user = map
            .get("username")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let raw_pass = map
            .get("password")
            .and_then(Value::as_str)
            .unwrap_or("");
        if raw_user.is_empty() || raw_pass.is_empty() {
            return json_simple(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "请输入账号和密码" }),
            );
        }
        if raw_user.len() > 64 || raw_pass.len() > crate::auth::MAX_PASSWORD_LEN {
            return json_simple(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "账号或密码长度超出限制" }),
            );
        }

        let cfg_snap = state.config.read().await.clone();
        let (clean_origin, _) =
            resolve_scoped_base_urls(&state, remote_addr, &parts.headers, &cfg_snap).await;

        // 拦截跨站浏览器发起的登录请求（桌面原生客户端无 Origin / Sec-Fetch-Site 头，不受影响）
        if is_cross_site_login_request(&parts.headers, &clean_origin) {
            state.logs.warn(
                "auth.login.cross_origin_reject",
                &[("ip", json!(client_ip))],
            );
            return json_simple(
                StatusCode::FORBIDDEN,
                &json!({ "error": "拒绝跨站登录请求" }),
            );
        }

        // IP + 账号双维度防爆破锁（抵御多 IP 分布式撞库）
        let acct_lock_key = format!("login_acct:{}", raw_user.to_ascii_lowercase());
        if state.ingress.is_ip_locked(&acct_lock_key, now) {
            state.logs.warn(
                "auth.login.acct_lock",
                &[("ip", json!(client_ip))],
            );
            return json_simple(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({ "error": "登录失败次数过多，请稍后再试" }),
            );
        }

        let mut verified_pbkdf2 = false;
        let login_result: Option<Value> = if let Some(ref slug) = state.tenant_slug {
            if raw_user.eq_ignore_ascii_case(slug)
                && let Some(ref hash) = cfg_snap.admin_password_hash
            {
                verified_pbkdf2 = true;
                if crate::auth::verify_password_async(raw_pass.to_string(), hash.clone()).await
                    && let Ok(Some(tok)) = cfg_snap.validated_remote_admin_token()
                {
                    let space_url = format!("{clean_origin}/t/{slug}");
                    let mcp_url = format!("{space_url}/mcp");
                    Some(json!({
                        "ok": true,
                        "role": "user",
                        "username": slug,
                        "tenantSlug": slug,
                        "spaceUrl": space_url,
                        "mcpUrl": mcp_url,
                        "sessionToken": tok,
                    }))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            let root_user = cfg_snap
                .admin_username
                .as_deref()
                .unwrap_or("admin");
            if raw_user.eq_ignore_ascii_case(root_user)
                && let Some(ref hash) = cfg_snap.admin_password_hash
            {
                verified_pbkdf2 = true;
                if crate::auth::verify_password_async(raw_pass.to_string(), hash.clone()).await
                    && let Ok(Some(tok)) = cfg_snap.validated_remote_admin_token()
                {
                    let mcp_url = format!("{clean_origin}/mcp");
                    Some(json!({
                        "ok": true,
                        "role": "admin",
                        "username": root_user,
                        "tenantSlug": Value::Null,
                        "spaceUrl": clean_origin,
                        "mcpUrl": mcp_url,
                        "sessionToken": tok,
                    }))
                } else {
                    None
                }
            } else if let Some(ref mgr) = state.tenants {
                let (ran_pbkdf2, tenant_res) = mgr
                    .authenticate_tenant_login(raw_user, raw_pass, &clean_origin)
                    .await;
                verified_pbkdf2 = ran_pbkdf2;
                tenant_res
            } else {
                None
            }
        };

        if let Some(payload) = login_result {
            state.logs.info(
                "auth.login.ok",
                &[
                    ("ip", json!(client_ip)),
                    ("username", payload["username"].clone()),
                    ("role", payload["role"].clone()),
                ],
            );
            return json_simple(StatusCode::OK, &payload);
        }

        if !verified_pbkdf2 {
            crate::auth::dummy_verify_password_async(raw_pass.to_string()).await;
        }
        let ip_locked = state.ingress.record_invalid_token(&client_ip, now);
        let acct_locked = state.ingress.record_invalid_token(&acct_lock_key, now);
        let locked = ip_locked || acct_locked;
        state.logs.warn(
            if locked { "auth.login.brute_lock" } else { "auth.login.deny" },
            &[("ip", json!(client_ip))],
        );
        if locked {
            return json_simple(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({ "error": "登录失败次数过多，请稍后再试" }),
            );
        }
        return json_simple(
            StatusCode::UNAUTHORIZED,
            &json!({ "error": "账号或密码错误" }),
        );
    }

    // ========================================================================
    // A2. 远程桌面客户端管理 API（/api/* — 独立 remoteAdminToken 常量时间鉴权 + IP 防爆破锁，ADR-0020）
    // ========================================================================
    if pathname == "/api" || pathname.starts_with("/api/") {
        let is_pub = is_public_request(Some(remote_addr), req.headers());
        let client_ip = state
            .ingress
            .extract_client_ip(Some(remote_addr), req.headers())
            .unwrap_or_else(|| "unknown".to_string());
        let now = now_ms();

        let expected_token_opt = {
            let cfg = state.config.read().await;
            match cfg.validated_remote_admin_token() {
                Ok(Some(t)) => Some(t.to_string()),
                Ok(None) | Err(_) => None,
            }
        };

        let Some(expected_token) = expected_token_opt else {
            state
                .logs
                .warn("api.remote_disabled", &[("ip", json!(client_ip)), ("path", json!(pathname))]);
            if is_pub {
                return stealth_404_response();
            }
            return json_simple(
                StatusCode::FORBIDDEN,
                &json!({ "error": "远程管理未开启：请在服务端 config.json 配置独立的 remoteAdminToken（至少 16 位且与 MCP 令牌不同）" }),
            );
        };

        if state.ingress.is_ip_locked(&client_ip, now) {
            state
                .logs
                .warn("api.brute_lock", &[("ip", json!(client_ip)), ("path", json!(pathname))]);
            if is_pub {
                return stealth_404_response();
            }
            return json_simple(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({ "error": "远程管理令牌错误尝试过于频繁，请稍后再试" }),
            );
        }

        let auth_ok = req
            .headers()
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
            .is_some_and(|provided| safe_equal(provided, &expected_token));

        if !auth_ok {
            let locked = state.ingress.record_invalid_token(&client_ip, now);
            state.logs.warn(
                if locked { "api.brute_lock" } else { "api.auth_deny" },
                &[("ip", json!(client_ip)), ("path", json!(pathname))],
            );
            if is_pub {
                return stealth_404_response();
            }
            if locked {
                return json_simple(
                    StatusCode::TOO_MANY_REQUESTS,
                    &json!({ "error": "远程管理令牌错误尝试过于频繁，请稍后再试" }),
                );
            }
            let mut resp = json_simple(
                StatusCode::UNAUTHORIZED,
                &json!({ "error": "未授权：缺少或无效的远程管理令牌" }),
            );
            resp.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer realm=\"nexus-mcp\""),
            );
            return resp;
        }

        let Some(service_ctrl) = state.service_ctrl.get().and_then(Weak::upgrade) else {
            if is_pub {
                state.logs.warn("api.service_unavailable", &[("path", json!(pathname))]);
                return stealth_404_response();
            }
            return json_simple(
                StatusCode::SERVICE_UNAVAILABLE,
                &json!({ "error": "主控服务尚未就绪或正在关闭" }),
            );
        };

        let root_public_base = {
            let cfg_snap = state.config.read().await.clone();
            let (origin, _) =
                resolve_scoped_base_urls(&state, remote_addr, req.headers(), &cfg_snap).await;
            Some(origin)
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
            disable_node_dist: state.disable_node_dist,
            tenant_slug: state.tenant_slug.clone(),
            tenants: state.tenants.clone(),
            root_public_base,
        });
        if req.method() == Method::GET && pathname == "/api/dist/manifest" {
            let signed_ticket = if state.disable_node_dist {
                None
            } else {
                let secret = load_or_init_dist_secret(&state.shared_node_dist_dir);
                Some(sign_dist_ticket_bucketed(&secret, "*"))
            };
            let prefix = state.tenant_slug.as_deref().map(|slug| format!("/t/{slug}"));
            let lan_base = if state.tenant_slug.is_some() || !state.router.is_local_enabled() {
                None
            } else {
                crate::node_hub::detect_lan_ipv4_urls(panel_deps.service_ctrl.mcp_port()).into_iter().next()
            };
            let public_base = panel_deps.root_public_base.as_deref();
            let manifest = build_dist_manifest_json_with_urls(
                &state.shared_node_dist_dir,
                state.disable_node_dist,
                signed_ticket.as_deref(),
                prefix.as_deref(),
                None,
                None,
                lan_base.as_deref(),
                public_base,
            )
            .await;
            return json_simple(StatusCode::OK, &manifest);
        }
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
        let local_online = usize::from(state.router.is_local_enabled());
        return json_simple(
            StatusCode::OK,
            &json!({
                "ok": true,
                "version": id.version,
                "buildId": id.build_id,
                "startedAt": id.started_at,
                "pid": id.pid,
                "sessions": state.sessions.active_count(),
                "onlineNodes": local_online + state.node_hub.online_count(),
                "localExecutorDisabled": !state.router.is_local_enabled(),
                "nodeDistDisabled": state.disable_node_dist,
                "tenantSlug": state.tenant_slug,
            }),
        );
    }

    if let Some(icon_resp) = handle_cached_icon_request(&method, &headers, &pathname) {
        return icon_resp;
    }

    let (_, public_base_url) =
        resolve_scoped_base_urls(&state, remote_addr, &headers, &cfg_snapshot).await;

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
            if is_pub_req {
                state.logs.warn("oauth.body_too_large", &[("path", json!(pathname))]);
                return stealth_404_response();
            }
            return json_simple(
                StatusCode::PAYLOAD_TOO_LARGE,
                &json!({ "error": "invalid_request", "error_description": "请求体超过上限" }),
            );
        };
        let client_ip = state
            .ingress
            .extract_client_ip(Some(remote_addr), &headers)
            .unwrap_or_else(|| "unknown".to_string());
        let resp = state.oauth.handle_request(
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
        if is_pub_req && resp.status() == StatusCode::TOO_MANY_REQUESTS {
            state.logs.warn("oauth.rate_limited_stealth", &[("ip", json!(client_ip)), ("path", json!(pathname))]);
            return stealth_404_response();
        }
        return resp;
    }

    // ========================================================================
    // E. 阶段 ④：一次性媒体下载链接（/media/:token — 本机与远端零落盘流式代理）
    // ========================================================================
    if let Some(media_tok) = parse_media_token(&pathname) {
        if method != Method::GET {
            return stealth_404_response();
        }
        return serve_ephemeral_media(&state, media_tok, is_pub_req).await;
    }

    // ========================================================================
    // F. 阶段 ⑤–⑧：MCP Streamable HTTP 核心端点（/mcp）
    // ========================================================================
    if pathname == "/mcp" {
        let root_cfg_snap = match state.root_config {
            Some(ref rc) => Some(rc.read().await.clone()),
            None => None,
        };
        let root_tun_pub = match state.root_tunnels {
            Some(ref rt) => {
                let u = rt.active_public_url().await;
                (!u.trim().is_empty()).then_some(u)
            }
            None => None,
        };
        let mut configured_urls: Vec<Option<&str>> = if let Some(ref rc) = root_cfg_snap {
            // 租户空间仅继承根主控权威域名白名单，防止租户自配域名绕过 Host 校验
            vec![
                rc.public_url.as_deref(),
                rc.tunnel_url.as_deref(),
                rc.tailscale_url.as_deref(),
            ]
        } else {
            vec![
                cfg_snapshot.public_url.as_deref(),
                cfg_snapshot.tunnel_url.as_deref(),
                cfg_snapshot.tailscale_url.as_deref(),
            ]
        };
        if let Some(ref rtu) = root_tun_pub {
            configured_urls.push(Some(rtu.as_str()));
        }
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

        // DELETE /mcp 无凭据已知活跃 sid 快速通道（兼容云端连接器断开时不带 Authorization 头；被防爆破锁定 IP 落回标准鉴权）
        if method == Method::DELETE
            && !cfg_snapshot.token.trim().is_empty()
            && headers.get(header::AUTHORIZATION).is_none()
            && let Some(sid) = crate::mcp::extract_session_id(&headers)
        {
            let client_ip = state
                .ingress
                .extract_client_ip(Some(remote_addr), &headers)
                .unwrap_or_else(|| "unknown".to_string());
            if !state.ingress.is_ip_locked(&client_ip, now_ms())
                && state.sessions.close_active_session(&sid)
            {
                let secrets = crate::panel::collect_effective_secrets(&cfg_snapshot, &state.logs);
                state.tool_calls.abort_session(&sid, "会话已结束", &secrets);
                let short: String = sid.chars().take(8).collect();
                state.logs.debug(
                    "session.close_unauth_known_sid",
                    &[
                        ("sid", json!(short)),
                        ("active", json!(state.sessions.active_count())),
                    ],
                );
                let mut resp = Response::new(Body::empty());
                *resp.status_mut() = StatusCode::OK;
                resp.headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                return resp;
            }
        }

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

        let active_media_origin = {
            let base_media = match state.root_tunnels {
                Some(ref rt) => rt.active_media_url().await,
                None => state.tunnels.active_media_url().await,
            };
            match (base_media, state.tenant_slug.as_deref()) {
                (Some(orig), Some(slug)) => {
                    Some(format!("{}/t/{slug}", orig.trim_end_matches('/')))
                }
                (other, _) => other,
            }
        };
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

async fn serve_ephemeral_media(state: &MainHttpState, token: &str, is_pub: bool) -> Response {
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
                if !state.router.is_local_enabled() {
                    return stealth_404_response();
                }
                const MAX_LOCAL_MEDIA_BYTES: u64 = 40 * 1024 * 1024;
                let verify_res = tokio::task::spawn_blocking(move || {
                    nexus_executor::open_verified_file_for_stream(&root, &target_path, None, None)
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
                    .request_node_upload_stream(&node_id, root, target_path, Some(max_b), None)
                    .await
                else {
                    state.logs.warn(
                        "media.remote_stream_failed",
                        &[("nodeId", json!(node_id))],
                    );
                    if is_pub {
                        return stealth_404_response();
                    }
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
