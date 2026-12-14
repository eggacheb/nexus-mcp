//! 入口门禁（Google CIDR + UA + 探针 + 配对锁）、`/mcp` Host/Origin 校验、IP 防爆破锁与静态图标。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use serde_json::{Value, json};

use crate::config::{IngressMode, write_private_file_atomic};
use crate::log_store::LogStore;
use crate::oauth::{OAuthProvider, now_ms, random_token_b64url, safe_equal, stealth_404_response};

pub const PROBE_HEADER_NAME: &str = "x-nexus-probe";
pub const RPC_AUTH_FAILED: i64 = -32001;

const INVALID_TOKEN_WINDOW_MS: u64 = 60_000;
const INVALID_TOKEN_LIMIT: usize = 10;
const INVALID_TOKEN_LOCK_MS: u64 = 5 * 60 * 1000;
const MAX_TRACKED_AUTH_IPS: usize = 1_000;

const DEFAULT_GOOGLE_CIDR_URL: &str = "https://www.gstatic.com/ipranges/goog.json";

const BUILTIN_GOOGLE_CIDRS: &[&str] = &[
    "8.8.4.0/24",
    "8.8.8.0/24",
    "8.34.208.0/20",
    "8.35.192.0/20",
    "23.236.48.0/20",
    "23.251.128.0/19",
    "34.0.0.0/9",
    "34.128.0.0/10",
    "35.184.0.0/13",
    "35.192.0.0/11",
    "35.224.0.0/12",
    "35.240.0.0/13",
    "64.15.112.0/20",
    "64.233.160.0/19",
    "66.102.0.0/20",
    "66.249.64.0/19",
    "70.32.128.0/19",
    "72.14.192.0/18",
    "74.125.0.0/16",
    "104.154.0.0/15",
    "104.196.0.0/14",
    "104.237.160.0/19",
    "107.167.160.0/19",
    "107.178.192.0/18",
    "108.59.80.0/20",
    "108.170.192.0/18",
    "108.177.0.0/17",
    "130.211.0.0/16",
    "136.112.0.0/12",
    "142.250.0.0/15",
    "146.148.0.0/17",
    "162.216.148.0/22",
    "162.222.176.0/21",
    "172.217.0.0/16",
    "172.253.0.0/16",
    "173.194.0.0/16",
    "192.158.28.0/22",
    "192.178.0.0/15",
    "193.186.4.0/24",
    "199.36.154.0/23",
    "199.36.156.0/24",
    "199.192.112.0/22",
    "199.223.232.0/21",
    "207.223.160.0/20",
    "208.65.152.0/22",
    "208.68.108.0/22",
    "208.81.188.0/22",
    "208.117.224.0/19",
    "209.85.128.0/17",
    "216.58.192.0/19",
    "216.239.32.0/19",
    "2001:4860::/32",
    "2404:6800::/32",
    "2600:1900::/28",
    "2607:f8b0::/32",
    "2800:3f0::/32",
    "2a00:1450::/32",
    "2c0f:fb50::/32",
];

pub const ICON_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 64 64\" width=\"64\" height=\"64\"><defs><linearGradient id=\"bg\" x1=\"0\" y1=\"0\" x2=\"0\" y2=\"1\"><stop offset=\"0%\" stop-color=\"#2563eb\"/><stop offset=\"100%\" stop-color=\"#4f46e5\"/></linearGradient></defs><rect width=\"64\" height=\"64\" rx=\"14\" fill=\"url(#bg)\"/><path d=\"M18 46V18L46 46V18\" fill=\"none\" stroke=\"#ffffff\" stroke-width=\"7\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/><circle cx=\"18\" cy=\"46\" r=\"5.5\" fill=\"#ffffff\"/><circle cx=\"18\" cy=\"18\" r=\"5.5\" fill=\"#ffffff\"/><circle cx=\"46\" cy=\"46\" r=\"5.5\" fill=\"#ffffff\"/><circle cx=\"46\" cy=\"18\" r=\"5.5\" fill=\"#7dd3fc\"/></svg>";

const ICON_PNG_B64: &str = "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";

pub fn server_icons(base_url: &str) -> Value {
    let base = base_url.trim_end_matches('/');
    json!([
        { "src": format!("{base}/icon.png"), "mimeType": "image/png", "sizes": ["64x64"] },
        { "src": format!("{base}/favicon.svg"), "mimeType": "image/svg+xml", "sizes": ["any"] },
    ])
}

pub fn is_icon_path(pathname: &str) -> bool {
    matches!(
        pathname,
        "/favicon.ico" | "/favicon.svg" | "/icon.png" | "/apple-touch-icon.png"
    )
}

pub fn handle_icon_request(method: &Method, pathname: &str) -> Option<Response> {
    let (ctype, body): (&'static str, Vec<u8>) = match pathname {
        "/favicon.svg" => ("image/svg+xml; charset=utf-8", ICON_SVG.as_bytes().to_vec()),
        "/icon.png" | "/apple-touch-icon.png" | "/favicon.ico" => {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(ICON_PNG_B64)
                .unwrap_or_default();
            ("image/png", bytes)
        }
        _ => return None,
    };

    if *method != Method::GET && *method != Method::HEAD {
        let mut resp = StatusCode::METHOD_NOT_ALLOWED.into_response();
        resp.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return Some(resp);
    }

    let len = body.len();
    let payload = if *method == Method::HEAD { Vec::new() } else { body };
    let mut resp = (StatusCode::OK, payload).into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(ctype));
    if let Ok(hv) = HeaderValue::from_str(&len.to_string()) {
        h.insert(header::CONTENT_LENGTH, hv);
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=86400"),
    );
    Some(resp)
}

#[derive(Debug, Clone, Copy)]
struct Ipv4Rule {
    network: u32,
    mask: u32,
}

#[derive(Debug, Clone, Copy)]
struct Ipv6Rule {
    network: u128,
    mask: u128,
}

#[derive(Debug, Clone, Default)]
struct ParsedRuleSet {
    v4: Vec<Ipv4Rule>,
    v6: Vec<Ipv6Rule>,
}

fn strip_ip_brackets_and_zone(raw: &str) -> &str {
    let mut clean = raw.trim();
    if let Some(inner) = clean.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        clean = inner;
    }
    if let Some((before_zone, _)) = clean.split_once('%') {
        clean = before_zone;
    }
    clean
}

pub fn normalize_ip_addr(raw: &str) -> Option<IpAddr> {
    let clean = strip_ip_brackets_and_zone(raw);
    let parsed: IpAddr = clean.parse().ok()?;
    match parsed {
        IpAddr::V4(v4) => Some(IpAddr::V4(v4)),
        IpAddr::V6(v6) => {
            if let Some(mapped_v4) = v6.to_ipv4_mapped() {
                Some(IpAddr::V4(mapped_v4))
            } else {
                Some(IpAddr::V6(v6))
            }
        }
    }
}

fn parse_cidr_rule(cidr: &str) -> Option<Result<Ipv4Rule, Ipv6Rule>> {
    let (addr_str, prefix_str) = cidr.trim().split_once('/')?;
    let prefix: u32 = prefix_str.trim().parse().ok()?;
    match normalize_ip_addr(addr_str)? {
        IpAddr::V4(v4) => {
            if prefix > 32 {
                return None;
            }
            let bits = u32::from(v4);
            let mask = if prefix == 0 {
                0
            } else {
                !0u32 << (32 - prefix)
            };
            Some(Ok(Ipv4Rule {
                network: bits & mask,
                mask,
            }))
        }
        IpAddr::V6(v6) => {
            if prefix > 128 {
                return None;
            }
            let bits = u128::from(v6);
            let mask = if prefix == 0 {
                0
            } else {
                !0u128 << (128 - prefix)
            };
            Some(Err(Ipv6Rule {
                network: bits & mask,
                mask,
            }))
        }
    }
}

fn compile_cidrs(cidrs: &[String]) -> ParsedRuleSet {
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    for c in cidrs {
        match parse_cidr_rule(c) {
            Some(Ok(r4)) => v4.push(r4),
            Some(Err(r6)) => v6.push(r6),
            None => {}
        }
    }
    ParsedRuleSet { v4, v6 }
}

fn extract_cidrs_from_goog_json(val: &Value) -> Option<Vec<String>> {
    let prefixes = val.get("prefixes")?.as_array()?;
    let mut out = Vec::with_capacity(prefixes.len());
    for entry in prefixes {
        if let Some(p4) = entry.get("ipv4Prefix").and_then(Value::as_str)
            && parse_cidr_rule(p4).is_some()
        {
            out.push(p4.trim().to_string());
        } else if let Some(p6) = entry.get("ipv6Prefix").and_then(Value::as_str)
            && parse_cidr_rule(p6).is_some()
        {
            out.push(p6.trim().to_string());
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

pub struct GoogleCidrMatcher {
    cache_path: PathBuf,
    source_url: String,
    rules: RwLock<ParsedRuleSet>,
}

impl GoogleCidrMatcher {
    pub fn new(cache_path: PathBuf, source_url: Option<String>) -> Arc<Self> {
        let initial = if cache_path.exists() {
            fs::read_to_string(&cache_path)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| extract_cidrs_from_goog_json(&v))
                .map(|c| compile_cidrs(&c))
                .filter(|r| !r.v4.is_empty() || !r.v6.is_empty())
        } else {
            None
        }
        .unwrap_or_else(|| {
            let builtin: Vec<String> = BUILTIN_GOOGLE_CIDRS.iter().map(|s| (*s).to_string()).collect();
            compile_cidrs(&builtin)
        });

        Arc::new(Self {
            cache_path,
            source_url: source_url.unwrap_or_else(|| DEFAULT_GOOGLE_CIDR_URL.to_string()),
            rules: RwLock::new(initial),
        })
    }

    pub fn matches(&self, raw_ip: Option<&str>) -> bool {
        let Some(ip_str) = raw_ip else {
            return false;
        };
        let Some(addr) = normalize_ip_addr(ip_str) else {
            return false;
        };
        let Ok(guard) = self.rules.read() else {
            return false;
        };
        match addr {
            IpAddr::V4(v4) => {
                let bits = u32::from(v4);
                guard.v4.iter().any(|r| (bits & r.mask) == r.network)
            }
            IpAddr::V6(v6) => {
                let bits = u128::from(v6);
                guard.v6.iter().any(|r| (bits & r.mask) == r.network)
            }
        }
    }

    pub fn spawn_background_refresh(self: &Arc<Self>) {
        let trimmed = self.source_url.trim();
        if trimmed.eq_ignore_ascii_case("off") || trimmed.eq_ignore_ascii_case("none") || trimmed.is_empty() {
            return;
        }
        let matcher = Arc::clone(self);
        tokio::spawn(async move {
            let Ok(client) = reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
            else {
                return;
            };
            loop {
                if let Ok(resp) = client.get(&matcher.source_url).send().await
                    && resp.status().is_success()
                    && let Ok(text) = resp.text().await
                    && let Ok(val) = serde_json::from_str::<Value>(&text)
                    && let Some(cidrs) = extract_cidrs_from_goog_json(&val)
                {
                    let compiled = compile_cidrs(&cidrs);
                    if !compiled.v4.is_empty() || !compiled.v6.is_empty() {
                        if let Ok(mut guard) = matcher.rules.write() {
                            *guard = compiled;
                        }
                        let _ = write_private_file_atomic(&matcher.cache_path, &text);
                    }
                }
                tokio::time::sleep(Duration::from_secs(24 * 3600)).await;
            }
        });
    }
}

pub fn has_proxy_forwarding_headers(headers: &HeaderMap) -> bool {
    const PROXY_HEADERS: &[&str] = &[
        "cf-connecting-ip",
        "cf-ray",
        "cf-ipcountry",
        "x-forwarded-for",
        "x-forwarded-proto",
        "x-forwarded-host",
        "x-original-forwarded-for",
        "x-real-ip",
        "x-client-ip",
        "forwarded",
        "true-client-ip",
        "fly-client-ip",
        "fastly-client-ip",
        "tailscale-user-login",
        "tailscale-funnel-request",
    ];
    PROXY_HEADERS
        .iter()
        .any(|&h| headers.contains_key(h))
}

pub fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

pub fn is_rfc1918_or_loopback_ip(ip: IpAddr) -> bool {
    let norm = match ip {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
    };
    match norm {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local(),
    }
}

/// 判定请求是否来自公网/反向代理（即非纯净本机回环直连）。
pub fn is_public_request(remote_addr: Option<SocketAddr>, headers: &HeaderMap) -> bool {
    if has_proxy_forwarding_headers(headers) {
        return true;
    }
    match remote_addr {
        Some(sa) => !is_loopback_ip(sa.ip()),
        None => true,
    }
}

/// 判定请求是否为无代理头、防 DNS Rebinding、防跨站的局域网或本机物理直连。
pub fn is_lan_direct_request(remote_addr: Option<SocketAddr>, headers: &HeaderMap) -> bool {
    if has_proxy_forwarding_headers(headers) {
        return false;
    }
    let Some(sa) = remote_addr else {
        return false;
    };
    if !is_rfc1918_or_loopback_ip(sa.ip()) {
        return false;
    }
    if headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.eq_ignore_ascii_case("cross-site"))
    {
        return false;
    }
    if let Some(raw_host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
        let Some((host_name, _)) = parse_host_parts(Some(raw_host)) else {
            return false;
        };
        let host_is_local_or_lan_ip = is_loopback_hostname(&host_name)
            || normalize_ip_addr(&host_name).is_some_and(is_rfc1918_or_loopback_ip);
        if !host_is_local_or_lan_ip {
            return false;
        }
        if let Some(raw_origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok())
            && !raw_origin.is_empty()
        {
            let origin_matches = url::Url::parse(raw_origin)
                .ok()
                .and_then(|u| u.host_str().map(|h| h.trim_matches(['[', ']']).to_ascii_lowercase()))
                .is_some_and(|oh| oh == host_name);
            if !origin_matches {
                return false;
            }
        }
    } else if headers.contains_key(header::ORIGIN) {
        return false;
    }
    true
}

/// 提取真实客户端 IP：仅当物理连接来自本机回环（受信任本地隧道/反代如 cloudflared）时才采信转发头，
/// 彻底阻断 `0.0.0.0:8787` 上外部攻击者伪造 `CF-Connecting-IP` / `X-Forwarded-For` 穿透门禁或防爆破锁。
pub fn extract_client_ip(remote_addr: Option<SocketAddr>, headers: &HeaderMap) -> Option<String> {
    let trust_forwarded = remote_addr.is_none_or(|sa| is_loopback_ip(sa.ip()));
    if trust_forwarded {
        if let Some(cf) = headers.get("cf-connecting-ip").and_then(|v| v.to_str().ok()) {
            let t = cf.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
        if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok())
            && let Some(first) = xff.split(',').next()
        {
            let t = first.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
        if let Some(xri) = headers.get("x-real-ip").and_then(|v| v.to_str().ok()) {
            let t = xri.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    remote_addr.map(|sa| match sa.ip() {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(|v4| v4.to_string())
            .unwrap_or_else(|| v6.to_string()),
        IpAddr::V4(v4) => v4.to_string(),
    })
}

fn parse_host_parts(raw_host: Option<&str>) -> Option<(String, String)> {
    let trimmed = raw_host?.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | '@')) {
        return None;
    }
    if let Some(after_open) = trimmed.strip_prefix('[') {
        let close = after_open.find(']')?;
        let hostname = after_open[..close].to_ascii_lowercase();
        let rest = &after_open[close + 1..];
        if rest.is_empty() {
            return Some((hostname, String::new()));
        }
        let port = rest.strip_prefix(':')?;
        if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        return Some((hostname, port.to_string()));
    }
    if let Some((h, p)) = trimmed.split_once(':') {
        if h.is_empty() || p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        return Some((h.to_ascii_lowercase(), p.to_string()));
    }
    Some((trimmed.to_ascii_lowercase(), String::new()))
}

fn is_loopback_hostname(host: &str) -> bool {
    if host == "localhost" || host == "::1" {
        return true;
    }
    host.parse::<Ipv4Addr>().is_ok_and(|v4| v4.is_loopback())
}

fn parse_hostname_from_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let with_scheme = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = url::Url::parse(&with_scheme).ok()?;
    parsed.host_str().map(|h| h.trim_matches(['[', ']']).to_ascii_lowercase())
}

fn required_google_ua(pathname: &str) -> Option<&'static str> {
    if pathname == "/mcp"
        || pathname == "/.well-known/oauth-protected-resource"
        || pathname.starts_with("/.well-known/oauth-protected-resource/")
        || pathname == "/.well-known/oauth-authorization-server"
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

pub struct IngressGuard {
    google_cidr: Arc<GoogleCidrMatcher>,
    probe_secret: String,
    blocked_count: AtomicU64,
    dynamic_public_urls: RwLock<Vec<String>>,
    brute: Mutex<BruteLockState>,
}

impl IngressGuard {
    pub fn new(google_cidr: Arc<GoogleCidrMatcher>) -> Self {
        Self {
            google_cidr,
            probe_secret: random_token_b64url("nxprobe_"),
            blocked_count: AtomicU64::new(0),
            dynamic_public_urls: RwLock::new(Vec::new()),
            brute: Mutex::new(BruteLockState {
                hits: HashMap::new(),
                locked_until: HashMap::new(),
            }),
        }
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

        let client_ip = extract_client_ip(remote_addr, headers);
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

        if ingress_mode == IngressMode::Any {
            return None;
        }

        if is_icon_path(pathname) {
            return Some(stealth_404_response());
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
    pub fn enforce_pairing_lock(
        &self,
        remote_addr: Option<SocketAddr>,
        headers: &HeaderMap,
        pathname: &str,
        is_pairing_open: bool,
        logs: &LogStore,
    ) -> Option<Response> {
        if !is_public_request(remote_addr, headers) {
            return None;
        }
        if pathname != "/oauth/register" && pathname != "/oauth/authorize" {
            return None;
        }
        if is_pairing_open {
            return None;
        }
        logs.debug("pairing.block", &[("path", json!(pathname))]);
        Some(stealth_404_response())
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
        let client_ip = extract_client_ip(remote_addr, headers).unwrap_or_else(|| "unknown".to_string());
        let now = now_ms();
        let raw_auth = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());

        if !static_token.is_empty() && raw_auth.is_some_and(|s| !s.trim().is_empty()) && self.is_ip_locked(&client_ip, now) {
            logs.warn("auth.brute_lock", &[("status", json!(429)), ("ip", json!(client_ip))]);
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

    fn is_ip_locked(&self, ip: &str, now: u64) -> bool {
        let Ok(mut guard) = self.brute.lock() else {
            return false;
        };
        if let Some(&until) = guard.locked_until.get(ip) {
            if now < until {
                return true;
            }
            guard.locked_until.remove(ip);
        }
        false
    }

    fn record_invalid_token(&self, ip: &str, now: u64) -> bool {
        let Ok(mut guard) = self.brute.lock() else {
            return false;
        };
        let cutoff = now.saturating_sub(INVALID_TOKEN_WINDOW_MS);
        if guard.hits.len() >= MAX_TRACKED_AUTH_IPS {
            guard.hits.retain(|_, v| v.last().is_some_and(|&ts| ts > cutoff));
        }
        let hits = guard.hits.entry(ip.to_string()).or_default();
        hits.retain(|&ts| ts > cutoff);
        hits.push(now);
        if hits.len() > INVALID_TOKEN_LIMIT {
            if guard.locked_until.len() >= MAX_TRACKED_AUTH_IPS {
                guard.locked_until.retain(|_, &mut u| u > now);
            }
            guard.locked_until.insert(ip.to_string(), now + INVALID_TOKEN_LOCK_MS);
            return true;
        }
        false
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn google_cidr_matches_ipv4_ipv6_and_mapped_ipv4() {
        let dir = std::env::temp_dir().join(format!("nexus-cidr-test-{}", std::process::id()));
        let matcher = GoogleCidrMatcher::new(dir.join("goog.json"), Some("off".into()));
        assert!(matcher.matches(Some("108.177.12.34")));
        assert!(matcher.matches(Some("192.178.6.10")));
        assert!(matcher.matches(Some("::ffff:192.178.6.10")));
        assert!(matcher.matches(Some("2001:4860:4860::8888")));
        assert!(!matcher.matches(Some("1.1.1.1")));
    }
}
