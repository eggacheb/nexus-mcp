use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::http::{HeaderMap, header};
use serde_json::Value;

use crate::config::write_private_file_atomic;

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

const MIN_IPV4_CIDR_PREFIX: u32 = 8;
const MIN_IPV6_CIDR_PREFIX: u32 = 16;

fn parse_cidr_rule(cidr: &str) -> Option<Result<Ipv4Rule, Ipv6Rule>> {
    let (addr_str, prefix_str) = cidr.trim().split_once('/')?;
    let prefix: u32 = prefix_str.trim().parse().ok()?;
    match normalize_ip_addr(addr_str)? {
        IpAddr::V4(v4) => {
            if !(MIN_IPV4_CIDR_PREFIX..=32).contains(&prefix) {
                return None;
            }
            let bits = u32::from(v4);
            let mask = !0u32 << (32 - prefix);
            Some(Ok(Ipv4Rule {
                network: bits & mask,
                mask,
            }))
        }
        IpAddr::V6(v6) => {
            if !(MIN_IPV6_CIDR_PREFIX..=128).contains(&prefix) {
                return None;
            }
            let bits = u128::from(v6);
            let mask = !0u128 << (128 - prefix);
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
    for sfs_val in headers.get_all("sec-fetch-site") {
        let Ok(s) = sfs_val.to_str() else {
            return false;
        };
        if s.trim().eq_ignore_ascii_case("cross-site") {
            return false;
        }
    }
    let Some(raw_host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Some((host_name, host_port)) = parse_host_parts(Some(raw_host)) else {
        return false;
    };
    let host_is_local_or_lan_ip = is_loopback_hostname(&host_name)
        || normalize_ip_addr(&host_name).is_some_and(is_rfc1918_or_loopback_ip);
    if !host_is_local_or_lan_ip {
        return false;
    }
    let req_port = if host_port.is_empty() {
        "80"
    } else {
        host_port.as_str()
    };
    for origin_val in headers.get_all(header::ORIGIN) {
        let Ok(raw_origin) = origin_val.to_str() else {
            return false;
        };
        let trimmed_origin = raw_origin.trim();
        if trimmed_origin.is_empty() || trimmed_origin.eq_ignore_ascii_case("null") {
            return false;
        }
        let Ok(parsed) = url::Url::parse(trimmed_origin) else {
            return false;
        };
        if parsed.scheme() != "http" {
            return false;
        }
        let Some(orig_host) = parsed.host_str() else {
            return false;
        };
        let orig_clean = orig_host.trim_matches(['[', ']']).to_ascii_lowercase();
        let orig_port = parsed
            .port()
            .map(|p| p.to_string())
            .unwrap_or_else(|| "80".to_string());
        if orig_clean != host_name || orig_port != req_port {
            return false;
        }
    }
    true
}

fn parse_header_ip(raw: &str) -> Option<IpAddr> {
    let parsed = IpAddr::from_str(raw.trim()).ok()?;
    Some(match parsed {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
    })
}

pub fn validate_trusted_proxy_entry(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("trustedProxies 项不能为空".to_string());
    }
    if parse_trusted_proxy_rule(trimmed).is_none() {
        return Err(format!(
            "trustedProxies 项非法（需为合法 IP 或 CIDR，例如 172.16.0.0/12 或 127.0.0.1）：{trimmed}"
        ));
    }
    Ok(trimmed.to_string())
}

fn parse_trusted_proxy_rule(raw: &str) -> Option<Result<Ipv4Rule, Ipv6Rule>> {
    let trimmed = raw.trim();
    if trimmed.contains('/') {
        return parse_cidr_rule(trimmed);
    }
    match normalize_ip_addr(trimmed)? {
        IpAddr::V4(v4) => Some(Ok(Ipv4Rule {
            network: u32::from(v4),
            mask: !0u32,
        })),
        IpAddr::V6(v6) => Some(Err(Ipv6Rule {
            network: u128::from(v6),
            mask: !0u128,
        })),
    }
}

/// 可信反向代理 IP / CIDR 匹配器（如 Docker 网桥 `172.16.0.0/12` 或宿主机 Nginx 所在私网段）。
#[derive(Debug, Clone, Default)]
pub struct TrustedProxyMatcher {
    rules: ParsedRuleSet,
}

impl TrustedProxyMatcher {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn new(entries: &[String]) -> Result<Self, String> {
        let mut rules = ParsedRuleSet::default();
        for entry in entries {
            let clean = entry.trim();
            if clean.is_empty() {
                continue;
            }
            match parse_trusted_proxy_rule(clean) {
                Some(Ok(r4)) => rules.v4.push(r4),
                Some(Err(r6)) => rules.v6.push(r6),
                None => {
                    return Err(format!(
                        "trustedProxies 项非法（需为合法 IP 或 CIDR，例如 172.16.0.0/12）：{clean}"
                    ));
                }
            }
        }
        Ok(Self { rules })
    }

    pub fn is_empty(&self) -> bool {
        self.rules.v4.is_empty() && self.rules.v6.is_empty()
    }

    pub fn matches_ip(&self, ip: IpAddr) -> bool {
        if self.is_empty() {
            return false;
        }
        let norm = match ip {
            IpAddr::V4(v4) => IpAddr::V4(v4),
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
        };
        match norm {
            IpAddr::V4(v4) => {
                let bits = u32::from(v4);
                self.rules.v4.iter().any(|r| (bits & r.mask) == r.network)
            }
            IpAddr::V6(v6) => {
                let bits = u128::from(v6);
                self.rules.v6.iter().any(|r| (bits & r.mask) == r.network)
            }
        }
    }
}

fn trust_cloudflare_headers() -> bool {
    std::env::var("NEXUS_TRUST_CLOUDFLARE")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true"))
}

/// 提取真实客户端 IP：仅当物理连接来自本机回环或显式配置的可信反向代理网段（如 Docker 网桥）时才采信转发头，
/// 彻底阻断公网直连攻击者伪造 `CF-Connecting-IP` / `X-Forwarded-For` 穿透门禁或防爆破锁。
/// 默认不凭 `CF-Ray` 采信 `CF-Connecting-IP`（仅在显式配置 `NEXUS_TRUST_CLOUDFLARE=1|true` 时启用）。
pub fn extract_client_ip_with_trusted(
    remote_addr: Option<SocketAddr>,
    headers: &HeaderMap,
    trusted_proxies: Option<&TrustedProxyMatcher>,
) -> Option<String> {
    extract_client_ip_with_trusted_and_cf(
        remote_addr,
        headers,
        trusted_proxies,
        trust_cloudflare_headers(),
    )
}

/// 提取真实客户端 IP（允许显式控制是否采信 Cloudflare 转发头，便于单测验证与无竞态调用）。
pub fn extract_client_ip_with_trusted_and_cf(
    remote_addr: Option<SocketAddr>,
    headers: &HeaderMap,
    trusted_proxies: Option<&TrustedProxyMatcher>,
    trust_cloudflare: bool,
) -> Option<String> {
    let is_trusted_hop = |ip: IpAddr| -> bool {
        is_loopback_ip(ip) || trusted_proxies.is_some_and(|tp| tp.matches_ip(ip))
    };
    let trust_forwarded = remote_addr.is_none_or(|sa| is_trusted_hop(sa.ip()));
    if trust_forwarded {
        if trust_cloudflare {
            let has_cf_ray = headers
                .get("cf-ray")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|s| !s.trim().is_empty());
            if has_cf_ray
                && let Some(cf) = headers.get("cf-connecting-ip").and_then(|v| v.to_str().ok())
                && let Some(ip) = parse_header_ip(cf)
            {
                return Some(ip.to_string());
            }
        }
        let mut xff_last_valid: Option<IpAddr> = None;
        let mut xff_rightmost_untrusted: Option<IpAddr> = None;
        for val in headers.get_all("x-forwarded-for") {
            if let Ok(xff) = val.to_str() {
                for part in xff.split(',') {
                    if let Some(ip) = parse_header_ip(part) {
                        xff_last_valid = Some(ip);
                        if !is_trusted_hop(ip) {
                            xff_rightmost_untrusted = Some(ip);
                        }
                    }
                }
            }
        }
        if let Some(ip) = xff_rightmost_untrusted.or(xff_last_valid) {
            return Some(ip.to_string());
        }
        if let Some(xri) = headers.get("x-real-ip").and_then(|v| v.to_str().ok())
            && let Some(ip) = parse_header_ip(xri)
        {
            return Some(ip.to_string());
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

/// 提取真实客户端 IP（默认仅信任本机回环反向代理）。
pub fn extract_client_ip(remote_addr: Option<SocketAddr>, headers: &HeaderMap) -> Option<String> {
    extract_client_ip_with_trusted(remote_addr, headers, None)
}

pub(super) fn parse_host_parts(raw_host: Option<&str>) -> Option<(String, String)> {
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

pub(super) fn is_loopback_hostname(host: &str) -> bool {
    if host == "localhost" || host == "::1" {
        return true;
    }
    host.parse::<Ipv4Addr>().is_ok_and(|v4| v4.is_loopback())
}

pub(super) fn parse_hostname_from_url(raw: &str) -> Option<String> {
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
