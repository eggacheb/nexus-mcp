use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, RwLock};
use std::sync::atomic::{AtomicU64, Ordering};

use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::config::IngressMode;
use crate::log_store::LogStore;
use crate::oauth::{OAuthProvider, now_ms, random_token_b64url, safe_equal, stealth_404_response};

use super::cidr_ranges::{
    GoogleCidrMatcher, TrustedProxyMatcher, extract_client_ip_with_trusted,
    has_proxy_forwarding_headers, is_lan_direct_request, is_loopback_hostname, is_loopback_ip,
    is_public_request, is_rfc1918_or_loopback_ip, normalize_ip_addr, parse_host_parts,
    parse_hostname_from_url,
};
use super::{PROBE_HEADER_NAME, RPC_AUTH_FAILED, is_icon_path};

const INVALID_TOKEN_WINDOW_MS: u64 = 60_000;
const INVALID_TOKEN_LIMIT: usize = 10;
const INVALID_TOKEN_LOCK_MS: u64 = 5 * 60 * 1000;
const MAX_TRACKED_AUTH_IPS: usize = 1_000;
const MAX_TRACKED_AUTH_ACCOUNTS: usize = 1_000;
const LOGIN_ACCOUNT_KEY_PREFIX: &str = "login_acct:";

fn required_google_ua(pathname: &str) -> Option<&'static str> {
    if pathname == "/mcp"
        || pathname == "/.well-known/oauth-protected-resource"
        || pathname.starts_with("/.well-known/oauth-protected-resource/")
        || pathname == "/.well-known/oauth-authorization-server"
        || pathname.starts_with("/.well-known/oauth-authorization-server/")
        || pathname == "/.well-known/openid-configuration"
        || pathname.starts_with("/.well-known/openid-configuration/")
    {
        return Some("Google");
    }
    if pathname == "/oauth/register" || pathname == "/oauth/token" {
        return Some("OpenAuth");
    }
    None
}

pub fn is_media_link_path(pathname: &str) -> bool {
    let Some(tok) = pathname.strip_prefix("/media/") else {
        return false;
    };
    !tok.is_empty() && !tok.contains('/')
}

pub fn json_rpc_error_response(
    status: StatusCode,
    code: i64,
    message: &str,
    extra_headers: &[(&str, String)],
) -> Response {
    let payload = json!({
        "jsonrpc": "2.0",
        "error": {
            "code": code,
            "message": message,
        },
        "id": Value::Null,
    });
    let body = serde_json::to_vec(&payload).unwrap_or_default();
    let mut resp = (status, body).into_response();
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
    for (k, v) in extra_headers {
        if let (Ok(hn), Ok(hv)) = (
            header::HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            h.insert(hn, hv);
        }
    }
    resp
}

struct BruteLockState {
    hits: HashMap<String, Vec<u64>>,
    locked_until: HashMap<String, u64>,
}

impl BruteLockState {
    fn new() -> Self {
        Self {
            hits: HashMap::new(),
            locked_until: HashMap::new(),
        }
    }

    fn is_locked(&mut self, key: &str, now: u64) -> bool {
        if let Some(&until) = self.locked_until.get(key) {
            if now < until {
                return true;
            }
            self.locked_until.remove(key);
        }
        false
    }

    fn record_failure(&mut self, key: &str, now: u64, max_entries: usize) -> bool {
        let cutoff = now.saturating_sub(INVALID_TOKEN_WINDOW_MS);
        if self.hits.len() >= max_entries {
            self.hits.retain(|_, v| v.last().is_some_and(|&ts| ts > cutoff));
            if !self.hits.contains_key(key) && self.hits.len() >= max_entries {
                let to_evict = self.hits.len() - max_entries + 1;
                let mut oldest: Vec<(u64, String)> = self
                    .hits
                    .iter()
                    .map(|(k, v)| (v.last().copied().unwrap_or(0), k.clone()))
                    .collect();
                oldest.sort_by_key(|(ts, _)| *ts);
                for (_, old_key) in oldest.into_iter().take(to_evict) {
                    self.hits.remove(&old_key);
                }
            }
        }
        let exceeded = {
            let hits = self.hits.entry(key.to_string()).or_default();
            hits.retain(|&ts| ts > cutoff);
            hits.push(now);
            hits.len() > INVALID_TOKEN_LIMIT
        };
        if exceeded {
            if self.locked_until.len() >= max_entries {
                self.locked_until.retain(|_, &mut u| u > now);
                if !self.locked_until.contains_key(key) && self.locked_until.len() >= max_entries {
                    let to_evict = self.locked_until.len() - max_entries + 1;
                    let mut oldest: Vec<(u64, String)> = self
                        .locked_until
                        .iter()
                        .map(|(k, &u)| (u, k.clone()))
                        .collect();
                    oldest.sort_by_key(|(u, _)| *u);
                    for (_, old_key) in oldest.into_iter().take(to_evict) {
                        self.locked_until.remove(&old_key);
                    }
                }
            }
            self.locked_until
                .insert(key.to_string(), now + INVALID_TOKEN_LOCK_MS);
            return true;
        }
        false
    }
}

pub struct IngressGuard {
    google_cidr: Arc<GoogleCidrMatcher>,
    trusted_proxies: Arc<TrustedProxyMatcher>,
    probe_secret: String,
    blocked_count: AtomicU64,
    dynamic_public_urls: RwLock<Vec<String>>,
    brute: Mutex<BruteLockState>,
    account_brute: Mutex<BruteLockState>,
}

impl IngressGuard {
    pub fn new(google_cidr: Arc<GoogleCidrMatcher>) -> Self {
        Self::with_trusted_proxies(google_cidr, Arc::new(TrustedProxyMatcher::empty()))
    }

    pub fn with_trusted_proxies(
        google_cidr: Arc<GoogleCidrMatcher>,
        trusted_proxies: Arc<TrustedProxyMatcher>,
    ) -> Self {
        Self {
            google_cidr,
            trusted_proxies,
            probe_secret: random_token_b64url("nxprobe_"),
            blocked_count: AtomicU64::new(0),
            dynamic_public_urls: RwLock::new(Vec::new()),
            brute: Mutex::new(BruteLockState::new()),
            account_brute: Mutex::new(BruteLockState::new()),
        }
    }

    pub fn is_trusted_proxy_peer(&self, remote_addr: Option<SocketAddr>) -> bool {
        remote_addr.is_some_and(|sa| {
            is_loopback_ip(sa.ip()) || self.trusted_proxies.matches_ip(sa.ip())
        })
    }

    pub fn extract_client_ip(
        &self,
        remote_addr: Option<SocketAddr>,
        headers: &HeaderMap,
    ) -> Option<String> {
        extract_client_ip_with_trusted(remote_addr, headers, Some(&self.trusted_proxies))
    }

    pub fn probe_token(&self) -> &str {
        &self.probe_secret
    }

    pub fn blocked_count(&self) -> u64 {
        self.blocked_count.load(Ordering::Relaxed)
    }

    pub fn matches_google_cidr(&self, ip: Option<&str>) -> bool {
        self.google_cidr.matches(ip)
    }

    pub fn set_dynamic_public_urls(&self, urls: Vec<String>) {
        if let Ok(mut guard) = self.dynamic_public_urls.write() {
            *guard = urls.into_iter().filter(|u| !u.trim().is_empty()).collect();
        }
    }

    fn record_block(&self, pathname: &str, reason: &str, client_ip: Option<&str>, logs: &LogStore) -> Response {
        self.blocked_count.fetch_add(1, Ordering::Relaxed);
        logs.debug(
            "ingress.block",
            &[
                ("reason", json!(reason)),
                ("path", json!(pathname)),
                ("ip", json!(client_ip)),
            ],
        );
        stealth_404_response()
    }

    /// 阶段 ①：入口门禁。返回 `Some(Response)` 表示已拦截或已直接响应，返回 `None` 表示放行。
    pub fn enforce_ingress_gate(
        &self,
        remote_addr: Option<SocketAddr>,
        headers: &HeaderMap,
        pathname: &str,
        ingress_mode: IngressMode,
        logs: &LogStore,
    ) -> Option<Response> {
        // 多节点专属接入路径交由 NodeHub / NodeDist 独立鉴权（公网无有效配对码时一律回隐身 404）
        if pathname == "/node/pair"
            || pathname == "/node/ws"
            || pathname.starts_with("/node/stream/")
            || pathname == "/node/knock"
            || pathname == "/node/knock/poll"
            || pathname == "/node/install.ps1"
            || pathname == "/node/install.sh"
            || pathname == "/node/bin"
        {
            return None;
        }

        if !is_public_request(remote_addr, headers) {
            return None;
        }

        let client_ip = self.extract_client_ip(remote_addr, headers);
        if pathname == "/health" {
            if ingress_mode == IngressMode::Any {
                return Some(json_ok_simple(&json!({ "ok": true })));
            }
            let provided = headers
                .get(PROBE_HEADER_NAME)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if !provided.is_empty() && safe_equal(provided, &self.probe_secret) {
                return Some(json_ok_simple(&json!({ "ok": true })));
            }
            return Some(self.record_block(
                pathname,
                "health_probe_missing",
                client_ip.as_deref(),
                logs,
            ));
        }

        if pathname == "/.well-known/oauth-protected-resource" {
            let provided = headers
                .get(PROBE_HEADER_NAME)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if !provided.is_empty() && safe_equal(provided, &self.probe_secret) {
                return None;
            }
        }

        if ingress_mode == IngressMode::Any {
            return None;
        }

        // 品牌图标需供 Gemini 与浏览器直接拉取展示，交由 handle_icon_request 静态响应
        if is_icon_path(pathname) {
            return None;
        }

        if pathname == "/oauth/authorize" {
            return None;
        }

        if is_media_link_path(pathname) {
            let ua = headers
                .get(header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if !ua.contains("Google-Agent") {
                return Some(self.record_block(pathname, "ua_mismatch", client_ip.as_deref(), logs));
            }
            return None;
        }

        let Some(expected_ua) = required_google_ua(pathname) else {
            return Some(self.record_block(
                pathname,
                "path_not_allowed",
                client_ip.as_deref(),
                logs,
            ));
        };

        let ua = headers
            .get(header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if ua != expected_ua {
            return Some(self.record_block(pathname, "ua_mismatch", client_ip.as_deref(), logs));
        }

        if !self.google_cidr.matches(client_ip.as_deref()) {
            return Some(self.record_block(pathname, "ip_not_google", client_ip.as_deref(), logs));
        }

        None
    }

    /// 阶段 ②：OAuth 配对锁。
    /// - 公网路径在锁定态下统一返回隐身 404；
    /// - 本机/非公网路径在锁定态下同样拒绝 `/oauth/register`（403），
    ///   `/oauth/authorize` 交由 `OAuthProvider` 在锁内严格校验活跃配对窗口 + 6 位验证码（或显式 MCP 令牌）。
    pub fn enforce_pairing_lock(
        &self,
        remote_addr: Option<SocketAddr>,
        headers: &HeaderMap,
        pathname: &str,
        is_pairing_open: bool,
        logs: &LogStore,
    ) -> Option<Response> {
        if pathname != "/oauth/register" && pathname != "/oauth/authorize" {
            return None;
        }
        if is_pairing_open {
            return None;
        }
        if is_public_request(remote_addr, headers) {
            logs.debug("pairing.block", &[("path", json!(pathname))]);
            return Some(stealth_404_response());
        }
        if pathname == "/oauth/register" {
            logs.debug("pairing.block_local", &[("path", json!(pathname))]);
            let body = serde_json::to_vec(&json!({
                "error": "access_denied",
                "error_description": "配对锁已开启，请先在桌面端面板开启限时配对窗口后再注册新连接器",
            }))
            .unwrap_or_default();
            let mut resp = (StatusCode::FORBIDDEN, body).into_response();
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
            return Some(resp);
        }
        None
    }

    /// 阶段 ⑥：`/mcp` Host 与 Origin 校验。
    pub fn enforce_mcp_host_and_origin(
        &self,
        remote_addr: Option<SocketAddr>,
        headers: &HeaderMap,
        ingress_mode: IngressMode,
        configured_urls: &[Option<&str>],
        logs: &LogStore,
    ) -> Option<Response> {
        let mut public_hosts = HashSet::new();
        for u in configured_urls.iter().flatten() {
            if let Some(h) = parse_hostname_from_url(u) {
                public_hosts.insert(h);
            }
        }
        if let Ok(dyn_urls) = self.dynamic_public_urls.read() {
            for u in dyn_urls.iter() {
                if let Some(h) = parse_hostname_from_url(u) {
                    public_hosts.insert(h);
                }
            }
        }

        let raw_host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
        let Some((host_name, host_port)) = parse_host_parts(raw_host) else {
            logs.warn("auth.deny", &[("status", json!(403)), ("reason", json!("invalid_host"))]);
            return Some(json_rpc_error_response(
                StatusCode::FORBIDDEN,
                RPC_AUTH_FAILED,
                "拒绝非法 Host 头的请求。",
                &[],
            ));
        };

        let is_pub = is_public_request(remote_addr, headers);
        let is_loopback = !is_pub && is_loopback_hostname(&host_name);
        let is_lan_ip = ingress_mode == IngressMode::Any
            && is_lan_direct_request(remote_addr, headers)
            && normalize_ip_addr(&host_name).is_some_and(is_rfc1918_or_loopback_ip);
        let is_public_tunnel = public_hosts.contains(&host_name);
        if !is_loopback && !is_lan_ip && !is_public_tunnel {
            logs.warn(
                "auth.deny",
                &[
                    ("status", json!(403)),
                    ("reason", json!("invalid_host")),
                    ("host", json!(host_name)),
                ],
            );
            return Some(json_rpc_error_response(
                StatusCode::FORBIDDEN,
                RPC_AUTH_FAILED,
                "拒绝非法 Host 头的请求。",
                &[],
            ));
        }

        if let Some(origin_val) = headers.get(header::ORIGIN) {
            let raw_origin = origin_val.to_str().ok().unwrap_or("");
            let mut origin_ok = false;
            if !raw_origin.is_empty() && !raw_origin.eq_ignore_ascii_case("null")
                && let Ok(parsed) = url::Url::parse(raw_origin)
            {
                let scheme = parsed.scheme();
                let default_port = if scheme == "http" && (is_loopback || is_lan_ip) {
                    Some("80")
                } else if scheme == "https" && is_public_tunnel {
                    Some("443")
                } else {
                    None
                };
                if let Some(def_p) = default_port
                    && let Some(orig_host) = parsed.host_str()
                {
                    let orig_clean = orig_host.trim_matches(['[', ']']).to_ascii_lowercase();
                    let orig_port = parsed
                        .port()
                        .map(|p| p.to_string())
                        .unwrap_or_else(|| def_p.to_string());
                    let req_port = if host_port.is_empty() {
                        def_p.to_string()
                    } else {
                        host_port
                    };
                    origin_ok = orig_clean == host_name && orig_port == req_port;
                }
            }
            if !origin_ok {
                logs.warn("auth.deny", &[("status", json!(403)), ("reason", json!("invalid_origin"))]);
                return Some(json_rpc_error_response(
                    StatusCode::FORBIDDEN,
                    RPC_AUTH_FAILED,
                    "拒绝非法 Origin 头的请求。",
                    &[],
                ));
            }
        }
        None
    }

    /// 阶段 ⑧：静态 Bearer / OAuth 双通道鉴权与 invalid_token 防爆破锁。
    #[allow(clippy::too_many_arguments)]
    pub fn enforce_mcp_auth(
        &self,
        method: &Method,
        remote_addr: Option<SocketAddr>,
        headers: &HeaderMap,
        static_token: &str,
        public_base_url: &str,
        oauth: &OAuthProvider,
        logs: &LogStore,
    ) -> Option<Response> {
        let is_pub = is_public_request(remote_addr, headers);
        let client_ip = self
            .extract_client_ip(remote_addr, headers)
            .unwrap_or_else(|| "unknown".to_string());
        let now = now_ms();
        let raw_auth = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());

        if !static_token.is_empty()
            && self.is_ip_locked(&client_ip, now)
            && (is_pub || raw_auth.is_some_and(|s| !s.trim().is_empty()))
        {
            logs.warn("auth.brute_lock", &[("status", json!(429)), ("ip", json!(client_ip))]);
            if is_pub {
                return Some(stealth_404_response());
            }
            return Some(json_rpc_error_response(
                StatusCode::TOO_MANY_REQUESTS,
                RPC_AUTH_FAILED,
                "错误令牌尝试过于频繁，请稍后再试。",
                &[],
            ));
        }

        if static_token.is_empty() {
            let is_loop = remote_addr.is_some_and(|sa| is_loopback_ip(sa.ip()));
            if !is_loop {
                return Some(json_rpc_error_response(
                    StatusCode::FORBIDDEN,
                    RPC_AUTH_FAILED,
                    "配置里没有令牌，只接受本机连接。",
                    &[],
                ));
            }
            if has_proxy_forwarding_headers(headers) {
                return Some(json_rpc_error_response(
                    StatusCode::FORBIDDEN,
                    RPC_AUTH_FAILED,
                    "配置里没有令牌，只接受本机直连；拒绝经隧道或反向代理转发的请求。",
                    &[],
                ));
            }
            let raw_host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
            let host_ok = parse_host_parts(raw_host).is_some_and(|(h, _)| is_loopback_hostname(&h));
            if !host_ok {
                return Some(json_rpc_error_response(
                    StatusCode::FORBIDDEN,
                    RPC_AUTH_FAILED,
                    "配置里没有令牌，只接受本机直连；拒绝非本机 Host 头的请求。",
                    &[],
                ));
            }
            return None;
        }

        let Some(auth_str) = raw_auth.map(str::trim).filter(|s| !s.is_empty()) else {
            let www = OAuthProvider::www_authenticate(public_base_url, None);
            if *method == Method::HEAD || *method == Method::DELETE {
                logs.debug("auth.deny", &[("status", json!(401)), ("reason", json!("missing_credentials"))]);
            } else {
                logs.warn("auth.deny", &[("status", json!(401)), ("reason", json!("missing_credentials"))]);
            }
            return Some(json_rpc_error_response(
                StatusCode::UNAUTHORIZED,
                RPC_AUTH_FAILED,
                "缺少 Authorization 请求头，需要 Bearer 令牌。",
                &[("WWW-Authenticate", www)],
            ));
        };

        let mut parts = auth_str.split_whitespace();
        let scheme = parts.next().unwrap_or("");
        let token_val = parts.next().unwrap_or("");
        if parts.next().is_some() || !scheme.eq_ignore_ascii_case("bearer") || token_val.is_empty() {
            let www = OAuthProvider::www_authenticate(public_base_url, None);
            return Some(json_rpc_error_response(
                StatusCode::UNAUTHORIZED,
                RPC_AUTH_FAILED,
                "Authorization 头格式不对，需要写成 Bearer <令牌>。",
                &[("WWW-Authenticate", www)],
            ));
        }

        if safe_equal(token_val, static_token) || oauth.validate_access_token(static_token, token_val) {
            return None;
        }

        if self.record_invalid_token(&client_ip, now) {
            logs.warn("auth.brute_lock", &[("status", json!(429)), ("ip", json!(client_ip))]);
            if is_pub {
                return Some(stealth_404_response());
            }
            return Some(json_rpc_error_response(
                StatusCode::TOO_MANY_REQUESTS,
                RPC_AUTH_FAILED,
                "错误令牌尝试过于频繁，请稍后再试。",
                &[],
            ));
        }

        logs.warn(
            "auth.deny",
            &[
                ("status", json!(401)),
                ("reason", json!("invalid_token")),
                ("ip", json!(client_ip)),
            ],
        );
        let www = OAuthProvider::www_authenticate(public_base_url, Some("invalid_token"));
        Some(json_rpc_error_response(
            StatusCode::UNAUTHORIZED,
            RPC_AUTH_FAILED,
            "令牌不正确：既不是静态 Bearer 令牌，也不是有效的 OAuth 访问令牌。",
            &[("WWW-Authenticate", www)],
        ))
    }

    pub fn is_ip_locked(&self, ip: &str, now: u64) -> bool {
        let lock_table = if ip.starts_with(LOGIN_ACCOUNT_KEY_PREFIX) {
            &self.account_brute
        } else {
            &self.brute
        };
        let Ok(mut guard) = lock_table.lock() else {
            return false;
        };
        guard.is_locked(ip, now)
    }

    pub fn record_invalid_token(&self, ip: &str, now: u64) -> bool {
        let (lock_table, cap) = if ip.starts_with(LOGIN_ACCOUNT_KEY_PREFIX) {
            (&self.account_brute, MAX_TRACKED_AUTH_ACCOUNTS)
        } else {
            (&self.brute, MAX_TRACKED_AUTH_IPS)
        };
        let Ok(mut guard) = lock_table.lock() else {
            return false;
        };
        guard.record_failure(ip, now, cap)
    }
}

fn json_ok_simple(val: &Value) -> Response {
    let body = serde_json::to_vec(val).unwrap_or_default();
    let mut resp = (StatusCode::OK, body).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}
