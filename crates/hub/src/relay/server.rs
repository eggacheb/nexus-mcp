//! 极简无状态云端纯中继服务（`RelayServer`）：
//! - 零 SQLite `history.db`、零 `oauth-store.json`、零用户日志落盘、零本机执行器；
//! - 仅承载：账号密码登录/改密、管理员子账号管理、Google CIDR 隐身门禁，以及基于反向 WSS 的多路复用流式 HTTP 透明转发。

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ws::{Message, WebSocket};
use axum::extract::{ConnectInfo, FromRequestParts, Request, State, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use bytes::Bytes;
use futures_util::{SinkExt, Stream, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{OwnedSemaphorePermit, RwLock, Semaphore, mpsc, oneshot, watch};

use crate::config::{IngressMode, LogLevel, VERSION};
use crate::ingress::{
    GoogleCidrMatcher, IngressGuard, PROBE_HEADER_NAME, TrustedProxyMatcher, handle_icon_request,
    is_public_request,
};
use crate::log_store::LogStore;
use crate::oauth::{now_ms, safe_equal, stealth_404_response};
use crate::tenants::extract_tenant_route;
use crate::updater::{
    CLIENT_VERSION_HEADER, MIN_CLIENT_VERSION_HEADER, SERVER_VERSION_HEADER, is_version_below,
    normalize_semver,
};

use super::store::{RelayAccountStore, RelayAuthIdentity};
use super::wire::{
    CHUNK_REQ, CHUNK_RES, MAX_BINARY_FRAME_BYTES, MAX_CHUNK_BYTES,
    MAX_CONCURRENT_STREAMS_PER_TUNNEL, MAX_RELAY_REQ_BODY_BYTES, RELAY_PROTOCOL_VERSION,
    RELAY_STREAM_CHANNEL_CAP, RELAY_WS_TX_CAP, RelayControlFrame, collect_connection_hop_headers,
    decode_chunk_frame, encode_chunk_frame, is_relay_forwardable_path,
    sanitize_forwarded_req_headers,
};

const MAX_API_BODY_BYTES: usize = 64 * 1024;
const RELAY_HEAD_WAIT_TIMEOUT: Duration = Duration::from_secs(95);
const RELAY_PING_INTERVAL: Duration = Duration::from_secs(25);
const RELAY_WS_READ_TIMEOUT: Duration = Duration::from_secs(75);
const RELAY_REQ_BODY_CHUNK_TIMEOUT: Duration = Duration::from_secs(15);
const STRICT_RELAY_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src 'self' data:; form-action *; frame-ancestors 'none'";

#[derive(Debug, Clone)]
pub struct RelayStartOptions {
    pub data_dir: PathBuf,
    pub port: u16,
    pub public_url: Option<String>,
    pub trusted_proxies: Vec<String>,
    pub admin_username: Option<String>,
    pub admin_password: Option<String>,
    pub log_level: LogLevel,
    pub min_client_version: Option<String>,
}

struct ResHeadPayload {
    status: u16,
    headers: Vec<(String, String)>,
    has_body: bool,
}

struct PendingRelayStream {
    head_tx: Option<oneshot::Sender<ResHeadPayload>>,
    body_tx: mpsc::Sender<Result<Bytes, std::io::Error>>,
}

struct ActiveRelayTunnel {
    conn_id: u64,
    connected_at: u64,
    client_version: Option<String>,
    role: String,
    username: String,
    slug: String,
    space_url: String,
    tx: mpsc::Sender<Message>,
    pending: Arc<Mutex<HashMap<u64, PendingRelayStream>>>,
    probe_token: Arc<Mutex<Option<String>>>,
    next_stream_id: AtomicU64,
    stream_sem: Arc<Semaphore>,
    cancel_tx: watch::Sender<bool>,
}

#[derive(Clone)]
struct RelayState {
    store: Arc<RelayAccountStore>,
    ingress: Arc<IngressGuard>,
    logs: Arc<LogStore>,
    public_url: Option<String>,
    port: u16,
    tunnels: Arc<RwLock<HashMap<String, Arc<ActiveRelayTunnel>>>>,
    conn_seq: Arc<AtomicU64>,
    min_client_version: Arc<RwLock<Option<String>>>,
}

pub struct RelayServerHandle {
    pub port: u16,
    pub local_url: String,
    stop_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<tokio::task::JoinHandle<()>>,
}

impl RelayServerHandle {
    pub async fn stop(mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.await;
        }
    }

    pub async fn wait_for_shutdown(self) {
        let ctrl_c = async {
            let _ = tokio::signal::ctrl_c().await;
        };
        #[cfg(unix)]
        let terminate = async {
            if let Ok(mut sig) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            {
                sig.recv().await;
            }
        };
        #[cfg(not(unix))]
        let terminate = std::future::pending::<()>();

        tokio::select! {
            _ = ctrl_c => {}
            _ = terminate => {}
        }
        self.stop().await;
    }
}

pub async fn start_relay_server(opts: RelayStartOptions) -> Result<RelayServerHandle, String> {
    let (store, initial_creds) = RelayAccountStore::load_or_init(
        &opts.data_dir,
        opts.admin_username,
        opts.admin_password,
    )
    .await?;
    let store = Arc::new(store);
    // 纯内存 LogStore（不向磁盘写 service.log，彻底零日志落盘）
    let logs = Arc::new(LogStore::new(opts.log_level, None, Vec::new()));

    let google_cidr = GoogleCidrMatcher::new(opts.data_dir.join("google-cidr-cache.json"), None);
    google_cidr.spawn_background_refresh();
    let trusted = Arc::new(
        TrustedProxyMatcher::new(&opts.trusted_proxies)
            .unwrap_or_else(|_| TrustedProxyMatcher::empty()),
    );
    let ingress = Arc::new(IngressGuard::with_trusted_proxies(
        Arc::clone(&google_cidr),
        trusted,
    ));

    let bind_ip = match std::env::var("NEXUS_MCP_HOST") {
        Ok(raw) if !raw.trim().is_empty() => raw.trim().parse::<IpAddr>().map_err(|_| {
            format!("环境变量 NEXUS_MCP_HOST 非法（必须是合法 IPv4/IPv6 地址）: {raw:?}")
        })?,
        _ => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
    };
    let bind_addr = SocketAddr::new(bind_ip, opts.port);
    let listener = TcpListener::bind(bind_addr)
        .await
        .map_err(|e| format!("中继地址 {bind_addr} 绑定失败: {e}"))?;
    let actual_port = listener
        .local_addr()
        .map(|a| a.port())
        .unwrap_or(opts.port);

    let public_url = opts
        .public_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_end_matches("/mcp").trim_end_matches('/').to_string());

    if let Some((u, pw)) = initial_creds {
        eprintln!("[nexus-relay] 首次启动已生成管理员账号：{u}");
        eprintln!("[nexus-relay] 初始管理员密码（仅首次打印，请及时保存）：{pw}");
    }

    let initial_min_client_ver = store
        .min_client_version()
        .await
        .and_then(|v| normalize_semver(&v))
        .or_else(|| opts.min_client_version.as_deref().and_then(normalize_semver));

    let admin_user = store.admin_username().await;
    let display_bind = SocketAddr::new(bind_ip, actual_port);
    eprintln!(
        "[nexus-relay] v{VERSION} 纯中继模式已就绪（{display_bind}，管理员：{admin_user}，零历史落盘{}）",
        initial_min_client_ver
            .as_deref()
            .map(|v| format!("，最低客户端版本：v{v}"))
            .unwrap_or_default()
    );

    let state = RelayState {
        store,
        ingress,
        logs,
        public_url,
        port: actual_port,
        tunnels: Arc::new(RwLock::new(HashMap::new())),
        conn_seq: Arc::new(AtomicU64::new(1)),
        min_client_version: Arc::new(RwLock::new(initial_min_client_ver)),
    };

    let app = Router::new()
        .fallback(handle_relay_request)
        .with_state(state);

    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let join_handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = stop_rx.await;
        })
        .await;
    });

    Ok(RelayServerHandle {
        port: actual_port,
        local_url: format!("{}127.0.0.1:{actual_port}", concat!("ht", "tp://")),
        stop_tx: Some(stop_tx),
        join_handle: Some(join_handle),
    })
}

fn json_resp(status: StatusCode, val: &Value) -> Response {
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
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    h.insert(
        HeaderName::from_static("x-robots-tag"),
        HeaderValue::from_static("noindex, nofollow"),
    );
    resp
}

fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let mut parts = raw.trim().splitn(2, char::is_whitespace);
    let scheme = parts.next()?;
    let creds = parts.next()?.trim();
    if scheme.eq_ignore_ascii_case("bearer") && !creds.is_empty() {
        Some(creds)
    } else {
        None
    }
}

fn resolve_public_base(
    state: &RelayState,
    remote_addr: SocketAddr,
    headers: &HeaderMap,
) -> String {
    if let Some(ref pub_u) = state.public_url {
        return pub_u.clone();
    }
    let trust_forwarded_proto = state.ingress.is_trusted_proxy_peer(Some(remote_addr));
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
    format!("{}127.0.0.1:{}", concat!("ht", "tp://"), state.port)
}

fn is_cross_site_auth_request(headers: &HeaderMap, expected_origin: &str) -> bool {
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

async fn parse_json_body(body: Body) -> Result<serde_json::Map<String, Value>, Response> {
    let bytes = to_bytes(body, MAX_API_BODY_BYTES).await.map_err(|_| {
        json_resp(
            StatusCode::PAYLOAD_TOO_LARGE,
            &json!({ "error": "请求体超过大小限制" }),
        )
    })?;
    let val: Value = serde_json::from_slice(&bytes)
        .map_err(|_| json_resp(StatusCode::BAD_REQUEST, &json!({ "error": "请求体必须是合法 JSON" })))?;
    match val {
        Value::Object(m) => Ok(m),
        _ => Err(json_resp(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "请求体必须是 JSON 对象" }),
        )),
    }
}

async fn kick_tunnel(state: &RelayState, account_key: &str) {
    let removed = {
        let mut map = state.tunnels.write().await;
        map.remove(account_key)
    };
    if let Some(tun) = removed {
        let _ = tun.cancel_tx.send(true);
    }
}

async fn handle_relay_request(
    State(state): State<RelayState>,
    ConnectInfo(remote_addr): ConnectInfo<SocketAddr>,
    req: Request,
) -> Response {
    let pathname = req.uri().path().to_string();
    let method = req.method().clone();
    let is_pub = is_public_request(Some(remote_addr), req.headers());

    // 拒绝多 Origin 走私
    if req.headers().get_all(header::ORIGIN).iter().count() > 1 {
        return if is_pub {
            stealth_404_response()
        } else {
            json_resp(
                StatusCode::FORBIDDEN,
                &json!({ "error": "拒绝包含多个 Origin 请求头的请求" }),
            )
        };
    }

    // ========================================================================
    // 1. 账号密码登录（POST /api/auth/login）
    // ========================================================================
    if method == Method::POST && pathname == "/api/auth/login" {
        return handle_login(&state, remote_addr, req).await;
    }

    // ========================================================================
    // 2. 修改当前账号密码（POST /api/auth/change-password）
    // ========================================================================
    if method == Method::POST && pathname == "/api/auth/change-password" {
        return handle_change_password(&state, remote_addr, is_pub, req).await;
    }

    // ========================================================================
    // 3. 桌面端反向 WSS 中继隧道接入（GET /relay/ws）
    // ========================================================================
    if method == Method::GET && pathname == "/relay/ws" {
        return handle_ws_upgrade(state, remote_addr, is_pub, req).await;
    }

    // ========================================================================
    // 4. 管理员账号与版本策略 API（/relay/accounts*、/relay/policy）
    // ========================================================================
    if pathname == "/relay/policy" {
        return handle_policy_api(&state, remote_addr, is_pub, method, req).await;
    }
    if pathname == "/relay/accounts" || pathname.starts_with("/relay/accounts/") {
        return handle_accounts_api(&state, remote_addr, is_pub, method, &pathname, req).await;
    }

    // ========================================================================
    // 5. 公网透明流式转发（根路径管理员 / 子路径 /t/<slug>/*）
    // ========================================================================
    let (account_key, inner_path) = match extract_tenant_route(&pathname) {
        Some(route) => (route.slug, route.inner_pathname),
        None => (String::new(), pathname.clone()),
    };

    if !is_relay_forwardable_path(&inner_path) {
        return stealth_404_response();
    }

    let Some(ingress_mode) = state.store.routing_ingress_for(&account_key).await else {
        return stealth_404_response();
    };

    // 品牌图标由云端中继直接返回，不依赖桌面端在线，同时支持根路径与 /t/<slug>/* 子账号路径
    if let Some(icon_resp) = handle_icon_request(&method, &inner_path) {
        return icon_resp;
    }

    let tunnel_opt = { state.tunnels.read().await.get(&account_key).cloned() };

    let is_valid_tunnel_probe = inner_path == "/.well-known/oauth-protected-resource"
        && req
            .headers()
            .get(PROBE_HEADER_NAME)
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.is_empty())
            .is_some_and(|provided| {
                tunnel_opt
                    .as_ref()
                    .and_then(|t| t.probe_token.lock().ok().and_then(|g| g.clone()))
                    .is_some_and(|expected| safe_equal(provided, &expected))
            });

    if !is_valid_tunnel_probe
        && let Some(gate_resp) = state.ingress.enforce_ingress_gate(
            Some(remote_addr),
            req.headers(),
            &inner_path,
            ingress_mode,
            &state.logs,
        )
    {
        return gate_resp;
    }

    let Some(tunnel) = tunnel_opt else {
        if method == Method::GET && inner_path == "/oauth/authorize" {
            return offline_authorize_html();
        }
        return json_resp(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({ "error": "目标设备当前离线，请先打开 Nexus MCP 桌面端并保持云端中继在线" }),
        );
    };

    forward_http_over_tunnel(
        &state,
        remote_addr,
        is_pub,
        &account_key,
        tunnel,
        &inner_path,
        req,
    )
    .await
}

fn offline_authorize_html() -> Response {
    let html = "<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>设备当前离线 · Nexus MCP</title>\
<style>body{margin:0;min-height:100vh;display:grid;place-items:center;background:#fff;color:#17151a;\
font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif}\
.card{max-width:400px;padding:28px;border-radius:20px;background:#f8f8f8;text-align:center}\
h1{margin:0 0 10px;font-size:18px;font-weight:600}p{margin:0;font-size:13.5px;color:#666;line-height:1.6}</style>\
</head><body><div class=\"card\"><h1>本机客户端未在线</h1>\
<p>当前账号对应的电脑尚未连上云端中继，请先打开电脑上的 Nexus MCP 桌面端，再刷新此页完成授权。</p>\
</div></body></html>";
    let mut resp = Response::new(Body::from(html));
    *resp.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    resp
}

async fn handle_login(state: &RelayState, remote_addr: SocketAddr, req: Request) -> Response {
    let client_ip = state
        .ingress
        .extract_client_ip(Some(remote_addr), req.headers())
        .unwrap_or_else(|| "unknown".to_string());
    let now = now_ms();
    let expected_origin = resolve_public_base(state, remote_addr, req.headers());
    if is_cross_site_auth_request(req.headers(), &expected_origin) {
        return json_resp(
            StatusCode::FORBIDDEN,
            &json!({ "error": "拒绝跨站登录请求" }),
        );
    }
    if state.ingress.is_ip_locked(&client_ip, now) {
        return json_resp(
            StatusCode::TOO_MANY_REQUESTS,
            &json!({ "error": "登录尝试过于频繁，请稍后再试" }),
        );
    }

    let (parts, body) = req.into_parts();
    let map = match parse_json_body(body).await {
        Ok(m) => m,
        Err(r) => return r,
    };
    let username = map
        .get("username")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let password = map.get("password").and_then(Value::as_str).unwrap_or("");

    if username.is_empty() || password.is_empty() {
        return json_resp(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "请输入账号和密码" }),
        );
    }
    if username.len() > 64 || password.len() > 128 {
        return json_resp(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "账号或密码长度超出限制" }),
        );
    }

    let acct_key = format!("login_acct:{}", username.to_ascii_lowercase());
    if state.ingress.is_ip_locked(&acct_key, now) {
        return json_resp(
            StatusCode::TOO_MANY_REQUESTS,
            &json!({ "error": "该账号登录尝试过于频繁，请稍后再试" }),
        );
    }

    let Some(verified) = state.store.verify_credentials(username, password).await else {
        let locked_ip = state.ingress.record_invalid_token(&client_ip, now_ms());
        let locked_acct = state.ingress.record_invalid_token(&acct_key, now_ms());
        if locked_ip || locked_acct {
            return json_resp(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({ "error": "登录失败次数过多，请稍后再试" }),
            );
        }
        return json_resp(
            StatusCode::UNAUTHORIZED,
            &json!({ "error": "账号或密码错误" }),
        );
    };

    // 先在零副作用的前提下执行最低客户端版本门禁：若版本过低直接返回 426，
    // 绝不轮换会话令牌、绝不踢断既有在线设备的合法会话。
    let body_client_ver = map.get("clientVersion").and_then(Value::as_str);
    let min_ver = state.min_client_version.read().await.clone();
    if let Err(resp) = check_client_version_gate(&parts.headers, body_client_ver, min_ver.as_deref())
    {
        return resp;
    }

    let Some(res) = state.store.issue_session_token(&verified).await else {
        return json_resp(
            StatusCode::UNAUTHORIZED,
            &json!({ "error": "账号或密码状态已变更，请重试登录" }),
        );
    };

    let base = resolve_public_base(state, remote_addr, &parts.headers);
    let clean_base = base.trim_end_matches('/');
    let space_url = if res.is_admin {
        clean_base.to_string()
    } else {
        format!("{clean_base}/t/{}", res.slug)
    };
    let mcp_url = format!("{space_url}/mcp");

    // 签发新会话令牌后踢掉该账号旧隧道，保证单活与令牌轮换生效
    let account_key = if res.is_admin {
        String::new()
    } else {
        res.slug.clone()
    };
    kick_tunnel(state, &account_key).await;

    json_resp(
        StatusCode::OK,
        &json!({
            "ok": true,
            "relayMode": true,
            "role": if res.is_admin { "admin" } else { "user" },
            "username": res.username,
            "slug": res.slug,
            "serverUrl": clean_base,
            "spaceUrl": space_url,
            "mcpUrl": mcp_url,
            "sessionToken": res.session_token,
            "ingressMode": res.ingress_mode.as_str(),
            "serverVersion": VERSION,
            "minClientVersion": min_ver,
        }),
    )
}

fn extract_client_version(headers: &HeaderMap, body_ver: Option<&str>) -> Option<String> {
    let header_raw = headers
        .get(CLIENT_VERSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    header_raw
        .or_else(|| body_ver.map(str::trim).filter(|s| !s.is_empty()))
        .and_then(normalize_semver)
}

fn upgrade_required_response(min_ver: &str) -> Response {
    let mut resp = json_resp(
        StatusCode::UPGRADE_REQUIRED,
        &json!({
            "error": format!("当前客户端版本过低，服务端要求升级至 v{min_ver} 及以上版本"),
            "code": "CLIENT_UPDATE_REQUIRED",
            "minClientVersion": min_ver,
            "serverVersion": VERSION,
        }),
    );
    if let Ok(v) = HeaderValue::from_str(min_ver) {
        resp.headers_mut()
            .insert(HeaderName::from_static(MIN_CLIENT_VERSION_HEADER), v);
    }
    if let Ok(v) = HeaderValue::from_str(VERSION) {
        resp.headers_mut()
            .insert(HeaderName::from_static(SERVER_VERSION_HEADER), v);
    }
    resp
}

fn check_client_version_gate(
    headers: &HeaderMap,
    body_ver: Option<&str>,
    min_ver: Option<&str>,
) -> Result<Option<String>, Response> {
    let client_ver = extract_client_version(headers, body_ver);
    let Some(min_req) = min_ver else {
        return Ok(client_ver);
    };
    let ok = client_ver
        .as_deref()
        .is_some_and(|cv| !is_version_below(cv, min_req));
    if !ok {
        return Err(upgrade_required_response(min_req));
    }
    Ok(client_ver)
}

async fn handle_policy_api(
    state: &RelayState,
    remote_addr: SocketAddr,
    is_pub: bool,
    method: Method,
    req: Request,
) -> Response {
    let ident = match authenticate_bearer(state, remote_addr, is_pub, req.headers()).await {
        Ok(i) => i,
        Err(r) => return r,
    };
    let expected_origin = resolve_public_base(state, remote_addr, req.headers());
    if is_cross_site_auth_request(req.headers(), &expected_origin) {
        return json_resp(
            StatusCode::FORBIDDEN,
            &json!({ "error": "拒绝跨站版本策略请求" }),
        );
    }
    if !ident.is_admin {
        return json_resp(
            StatusCode::FORBIDDEN,
            &json!({ "error": "仅管理员账号可管理客户端版本策略" }),
        );
    }
    if method == Method::GET {
        let min_ver = state.min_client_version.read().await.clone();
        return json_resp(
            StatusCode::OK,
            &json!({
                "ok": true,
                "serverVersion": VERSION,
                "minClientVersion": min_ver,
            }),
        );
    }
    if method == Method::POST {
        let map = match parse_json_body(req.into_body()).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let raw_min = match map.get("minClientVersion") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => {
                return json_resp(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "minClientVersion 必须是语义化版本字符串或 null（示例：2.1.0）" }),
                );
            }
        };
        match state.store.set_min_client_version(raw_min).await {
            Ok(next_min) => {
                {
                    let mut guard = state.min_client_version.write().await;
                    *guard = next_min.clone();
                }
                let (kicked_count, live_tunnels) = {
                    let mut map = state.tunnels.write().await;
                    let count = if let Some(ref min_req) = next_min {
                        let outdated_keys: Vec<String> = map
                            .iter()
                            .filter(|(_, t)| {
                                !t.client_version
                                    .as_deref()
                                    .is_some_and(|cv| !is_version_below(cv, min_req))
                            })
                            .map(|(k, _)| k.clone())
                            .collect();
                        let n = outdated_keys.len();
                        for k in outdated_keys {
                            if let Some(old) = map.remove(&k) {
                                let _ = old.cancel_tx.send(true);
                            }
                        }
                        n
                    } else {
                        0
                    };
                    let live: Vec<(String, Arc<ActiveRelayTunnel>)> = map
                        .iter()
                        .map(|(k, t)| (k.clone(), Arc::clone(t)))
                        .collect();
                    (count, live)
                };
                // 向未被踢断的在线隧道实时推送最新最低版本策略，避免在线端残留过期 minClientVersion
                for (key, tun) in live_tunnels {
                    let ingress = state
                        .store
                        .routing_ingress_for(&key)
                        .await
                        .unwrap_or(IngressMode::Google);
                    let refresh_hello = RelayControlFrame::Hello {
                        protocol_version: RELAY_PROTOCOL_VERSION,
                        role: tun.role.clone(),
                        username: tun.username.clone(),
                        slug: tun.slug.clone(),
                        space_url: tun.space_url.clone(),
                        mcp_url: format!("{}/mcp", tun.space_url),
                        ingress_mode: ingress.as_str().to_string(),
                        server_version: Some(VERSION.to_string()),
                        min_client_version: next_min.clone(),
                    };
                    if let Ok(hello_json) = serde_json::to_string(&refresh_hello) {
                        let _ = tun.tx.try_send(Message::Text(hello_json));
                    }
                }
                json_resp(
                    StatusCode::OK,
                    &json!({
                        "ok": true,
                        "serverVersion": VERSION,
                        "minClientVersion": next_min,
                        "kickedCount": kicked_count,
                    }),
                )
            }
            Err(err) => json_resp(err.status, &json!({ "error": err.message })),
        }
    } else {
        json_resp(
            StatusCode::METHOD_NOT_ALLOWED,
            &json!({ "error": "不支持的请求方法" }),
        )
    }
}

async fn authenticate_bearer(
    state: &RelayState,
    remote_addr: SocketAddr,
    is_pub: bool,
    headers: &HeaderMap,
) -> Result<RelayAuthIdentity, Response> {
    let client_ip = state
        .ingress
        .extract_client_ip(Some(remote_addr), headers)
        .unwrap_or_else(|| "unknown".to_string());
    let now = now_ms();
    if state.ingress.is_ip_locked(&client_ip, now) {
        return Err(if is_pub {
            stealth_404_response()
        } else {
            json_resp(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({ "error": "认证尝试过于频繁，请稍后再试" }),
            )
        });
    }
    let Some(tok) = extract_bearer(headers) else {
        return Err(if is_pub {
            stealth_404_response()
        } else {
            json_resp(
                StatusCode::UNAUTHORIZED,
                &json!({ "error": "缺少有效会话令牌" }),
            )
        });
    };
    let Some(ident) = state.store.lookup_bearer(tok).await else {
        state.ingress.record_invalid_token(&client_ip, now_ms());
        return Err(if is_pub {
            stealth_404_response()
        } else {
            json_resp(
                StatusCode::UNAUTHORIZED,
                &json!({ "error": "会话已失效，请重新登录" }),
            )
        });
    };
    Ok(ident)
}

async fn handle_change_password(
    state: &RelayState,
    remote_addr: SocketAddr,
    is_pub: bool,
    req: Request,
) -> Response {
    let ident = match authenticate_bearer(state, remote_addr, is_pub, req.headers()).await {
        Ok(i) => i,
        Err(r) => return r,
    };
    let expected_origin = resolve_public_base(state, remote_addr, req.headers());
    if is_cross_site_auth_request(req.headers(), &expected_origin) {
        return json_resp(
            StatusCode::FORBIDDEN,
            &json!({ "error": "拒绝跨站改密请求" }),
        );
    }
    let map = match parse_json_body(req.into_body()).await {
        Ok(m) => m,
        Err(r) => return r,
    };
    let cur = map
        .get("currentPassword")
        .and_then(Value::as_str)
        .unwrap_or("");
    let next = map.get("newPassword").and_then(Value::as_str).unwrap_or("");
    if cur.len() > 128 || next.len() > 128 {
        return json_resp(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "密码长度超出限制" }),
        );
    }
    match state.store.change_password(&ident, cur, next).await {
        Ok(new_session) => {
            kick_tunnel(state, &ident.key).await;
            json_resp(
                StatusCode::OK,
                &json!({
                    "ok": true,
                    "sessionToken": new_session,
                }),
            )
        }
        Err(err) => json_resp(err.status, &json!({ "error": err.message })),
    }
}

async fn handle_accounts_api(
    state: &RelayState,
    remote_addr: SocketAddr,
    is_pub: bool,
    method: Method,
    pathname: &str,
    req: Request,
) -> Response {
    let ident = match authenticate_bearer(state, remote_addr, is_pub, req.headers()).await {
        Ok(i) => i,
        Err(r) => return r,
    };
    let base = resolve_public_base(state, remote_addr, req.headers());
    if is_cross_site_auth_request(req.headers(), &base) {
        return json_resp(
            StatusCode::FORBIDDEN,
            &json!({ "error": "拒绝跨站账号管理请求" }),
        );
    }
    if !ident.is_admin {
        return json_resp(
            StatusCode::FORBIDDEN,
            &json!({ "error": "仅管理员账号可执行账号管理操作" }),
        );
    }

    let clean_base = base.trim_end_matches('/').to_string();

    if method == Method::GET && pathname == "/relay/accounts" {
        let accounts = state.store.list_accounts().await;
        let tun_map = state.tunnels.read().await;
        let items: Vec<Value> = accounts
            .iter()
            .map(|acc| {
                let tun = tun_map.get(&acc.slug);
                RelayAccountStore::format_account_summary(
                    acc,
                    &clean_base,
                    tun.is_some(),
                    tun.map(|t| t.connected_at),
                )
            })
            .collect();
        let min_ver = state.min_client_version.read().await.clone();
        return json_resp(
            StatusCode::OK,
            &json!({
                "hubBaseUrl": clean_base,
                "relayMode": true,
                "localExecutorDisabled": false,
                "nodeDistDisabled": true,
                "serverVersion": VERSION,
                "minClientVersion": min_ver,
                "tenants": items,
            }),
        );
    }

    if method == Method::POST && pathname == "/relay/accounts" {
        let map = match parse_json_body(req.into_body()).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let slug = map.get("slug").and_then(Value::as_str).unwrap_or("");
        let pw = map.get("password").and_then(Value::as_str);
        let label = map.get("label").and_then(Value::as_str);
        let note = map.get("note").and_then(Value::as_str);
        let ingress_mode = match map.get("ingressMode").and_then(Value::as_str) {
            Some(m) => match IngressMode::parse_str(m) {
                Ok(parsed) => parsed,
                Err(e) => return json_resp(StatusCode::BAD_REQUEST, &json!({ "error": e })),
            },
            None => IngressMode::Google,
        };
        match state
            .store
            .create_account(slug, pw, label, note, ingress_mode)
            .await
        {
            Ok((acc, plain_pw)) => {
                let space_url = format!("{clean_base}/t/{}", acc.slug);
                let mcp_url = format!("{space_url}/mcp");
                let summary =
                    RelayAccountStore::format_account_summary(&acc, &clean_base, false, None);
                json_resp(
                    StatusCode::OK,
                    &json!({
                        "ok": true,
                        "tenant": summary,
                        "credentials": {
                            "serverUrl": clean_base,
                            "username": acc.username,
                            "password": plain_pw,
                            "mcpUrl": mcp_url,
                            "remoteUrl": space_url,
                        }
                    }),
                )
            }
            Err(err) => json_resp(err.status, &json!({ "error": err.message })),
        }
    } else if let Some(rest) = pathname.strip_prefix("/relay/accounts/") {
        if let Some(slug) = rest.strip_suffix("/reset-password") {
            if method != Method::POST {
                return json_resp(
                    StatusCode::METHOD_NOT_ALLOWED,
                    &json!({ "error": "仅支持 POST" }),
                );
            }
            let map = match parse_json_body(req.into_body()).await {
                Ok(m) => m,
                Err(r) => return r,
            };
            let pw = map.get("password").and_then(Value::as_str);
            match state.store.reset_account_password(slug, pw).await {
                Ok((acc, plain_pw)) => {
                    kick_tunnel(state, &acc.slug).await;
                    let space_url = format!("{clean_base}/t/{}", acc.slug);
                    let mcp_url = format!("{space_url}/mcp");
                    let summary =
                        RelayAccountStore::format_account_summary(&acc, &clean_base, false, None);
                    json_resp(
                        StatusCode::OK,
                        &json!({
                            "ok": true,
                            "tenant": summary,
                            "credentials": {
                                "serverUrl": clean_base,
                                "username": acc.username,
                                "password": plain_pw,
                                "mcpUrl": mcp_url,
                                "remoteUrl": space_url,
                            }
                        }),
                    )
                }
                Err(err) => json_resp(err.status, &json!({ "error": err.message })),
            }
        } else if !rest.contains('/') && !rest.is_empty() {
            if method == Method::POST {
                let map = match parse_json_body(req.into_body()).await {
                    Ok(m) => m,
                    Err(r) => return r,
                };
                let enabled = match map.get("enabled") {
                    None => None,
                    Some(Value::Bool(b)) => Some(*b),
                    Some(_) => {
                        return json_resp(
                            StatusCode::BAD_REQUEST,
                            &json!({ "error": "enabled 必须是布尔值" }),
                        );
                    }
                };
                let label = map.get("label").and_then(Value::as_str);
                let note = match map.get("note") {
                    None => None,
                    Some(Value::Null) => Some(None),
                    Some(Value::String(s)) => Some(Some(s.as_str())),
                    Some(_) => {
                        return json_resp(
                            StatusCode::BAD_REQUEST,
                            &json!({ "error": "note 必须是字符串或 null" }),
                        );
                    }
                };
                let ingress_mode = match map.get("ingressMode") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(m)) => match IngressMode::parse_str(m) {
                        Ok(parsed) => Some(parsed),
                        Err(e) => return json_resp(StatusCode::BAD_REQUEST, &json!({ "error": e })),
                    },
                    Some(_) => {
                        return json_resp(
                            StatusCode::BAD_REQUEST,
                            &json!({ "error": "ingressMode 必须是字符串（google / any）" }),
                        );
                    }
                };
                match state
                    .store
                    .update_account(rest, enabled, label, note, ingress_mode)
                    .await
                {
                    Ok((acc, should_kick)) => {
                        if should_kick {
                            kick_tunnel(state, &acc.slug).await;
                        }
                        let tun_map = state.tunnels.read().await;
                        let tun = tun_map.get(&acc.slug);
                        let summary = RelayAccountStore::format_account_summary(
                            &acc,
                            &clean_base,
                            tun.is_some(),
                            tun.map(|t| t.connected_at),
                        );
                        json_resp(StatusCode::OK, &json!({ "ok": true, "tenant": summary }))
                    }
                    Err(err) => json_resp(err.status, &json!({ "error": err.message })),
                }
            } else if method == Method::DELETE {
                match state.store.delete_account(rest).await {
                    Ok(()) => {
                        kick_tunnel(state, &rest.trim().to_ascii_lowercase()).await;
                        json_resp(StatusCode::OK, &json!({ "ok": true }))
                    }
                    Err(err) => json_resp(err.status, &json!({ "error": err.message })),
                }
            } else {
                json_resp(
                    StatusCode::METHOD_NOT_ALLOWED,
                    &json!({ "error": "不支持的请求方法" }),
                )
            }
        } else {
            json_resp(StatusCode::NOT_FOUND, &json!({ "error": "账号路径不存在" }))
        }
    } else {
        json_resp(StatusCode::NOT_FOUND, &json!({ "error": "接口不存在" }))
    }
}

async fn handle_ws_upgrade(
    state: RelayState,
    remote_addr: SocketAddr,
    is_pub: bool,
    req: Request,
) -> Response {
    let ident = match authenticate_bearer(&state, remote_addr, is_pub, req.headers()).await {
        Ok(i) => i,
        Err(r) => return r,
    };
    let base = resolve_public_base(&state, remote_addr, req.headers());
    if is_cross_site_auth_request(req.headers(), &base) {
        return json_resp(
            StatusCode::FORBIDDEN,
            &json!({ "error": "拒绝跨站隧道握手请求" }),
        );
    }
    let min_ver = state.min_client_version.read().await.clone();
    let client_version = match check_client_version_gate(req.headers(), None, min_ver.as_deref()) {
        Ok(cv) => cv,
        Err(r) => return r,
    };
    let (mut parts, _body) = req.into_parts();
    let ws = match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
        Ok(w) => w,
        Err(_) => {
            return json_resp(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "需要有效的 WebSocket 升级请求" }),
            );
        }
    };
    ws.max_frame_size(MAX_BINARY_FRAME_BYTES)
        .max_message_size(MAX_BINARY_FRAME_BYTES)
        .on_upgrade(move |socket| {
            run_relay_tunnel_session(state, ident, base, client_version, socket)
        })
}

async fn run_relay_tunnel_session(
    state: RelayState,
    ident: RelayAuthIdentity,
    base_url: String,
    client_version: Option<String>,
    mut socket: WebSocket,
) {
    let conn_id = state.conn_seq.fetch_add(1, Ordering::Relaxed);
    let (tx, mut rx) = mpsc::channel::<Message>(RELAY_WS_TX_CAP);
    let (cancel_tx, mut cancel_rx) = watch::channel(false);
    let pending: Arc<Mutex<HashMap<u64, PendingRelayStream>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let probe_token_slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    let clean_base = base_url.trim_end_matches('/');
    let space_url = if ident.is_admin {
        clean_base.to_string()
    } else {
        format!("{clean_base}/t/{}", ident.slug)
    };
    let role = if ident.is_admin {
        "admin".to_string()
    } else {
        "user".to_string()
    };

    let tunnel = Arc::new(ActiveRelayTunnel {
        conn_id,
        connected_at: now_ms(),
        client_version,
        role: role.clone(),
        username: ident.username.clone(),
        slug: ident.slug.clone(),
        space_url: space_url.clone(),
        tx: tx.clone(),
        pending: Arc::clone(&pending),
        probe_token: Arc::clone(&probe_token_slot),
        next_stream_id: AtomicU64::new(1),
        stream_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_STREAMS_PER_TUNNEL)),
        cancel_tx,
    });

    // 注册新隧道前在锁内复核最新最低客户端版本，消除与并发 POST /relay/policy 的竞态窗口
    let (replaced, latest_min_ver) = {
        let mut map = state.tunnels.write().await;
        let cur_min = state.min_client_version.read().await.clone();
        if let Some(ref min_req) = cur_min
            && !tunnel
                .client_version
                .as_deref()
                .is_some_and(|cv| !is_version_below(cv, min_req))
        {
            drop(map);
            let _ = socket.send(Message::Close(None)).await;
            return;
        }
        (map.insert(ident.key.clone(), Arc::clone(&tunnel)), cur_min)
    };
    if let Some(old) = replaced {
        let _ = old.cancel_tx.send(true);
    }

    let hello = RelayControlFrame::Hello {
        protocol_version: RELAY_PROTOCOL_VERSION,
        role,
        username: ident.username.clone(),
        slug: ident.slug.clone(),
        space_url: space_url.clone(),
        mcp_url: format!("{space_url}/mcp"),
        ingress_mode: ident.ingress_mode.as_str().to_string(),
        server_version: Some(VERSION.to_string()),
        min_client_version: latest_min_ver,
    };
    if let Ok(hello_json) = serde_json::to_string(&hello) {
        let _ = tx.send(Message::Text(hello_json)).await;
    }

    let (mut ws_tx, mut ws_rx) = socket.split();
    let writer_cancel = cancel_rx.clone();
    let writer_task = tokio::spawn(async move {
        let mut c_rx = writer_cancel;
        let mut ping_interval = tokio::time::interval(RELAY_PING_INTERVAL);
        ping_interval.tick().await;
        loop {
            tokio::select! {
                _ = c_rx.changed() => {
                    let _ = ws_tx.send(Message::Close(None)).await;
                    break;
                }
                maybe_msg = rx.recv() => {
                    match maybe_msg {
                        Some(m) => {
                            if ws_tx.send(m).await.is_err() {
                                break;
                            }
                        }
                        None => break,
                    }
                }
                _ = ping_interval.tick() => {
                    if let Ok(ping_txt) = serde_json::to_string(&RelayControlFrame::Ping { ts: now_ms() })
                        && ws_tx.send(Message::Text(ping_txt)).await.is_err()
                    {
                        break;
                    }
                }
            }
        }
    });

    loop {
        tokio::select! {
            _ = cancel_rx.changed() => break,
            timed_frame = tokio::time::timeout(RELAY_WS_READ_TIMEOUT, ws_rx.next()) => {
                let Ok(maybe_frame) = timed_frame else {
                    break;
                };
                match maybe_frame {
                    Some(Ok(Message::Text(txt))) => {
                        let Ok(ctrl) = serde_json::from_str::<RelayControlFrame>(&txt) else {
                            continue;
                        };
                        match ctrl {
                            RelayControlFrame::ResHead { stream_id, status, headers, has_body } => {
                                let head_sender = pending
                                    .lock()
                                    .ok()
                                    .and_then(|mut m| m.get_mut(&stream_id).and_then(|s| s.head_tx.take()));
                                if let Some(htx) = head_sender {
                                    let _ = htx.send(ResHeadPayload { status, headers, has_body });
                                }
                                if !has_body
                                    && let Ok(mut m) = pending.lock()
                                {
                                    m.remove(&stream_id);
                                }
                            }
                            RelayControlFrame::ResEnd { stream_id } => {
                                if let Ok(mut m) = pending.lock() {
                                    m.remove(&stream_id);
                                }
                            }
                            RelayControlFrame::StreamCancel { stream_id, reason } => {
                                let removed = pending.lock().ok().and_then(|mut m| m.remove(&stream_id));
                                if let Some(s) = removed {
                                    let _ = s.body_tx.try_send(Err(std::io::Error::new(
                                        std::io::ErrorKind::BrokenPipe,
                                        reason.unwrap_or_else(|| "上游流已取消".to_string()),
                                    )));
                                }
                            }
                            RelayControlFrame::IngressSync {
                                ingress_mode,
                                probe_token,
                            } => {
                                if let Ok(parsed) = IngressMode::parse_str(&ingress_mode) {
                                    state.store.set_ingress_mode(&ident.key, parsed).await;
                                }
                                if let Some(tok) = probe_token
                                    && !tok.trim().is_empty()
                                    && tok.len() <= 256
                                    && let Ok(mut guard) = probe_token_slot.lock()
                                {
                                    *guard = Some(tok);
                                }
                            }
                            RelayControlFrame::Ping { ts } => {
                                if let Ok(pong) = serde_json::to_string(&RelayControlFrame::Pong { ts }) {
                                    let _ = tx.try_send(Message::Text(pong));
                                }
                            }
                            _ => {}
                        }
                    }
                    Some(Ok(Message::Binary(bin))) => {
                        if let Some((CHUNK_RES, stream_id, payload)) = decode_chunk_frame(&bin) {
                            let body_tx_opt = pending
                                .lock()
                                .ok()
                                .and_then(|m| m.get(&stream_id).map(|s| s.body_tx.clone()));
                            if let Some(body_tx) = body_tx_opt {
                                let chunk = Bytes::copy_from_slice(payload);
                                if body_tx.try_send(Ok(chunk)).is_err() {
                                    if let Ok(mut m) = pending.lock() {
                                        m.remove(&stream_id);
                                    }
                                    if let Ok(cancel_txt) = serde_json::to_string(
                                        &RelayControlFrame::StreamCancel {
                                            stream_id,
                                            reason: Some("客户端读取过慢，缓冲已满".to_string()),
                                        },
                                    ) {
                                        let _ = tx.try_send(Message::Text(cancel_txt));
                                    }
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        let _ = tx.try_send(Message::Pong(p));
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                }
            }
        }
    }

    writer_task.abort();
    if let Ok(mut m) = pending.lock() {
        m.clear();
    }
    let mut map = state.tunnels.write().await;
    if map.get(&ident.key).is_some_and(|cur| cur.conn_id == conn_id) {
        map.remove(&ident.key);
    }
}

struct AbortOnDrop(Option<tokio::task::AbortHandle>);

impl AbortOnDrop {
    fn take(&mut self) -> Option<tokio::task::AbortHandle> {
        self.0.take()
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

struct RelayResponseStream {
    rx: mpsc::Receiver<Result<Bytes, std::io::Error>>,
    stream_id: u64,
    ended: bool,
    tunnel: Arc<ActiveRelayTunnel>,
    req_body_abort: Option<tokio::task::AbortHandle>,
    _permit: OwnedSemaphorePermit,
}

impl Stream for RelayResponseStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(None) => {
                self.ended = true;
                Poll::Ready(None)
            }
            Poll::Ready(Some(item)) => Poll::Ready(Some(item)),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for RelayResponseStream {
    fn drop(&mut self) {
        if let Some(handle) = self.req_body_abort.take() {
            handle.abort();
        }
        if let Ok(mut m) = self.tunnel.pending.lock() {
            m.remove(&self.stream_id);
        }
        if !self.ended
            && let Ok(cancel_txt) = serde_json::to_string(&RelayControlFrame::StreamCancel {
                stream_id: self.stream_id,
                reason: Some("公网客户端提前断开".to_string()),
            })
        {
            let _ = self.tunnel.tx.try_send(Message::Text(cancel_txt));
        }
    }
}

fn is_safe_relay_res_header(lower: &str) -> bool {
    matches!(
        lower,
        "content-type"
            | "cache-control"
            | "pragma"
            | "expires"
            | "location"
            | "www-authenticate"
            | "mcp-session-id"
            | "etag"
            | "last-modified"
            | "content-disposition"
            | "vary"
            | "retry-after"
            | "referrer-policy"
            | "x-robots-tag"
            | "allow"
            | "set-cookie"
    )
}

fn is_safe_location_value(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    !(lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:"))
}

fn is_safe_referrer_policy_value(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "no-referrer"
            | "same-origin"
            | "strict-origin"
            | "strict-origin-when-cross-origin"
            | "origin"
    )
}

fn sanitize_scoped_set_cookie(raw: &str, account_key: &str) -> Option<String> {
    let mut parts = raw.split(';');
    let name_val = parts.next()?.trim();
    let (name, val) = name_val.split_once('=')?;
    if name.trim() != "nexus_oauth_consent" {
        return None;
    }
    let clean_val = val.trim();
    if clean_val.chars().any(|c| c.is_control() || c == ';') {
        return None;
    }
    let mut same_site = "Lax";
    let mut max_age: Option<u32> = None;
    let mut secure = false;
    for attr in parts {
        let trimmed = attr.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let k_low = k.trim().to_ascii_lowercase();
            let v_trim = v.trim();
            match k_low.as_str() {
                "path" | "domain" => {}
                "samesite" => {
                    if v_trim.eq_ignore_ascii_case("strict") {
                        same_site = "Strict";
                    } else if v_trim.eq_ignore_ascii_case("lax") {
                        same_site = "Lax";
                    }
                }
                "max-age" => {
                    if let Ok(secs) = v_trim.parse::<u32>() {
                        max_age = Some(secs);
                    }
                }
                _ => {}
            }
        } else if trimmed.eq_ignore_ascii_case("secure") {
            secure = true;
        }
    }
    let enforced_path = if account_key.is_empty() {
        "/oauth/authorize".to_string()
    } else {
        format!("/t/{account_key}/oauth/authorize")
    };
    let mut out = format!(
        "nexus_oauth_consent={clean_val}; HttpOnly; SameSite={same_site}; Path={enforced_path}"
    );
    if let Some(secs) = max_age {
        out.push_str(&format!("; Max-Age={secs}"));
    }
    if secure {
        out.push_str("; Secure");
    }
    Some(out)
}

pub(super) fn apply_sanitized_relay_res_headers(
    out_headers: &mut HeaderMap,
    raw_headers: &[(String, String)],
    account_key: &str,
) {
    let dynamic_hop = collect_connection_hop_headers(
        raw_headers.iter().map(|(k, v)| (k.as_str(), v.as_str())),
    );
    let mut content_type_lower: Option<String> = None;

    for (k, v) in raw_headers {
        let lower = k.trim().to_ascii_lowercase();
        if !is_safe_relay_res_header(&lower) || dynamic_hop.contains(&lower) {
            continue;
        }
        if lower == "set-cookie" {
            if let Some(clean_cookie) = sanitize_scoped_set_cookie(v, account_key)
                && let Ok(hv) = HeaderValue::from_str(&clean_cookie)
            {
                out_headers.append(header::SET_COOKIE, hv);
            }
            continue;
        }
        if lower == "location" && !is_safe_location_value(v) {
            continue;
        }
        if lower == "referrer-policy" && !is_safe_referrer_policy_value(v) {
            continue;
        }
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(lower.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            if lower == "content-type" && content_type_lower.is_none() {
                content_type_lower = Some(v.to_ascii_lowercase());
            }
            out_headers.append(hn, hv);
        }
    }

    out_headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    out_headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));

    let is_tenant = !account_key.is_empty();
    let is_document_or_unknown = match content_type_lower.as_deref() {
        None => true,
        Some(ct) => {
            ct.contains("html")
                || ct.contains("svg")
                || ct.contains("xml")
                || ct.contains("xhtml")
        }
    };
    if is_tenant || is_document_or_unknown {
        out_headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(STRICT_RELAY_CSP),
        );
    }
}

async fn forward_http_over_tunnel(
    state: &RelayState,
    remote_addr: SocketAddr,
    is_public: bool,
    account_key: &str,
    tunnel: Arc<ActiveRelayTunnel>,
    inner_path: &str,
    req: Request,
) -> Response {
    let Ok(permit) = Arc::clone(&tunnel.stream_sem).try_acquire_owned() else {
        return json_resp(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({ "error": "当前设备并发连接已满，请稍后重试" }),
        );
    };

    let stream_id = tunnel.next_stream_id.fetch_add(1, Ordering::Relaxed);
    let (head_tx, head_rx) = oneshot::channel::<ResHeadPayload>();
    let (body_tx, body_rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(RELAY_STREAM_CHANNEL_CAP);

    if let Ok(mut m) = tunnel.pending.lock() {
        m.insert(
            stream_id,
            PendingRelayStream {
                head_tx: Some(head_tx),
                body_tx,
            },
        );
    }

    let (parts, body) = req.into_parts();
    let method = parts.method.as_str().to_string();
    let has_body = !matches!(parts.method, Method::GET | Method::HEAD | Method::DELETE);
    let client_ip = state
        .ingress
        .extract_client_ip(Some(remote_addr), &parts.headers);
    let req_head = RelayControlFrame::ReqHead {
        stream_id,
        method,
        path: inner_path.to_string(),
        query: parts.uri.query().map(String::from),
        headers: sanitize_forwarded_req_headers(&parts.headers),
        client_ip,
        is_public,
        has_body,
    };

    let Ok(head_json) = serde_json::to_string(&req_head) else {
        if let Ok(mut m) = tunnel.pending.lock() {
            m.remove(&stream_id);
        }
        return json_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": "序列化中继请求失败" }),
        );
    };

    if tunnel.tx.send(Message::Text(head_json)).await.is_err() {
        if let Ok(mut m) = tunnel.pending.lock() {
            m.remove(&stream_id);
        }
        return json_resp(
            StatusCode::BAD_GATEWAY,
            &json!({ "error": "目标设备中继连接已断开" }),
        );
    }

    let mut req_body_guard = if has_body {
        let tx_body = tunnel.tx.clone();
        let jh = tokio::spawn(async move {
            let mut stream = body.into_data_stream();
            let mut total = 0usize;
            loop {
                let next_chunk = match tokio::time::timeout(
                    RELAY_REQ_BODY_CHUNK_TIMEOUT,
                    stream.next(),
                )
                .await
                {
                    Ok(Some(chunk)) => chunk,
                    Ok(None) => break,
                    Err(_) => {
                        if let Ok(cancel_txt) = serde_json::to_string(
                            &RelayControlFrame::StreamCancel {
                                stream_id,
                                reason: Some("读取请求体分块超时".to_string()),
                            },
                        ) {
                            let _ = tx_body.try_send(Message::Text(cancel_txt));
                        }
                        return;
                    }
                };
                match next_chunk {
                    Ok(bytes) => {
                        if bytes.is_empty() {
                            continue;
                        }
                        total = total.saturating_add(bytes.len());
                        if total > MAX_RELAY_REQ_BODY_BYTES {
                            if let Ok(cancel_txt) = serde_json::to_string(
                                &RelayControlFrame::StreamCancel {
                                    stream_id,
                                    reason: Some("请求体超出上限".to_string()),
                                },
                            ) {
                                let _ = tx_body.try_send(Message::Text(cancel_txt));
                            }
                            return;
                        }
                        for slice in bytes.chunks(MAX_CHUNK_BYTES) {
                            let frame = encode_chunk_frame(CHUNK_REQ, stream_id, slice);
                            if !matches!(
                                tokio::time::timeout(
                                    RELAY_REQ_BODY_CHUNK_TIMEOUT,
                                    tx_body.send(Message::Binary(frame)),
                                )
                                .await,
                                Ok(Ok(()))
                            ) {
                                return;
                            }
                        }
                    }
                    Err(_) => {
                        if let Ok(cancel_txt) = serde_json::to_string(
                            &RelayControlFrame::StreamCancel {
                                stream_id,
                                reason: Some("读取请求体失败".to_string()),
                            },
                        ) {
                            let _ = tx_body.try_send(Message::Text(cancel_txt));
                        }
                        return;
                    }
                }
            }
            if let Ok(end_txt) = serde_json::to_string(&RelayControlFrame::ReqEnd { stream_id }) {
                let _ = tx_body.send(Message::Text(end_txt)).await;
            }
        });
        AbortOnDrop(Some(jh.abort_handle()))
    } else {
        AbortOnDrop(None)
    };

    let head = match tokio::time::timeout(RELAY_HEAD_WAIT_TIMEOUT, head_rx).await {
        Ok(Ok(h)) => h,
        Ok(Err(_)) => {
            if let Ok(mut m) = tunnel.pending.lock() {
                m.remove(&stream_id);
            }
            return json_resp(
                StatusCode::BAD_GATEWAY,
                &json!({ "error": "目标设备在处理请求期间断开连接" }),
            );
        }
        Err(_) => {
            if let Ok(mut m) = tunnel.pending.lock() {
                m.remove(&stream_id);
            }
            if let Ok(cancel_txt) = serde_json::to_string(&RelayControlFrame::StreamCancel {
                stream_id,
                reason: Some("响应头超时".to_string()),
            }) {
                let _ = tunnel.tx.try_send(Message::Text(cancel_txt));
            }
            return json_resp(
                StatusCode::GATEWAY_TIMEOUT,
                &json!({ "error": "等待本机响应超时" }),
            );
        }
    };

    let status = StatusCode::from_u16(head.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let resp_body = if head.has_body {
        Body::from_stream(RelayResponseStream {
            rx: body_rx,
            stream_id,
            ended: false,
            tunnel,
            req_body_abort: req_body_guard.take(),
            _permit: permit,
        })
    } else {
        drop(permit);
        Body::empty()
    };

    let mut resp = Response::new(resp_body);
    *resp.status_mut() = status;
    apply_sanitized_relay_res_headers(resp.headers_mut(), &head.headers, account_key);
    resp
}
