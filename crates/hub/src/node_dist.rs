//! 客户端节点与桌面/无头全品类智能分发、随机密钥防爬虫签名与局域网 UDP 自动发现应答器（`node_dist`）：
//!
//! 1. `GET /node/install.ps1`：Windows PowerShell 一行全自动拉取、SHA-256 校验、配对并注册无黑框开机自启（缺失时自动回退 GitHub Releases）；
//! 2. `GET /node/install.sh`：macOS / Linux 一行全自动拉取、配对并注册 LaunchAgents / systemd 用户守护服务（缺失时自动回退 GitHub Releases）；
//! 3. `GET /node/bin`：主控自托管分发 `nexus-node` 原生二进制（支持同构直出、`<data_dir>/node-dist/` 与 `NEXUS_DIST_DIR`）；
//! 4. `GET /node/pkg?name=<artifact_or_platform>`：托管完整桌面/无头安装包流式分发（带严格白名单防路径穿越）；
//! 5. `GET /node/manifest` / `GET /api/dist/manifest`：智能能力协商清单，附带 HMAC-SHA256 短效签名票据供客户端/脚本优雅双源决策；
//! 6. 可选 `&enc=1` 流式密钥流加密混淆（基于 HMAC-SHA256 CTR 密钥流，零额外依赖，响应头携带 `X-Nexus-Enc` / `X-Nexus-Nonce` / `X-Nexus-Sha256`）；
//! 7. UDP `:8789` 局域网广播发现应答：让局域网电脑双击 `nexus-node` 即可零输入自动找到主控并发起敲门。
//!
//! 安全边界：公网访问必须携带有效未过期的 `?code=nxp1_...` 配对码 或 `?ticket=<exp>.<hmac>` 短效签名票据，
//! 否则一律返回零指纹隐身 404！

use std::collections::HashMap;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::Response;
use bytes::Bytes;
use futures_util::stream;
use rand::RngCore;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::SeekFrom;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tokio_util::io::ReaderStream;

use crate::auth::hmac_sha256;
use crate::config::VERSION;
use crate::ingress::{is_lan_direct_request, is_rfc1918_or_loopback_ip};
use crate::node_hub::NodeHub;
use crate::oauth::{safe_equal, stealth_404_response};

pub const DISCOVERY_PORT: u16 = 8789;
pub const GITHUB_REPO: &str = "eggacheb/nexus-mcp";
pub const DEFAULT_TICKET_TTL_SECS: u64 = 900;
pub const TICKET_BUCKET_SECS: u64 = 900;
const DEFAULT_IMMUTABLE_CACHE_CONTROL: &str = "public, max-age=86400, s-maxage=604800, immutable";
const DEFAULT_CDN_CACHE_CONTROL: &str = "public, max-age=604800, immutable";
const DISCOVERY_REQ_MAGIC: &[u8] = b"NEXUS_NODE_DISCOVER_V1";
const DISCOVERY_RES_MAGIC: &str = "NEXUS_HUB_HERE_V1";
const DIST_TICKET_DOMAIN: &str = "nexus-dist-v1:";
const DIST_SECRET_FILENAME: &str = "dist-secret.key";
const MAX_CONCURRENT_DIST_STREAMS: usize = 4;
const FAIL_WINDOW_SECS: u64 = 60;
const FAIL_MAX_PER_WINDOW: u32 = 12;

static ACTIVE_DIST_STREAMS: AtomicUsize = AtomicUsize::new(0);

struct DistStreamGuard;

impl Drop for DistStreamGuard {
    fn drop(&mut self) {
        ACTIVE_DIST_STREAMS.fetch_sub(1, Ordering::AcqRel);
    }
}

fn try_acquire_dist_stream_slot() -> Option<DistStreamGuard> {
    let res = ACTIVE_DIST_STREAMS.try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
        if cur >= MAX_CONCURRENT_DIST_STREAMS {
            None
        } else {
            Some(cur + 1)
        }
    });
    res.ok().map(|_| DistStreamGuard)
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn secret_cache() -> &'static Mutex<HashMap<PathBuf, String>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, String>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn fail_tracker() -> &'static Mutex<HashMap<String, (u64, u32)>> {
    static TRACKER: OnceLock<Mutex<HashMap<String, (u64, u32)>>> = OnceLock::new();
    TRACKER.get_or_init(|| Mutex::new(HashMap::new()))
}

fn hash_cache() -> &'static Mutex<HashMap<PathBuf, (u64, u64, String)>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (u64, u64, String)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn record_dist_auth_failure(ip_key: &str) -> bool {
    let now = now_unix_secs();
    let Ok(mut map) = fail_tracker().lock() else {
        return false;
    };
    if map.len() > 1024 {
        map.retain(|_, (start, _)| now.saturating_sub(*start) < FAIL_WINDOW_SECS);
    }
    let entry = map.entry(ip_key.to_string()).or_insert((now, 0));
    if now.saturating_sub(entry.0) >= FAIL_WINDOW_SECS {
        *entry = (now, 1);
        false
    } else {
        entry.1 = entry.1.saturating_add(1);
        entry.1 > FAIL_MAX_PER_WINDOW
    }
}

/// 解析客户端分发目录：优先环境变量 `NEXUS_DIST_DIR`，否则 `<data_dir>/node-dist`。
pub fn resolve_dist_dir(data_dir: &Path) -> PathBuf {
    if let Ok(raw) = std::env::var("NEXUS_DIST_DIR") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    data_dir.join("node-dist")
}

/// 加载或首次自动生成部署级高熵随机分发密钥：
/// 1. 优先环境变量 `NEXUS_DIST_SECRET`（非空时直接采用）；
/// 2. 否则读取并缓存 `<data_dir>/dist-secret.key`；
/// 3. 文件不存在时使用 CSPRNG 生成 32 字节（64 hex）随机密钥，原子写入且 Unix 权限 `0600`。
pub fn load_or_init_dist_secret(data_dir: &Path) -> String {
    if let Ok(env_secret) = std::env::var("NEXUS_DIST_SECRET") {
        let trimmed = env_secret.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }

    let key_path = data_dir.join(DIST_SECRET_FILENAME);
    if let Ok(guard) = secret_cache().lock()
        && let Some(cached) = guard.get(&key_path)
    {
        return cached.clone();
    }

    if let Ok(existing) = std::fs::read_to_string(&key_path) {
        let trimmed = existing.trim();
        if trimmed.len() >= 32 {
            let val = trimmed.to_string();
            if let Ok(mut guard) = secret_cache().lock() {
                guard.insert(key_path, val.clone());
            }
            return val;
        }
    }

    let mut raw = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    let generated = bytes_to_hex(&raw);

    let persisted = persist_secret_atomic(&key_path, &generated).unwrap_or_else(|_| {
        std::fs::read_to_string(&key_path)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| s.len() >= 32)
            .unwrap_or_else(|| generated.clone())
    });

    if let Ok(mut guard) = secret_cache().lock() {
        guard.insert(key_path, persisted.clone());
    }
    persisted
}

fn persist_secret_atomic(key_path: &Path, secret_hex: &str) -> std::io::Result<String> {
    if let Some(parent) = key_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp_path = key_path.with_file_name(format!(
        "{DIST_SECRET_FILENAME}.tmp.{}",
        std::process::id()
    ));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    {
        let mut f = opts.open(&tmp_path)?;
        f.write_all(secret_hex.as_bytes())?;
        f.write_all(b"
")?;
        f.sync_all()?;
    }
    if key_path.exists() {
        let _ = std::fs::remove_file(&tmp_path);
        let existing = std::fs::read_to_string(key_path)?;
        let trimmed = existing.trim();
        if trimmed.len() >= 32 {
            return Ok(trimmed.to_string());
        }
    }
    std::fs::rename(&tmp_path, key_path)?;
    Ok(secret_hex.to_string())
}

/// 签发 HMAC-SHA256 短效防爬虫票据（格式：`<exp_unix>.<hmac_hex>`）。
pub fn sign_dist_ticket(secret: &str, target_key: &str, ttl_secs: u64) -> String {
    let exp = now_unix_secs().saturating_add(ttl_secs.max(1));
    let msg = format!("{DIST_TICKET_DOMAIN}{exp}:{target_key}");
    let mac = hmac_sha256(secret.as_bytes(), msg.as_bytes());
    format!("{exp}.{}", bytes_to_hex(&mac))
}

fn verify_dist_ticket_exact(secret: &str, target_key: &str, ticket: &str) -> bool {
    let mut parts = ticket.trim().split('.');
    let (Some(exp_str), Some(sig_hex), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    if sig_hex.len() != 64 || !sig_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let Ok(exp) = exp_str.parse::<u64>() else {
        return false;
    };
    if exp < now_unix_secs() {
        return false;
    }
    let msg = format!("{DIST_TICKET_DOMAIN}{exp}:{target_key}");
    let expected = bytes_to_hex(&hmac_sha256(secret.as_bytes(), msg.as_bytes()));
    safe_equal(&sig_hex.to_ascii_lowercase(), &expected)
}

/// 恒定时间校验票据：支持目标精确匹配 `target_key` 或通用会话通配票据 `"*"`。
pub fn verify_dist_ticket(secret: &str, target_key: &str, ticket: &str) -> bool {
    verify_dist_ticket_exact(secret, target_key, ticket)
        || verify_dist_ticket_exact(secret, "*", ticket)
}

/// 时间分桶 HMAC-SHA256 票据签发：同一 15 分钟时间窗内输出完全相同的 ticket，
/// 兼顾防爬虫短效性与 CDN 边缘缓存命中率（有效期保证在 15–30 分钟）。
pub fn sign_dist_ticket_bucketed(secret: &str, target_key: &str) -> String {
    let now = now_unix_secs();
    let bucket_exp = ((now / TICKET_BUCKET_SECS) + 2) * TICKET_BUCKET_SECS;
    let msg = format!("{DIST_TICKET_DOMAIN}{bucket_exp}:{target_key}");
    let mac = hmac_sha256(secret.as_bytes(), msg.as_bytes());
    format!("{bucket_exp}.{}", bytes_to_hex(&mac))
}

/// 解析内容寻址不可变下载路径 `/node/dl/<sha256_16>/<filename>`。
pub fn parse_dl_route(pathname: &str) -> Option<(&str, &str)> {
    let rest = pathname.strip_prefix("/node/dl/")?;
    let (hash16, filename) = rest.split_once('/')?;
    if hash16.len() != 16 || !hash16.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    if !is_safe_artifact_filename(filename) {
        return None;
    }
    Some((hash16, filename))
}

/// 解析 `If-None-Match` 请求头（兼容 `*`、逗号分隔列表及 `W/` 弱校验前缀）。
pub fn etag_matches(if_none_match: &str, current_etag: &str) -> bool {
    let cur = current_etag.trim().strip_prefix("W/").unwrap_or(current_etag.trim());
    for raw in if_none_match.split(',') {
        let cand = raw.trim();
        if cand == "*" {
            return true;
        }
        let clean = cand.strip_prefix("W/").unwrap_or(cand);
        if clean == cur {
            return true;
        }
    }
    false
}

/// 解析单段 HTTP `Range: bytes=...` 请求头：
/// - 返回 `None`：无有效单段字节范围，按 `200 OK` 全量返回；
/// - 返回 `Some(Err(()))`：语法合法但越界，返回 `416 Range Not Satisfiable`；
/// - 返回 `Some(Ok((start, end)))`：合法闭区间 `[start, end]`。
pub fn parse_byte_range(header_val: &str, total_len: u64) -> Option<Result<(u64, u64), ()>> {
    let spec = header_val.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    if total_len == 0 {
        return Some(Err(()));
    }
    let (start_s, end_s) = spec.split_once('-')?;
    let start_s = start_s.trim();
    let end_s = end_s.trim();
    if start_s.is_empty() && end_s.is_empty() {
        return None;
    }
    if start_s.is_empty() {
        let suffix = end_s.parse::<u64>().ok()?;
        if suffix == 0 {
            return Some(Err(()));
        }
        let len = suffix.min(total_len);
        return Some(Ok((total_len - len, total_len - 1)));
    }
    let start = start_s.parse::<u64>().ok()?;
    if start >= total_len {
        return Some(Err(()));
    }
    if end_s.is_empty() {
        return Some(Ok((start, total_len - 1)));
    }
    let end = end_s.parse::<u64>().ok()?;
    if end < start {
        return Some(Err(()));
    }
    Some(Ok((start, end.min(total_len - 1))))
}

fn is_public_cdn_pass_enabled() -> bool {
    std::env::var("NEXUS_DIST_PUBLIC_CDN_PASS")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

fn resolve_dl_cache_control() -> HeaderValue {
    if let Ok(raw) = std::env::var("NEXUS_DIST_CACHE_CONTROL") {
        let cleaned: String = raw.chars().filter(|&c| c != '\r' && c != '\n').collect();
        let trimmed = cleaned.trim();
        if !trimmed.is_empty() && let Ok(hv) = HeaderValue::from_str(trimmed) {
            return hv;
        }
    }
    HeaderValue::from_static(DEFAULT_IMMUTABLE_CACHE_CONTROL)
}

fn resolve_external_cdn_url_from_env(
    filename: &str,
    cdn_base_raw: Option<&str>,
    auth_key_raw: Option<&str>,
) -> Option<String> {
    let base = cdn_base_raw?.trim().trim_end_matches('/');
    if base.is_empty() {
        return None;
    }
    let parsed = url::Url::parse(base).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let enc_name = url::form_urlencoded::byte_serialize(filename.as_bytes()).collect::<String>();
    let full = format!("{base}/{enc_name}");
    if let Some(key) = auth_key_raw.map(str::trim).filter(|s| !s.is_empty()) {
        let exp = ((now_unix_secs() / TICKET_BUCKET_SECS) + 2) * TICKET_BUCKET_SECS;
        let path_part = url::Url::parse(&full).map(|u| u.path().to_string()).unwrap_or_else(|_| format!("/{enc_name}"));
        let sig_input = format!("{path_part}-{exp}-0-0-{key}");
        let sig = &bytes_to_hex(&hmac_sha256(key.as_bytes(), sig_input.as_bytes()))[..16];
        let sep = if full.contains('?') { '&' } else { '?' };
        return Some(format!("{full}{sep}exp={exp}&sig={sig}"));
    }
    Some(full)
}

pub fn resolve_external_cdn_url(filename: &str) -> Option<String> {
    let base = std::env::var("NEXUS_DIST_CDN_URL").ok();
    let key = std::env::var("NEXUS_DIST_CDN_AUTH_KEY").ok();
    resolve_external_cdn_url_from_env(filename, base.as_deref(), key.as_deref())
}

fn extract_dist_ticket<'a>(q_items: &'a [(String, String)], headers: &'a HeaderMap) -> Option<&'a str> {
    if let Some(t) = get_q(q_items, "ticket") {
        return Some(t);
    }
    headers
        .get("x-nexus-dist-ticket")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// 启动局域网 UDP 自动发现应答协程（最佳努力绑定 `0.0.0.0:8789`，端口占用时静默跳过不影响主服务）。
pub fn spawn_lan_discovery_responder(
    mcp_port: Arc<AtomicU16>,
    mut stop_rx: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        let Ok(sock) = UdpSocket::bind(("0.0.0.0", DISCOVERY_PORT)).await else {
            return;
        };
        let mut buf = [0u8; 512];
        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                recv = sock.recv_from(&mut buf) => {
                    let Ok((n, peer)) = recv else {
                        continue;
                    };
                    if !is_rfc1918_or_loopback_ip(peer.ip()) {
                        continue;
                    }
                    if &buf[..n] != DISCOVERY_REQ_MAGIC {
                        continue;
                    }
                    let port = mcp_port.load(Ordering::Relaxed);
                    if port == 0 {
                        continue;
                    }
                    let payload = serde_json::to_vec(&json!({
                        "magic": DISCOVERY_RES_MAGIC,
                        "port": port,
                        "version": VERSION,
                    }))
                    .unwrap_or_default();
                    let _ = sock.send_to(&payload, peer).await;
                }
            }
        }
    });
}

fn normalize_os_tag(raw: Option<&str>) -> &'static str {
    match raw.unwrap_or(std::env::consts::OS).trim().to_ascii_lowercase().as_str() {
        "windows" | "win32" | "win" => "windows",
        "macos" | "darwin" | "mac" | "osx" => "macos",
        "linux" => "linux",
        _ => std::env::consts::OS,
    }
}

fn normalize_arch_tag(raw: Option<&str>) -> &'static str {
    match raw.unwrap_or(std::env::consts::ARCH).trim().to_ascii_lowercase().as_str() {
        "x86_64" | "amd64" | "x64" => "x86_64",
        "aarch64" | "arm64" => "aarch64",
        _ => std::env::consts::ARCH,
    }
}

fn parse_query_map(query: Option<&str>) -> Vec<(String, String)> {
    let Some(q) = query else { return Vec::new(); };
    url::form_urlencoded::parse(q.as_bytes()).map(|(k, v)| (k.into_owned(), v.into_owned())).collect()
}

fn get_q<'a>(items: &'a [(String, String)], key: &str) -> Option<&'a str> {
    items.iter().find(|(k, _)| k == key).map(|(_, v)| v.trim()).filter(|s| !s.is_empty())
}

fn candidate_dist_dirs(data_dir: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![resolve_dist_dir(data_dir)];
    if let Ok(cur_exe) = std::env::current_exe() && let Some(exe_dir) = cur_exe.parent() {
        let sibling = exe_dir.join("node-dist");
        if sibling != dirs[0] { dirs.push(sibling); }
    }
    dirs
}

fn is_nonempty_regular_file(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_file() && m.len() > 0)
}

fn is_file_inside_dist_dirs(data_dir: &Path, path: &Path) -> bool {
    let Some(parent) = path.parent() else { return false; };
    candidate_dist_dirs(data_dir).iter().any(|d| d == parent)
}

fn resolve_exact_node_binary_path(data_dir: &Path, target_os: &str, target_arch: &str) -> Option<PathBuf> {
    let ext = if target_os == "windows" { ".exe" } else { "" };
    let dist_name = format!("nexus-node-{target_os}-{target_arch}{ext}");
    for dir in candidate_dist_dirs(data_dir) {
        let p = dir.join(&dist_name);
        if is_nonempty_regular_file(&p) { return Some(p); }
    }
    if target_os == std::env::consts::OS && target_arch == std::env::consts::ARCH {
        let data_node = data_dir.join(format!("nexus-node{ext}"));
        if is_nonempty_regular_file(&data_node) { return Some(data_node); }
        if let Ok(cur_exe) = std::env::current_exe() {
            if let Some(dir) = cur_exe.parent() {
                let sibling_node = dir.join(format!("nexus-node{ext}"));
                if is_nonempty_regular_file(&sibling_node) { return Some(sibling_node); }
            }
            if is_nonempty_regular_file(&cur_exe) { return Some(cur_exe); }
        }
    }
    None
}

fn resolve_node_binary_path(data_dir: &Path, target_os: &str, target_arch: &str) -> Option<PathBuf> {
    if let Some(exact) = resolve_exact_node_binary_path(data_dir, target_os, target_arch) {
        return Some(exact);
    }
    if target_os == "windows" && target_arch == "aarch64" {
        return resolve_exact_node_binary_path(data_dir, "windows", "x86_64");
    }
    None
}

fn is_safe_artifact_filename(name: &str) -> bool {
    if name.is_empty() || name.len() > 128 || name.starts_with('.') || name.contains("..") { return false; }
    name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn parse_node_bin_filename(filename: &str) -> Option<(&'static str, &'static str)> {
    let lower = filename.to_ascii_lowercase();
    let rest = lower.strip_prefix("nexus-node-")?;
    match rest.strip_suffix(".exe").unwrap_or(rest) {
        "windows-x86_64" => Some(("windows", "x86_64")),
        "windows-aarch64" => Some(("windows", "aarch64")),
        "macos-aarch64" => Some(("macos", "aarch64")),
        "macos-x86_64" => Some(("macos", "x86_64")),
        "linux-x86_64" => Some(("linux", "x86_64")),
        "linux-aarch64" => Some(("linux", "aarch64")),
        _ => None,
    }
}

fn classify_package_filename(filename: &str) -> Option<(&'static str, &'static str)> {
    let lower = filename.to_ascii_lowercase();
    if !is_safe_artifact_filename(filename) || lower.starts_with("nexus-node-") { return None; }
    if lower.starts_with("nexus-mcp-headless") || lower.starts_with("nexus-headless-") {
        if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
            if lower.contains("linux-x64") || lower.contains("linux-x86_64") { return Some(("linux-x86_64", "headless")); }
            if lower.contains("linux-arm64") || lower.contains("linux-aarch64") { return Some(("linux-aarch64", "headless")); }
        }
        return None;
    }
    if lower.starts_with("nexus-mcp") || lower.starts_with("nexus-desktop-") {
        if (lower.contains("setup") || lower.contains("windows-x86_64")) && lower.ends_with(".exe") {
            return Some(("windows-x86_64", "desktop-installer"));
        }
        if (lower.contains("win64") || lower.contains("windows-x86_64")) && lower.ends_with(".zip") {
            return Some(("windows-x86_64", "desktop-archive"));
        }
        if (lower.contains("darwin-arm64") || lower.contains("macos-aarch64")) && (lower.ends_with(".zip") || lower.ends_with(".dmg")) {
            return Some(("macos-aarch64", "desktop-archive"));
        }
        if (lower.contains("darwin-x64") || lower.contains("macos-x86_64")) && (lower.ends_with(".zip") || lower.ends_with(".dmg")) {
            return Some(("macos-x86_64", "desktop-archive"));
        }
        if (lower.contains("linux-x64") || lower.contains("linux-x86_64")) && (lower.ends_with(".tar.gz") || lower.ends_with(".tgz")) {
            return Some(("linux-x86_64", "desktop-archive"));
        }
        if (lower.contains("linux-arm64") || lower.contains("linux-aarch64")) && (lower.ends_with(".tar.gz") || lower.ends_with(".tgz")) {
            return Some(("linux-aarch64", "desktop-archive"));
        }
        if (lower.contains("linux-x64") || lower.contains("linux-x86_64")) && lower.ends_with(".appimage") {
            return Some(("linux-x86_64", "desktop-appimage"));
        }
    }
    None
}

fn resolve_package_path(data_dir: &Path, name_or_platform: &str, kind_filter: Option<&str>) -> Option<(PathBuf, String, &'static str, &'static str)> {
    let target = name_or_platform.trim();
    if target.is_empty() || target.contains('/') || target.contains('\\') || target.contains("..") { return None; }
    if is_safe_artifact_filename(target) && let Some((platform, kind)) = classify_package_filename(target) {
        for dir in candidate_dist_dirs(data_dir) {
            let candidate = dir.join(target);
            if is_nonempty_regular_file(&candidate) { return Some((candidate, target.to_string(), platform, kind)); }
        }
    }
    let norm_plat = match target.to_ascii_lowercase().as_str() {
        "windows-x64" | "win64" | "windows-x86_64" | "windows-arm64" | "windows-aarch64" => "windows-x86_64",
        "darwin-arm64" | "macos-arm64" | "macos-aarch64" => "macos-aarch64",
        "darwin-x64" | "macos-x64" | "macos-x86_64" => "macos-x86_64",
        "linux-x64" | "linux-x86_64" => "linux-x86_64",
        "linux-arm64" | "linux-aarch64" => "linux-aarch64",
        _ => return None,
    };
    let mut matches: Vec<(PathBuf, String, &'static str, &'static str)> = Vec::new();
    for dir in candidate_dist_dirs(data_dir) {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue; };
        for entry in entries.flatten() {
            let p = entry.path();
            if !is_nonempty_regular_file(&p) { continue; }
            let Some(fname) = p.file_name().and_then(|n| n.to_str()) else { continue; };
            if let Some((plat, kind)) = classify_package_filename(fname) {
                if plat != norm_plat { continue; }
                if let Some(kf) = kind_filter && !kind.eq_ignore_ascii_case(kf) { continue; }
                let fname = fname.to_string();
                matches.push((p, fname, plat, kind));
            }
        }
    }
    matches.sort_by(|a, b| a.1.cmp(&b.1));
    matches.into_iter().next()
}

async fn compute_file_sha256_cached(path: &Path) -> Result<(u64, String), String> {
    let meta = tokio::fs::metadata(path).await.map_err(|e| format!("读取安装包元数据失败: {e}"))?;
    let size = meta.len();
    let mtime_secs = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
    if let Ok(guard) = hash_cache().lock()
        && let Some((cs, cm, ch)) = guard.get(path)
        && *cs == size && *cm == mtime_secs
    {
        return Ok((size, ch.clone()));
    }
    let (actual_size, sha256) = compute_file_sha256(path).await?;
    if let Ok(mut guard) = hash_cache().lock() {
        if guard.len() > 256 { guard.clear(); }
        guard.insert(path.to_path_buf(), (actual_size, mtime_secs, sha256.clone()));
    }
    Ok((actual_size, sha256))
}

async fn compute_file_sha256(path: &Path) -> Result<(u64, String), String> {
    let mut f = tokio::fs::File::open(path).await.map_err(|e| format!("打开节点安装包失败: {e}"))?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).await.map_err(|e| format!("读取节点安装包失败: {e}"))?;
        if n == 0 { break; }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, bytes_to_hex(&hasher.finalize())))
}

const STANDARD_NODE_TARGETS: &[(&str, &str)] = &[
    ("windows", "x86_64"),
    ("windows", "aarch64"),
    ("macos", "aarch64"),
    ("macos", "x86_64"),
    ("linux", "x86_64"),
    ("linux", "aarch64"),
];

fn package_variant_fields(plat: &str, kind: &str) -> (&'static str, &'static str, &'static str) {
    let (os, arch) = match plat {
        "windows-x86_64" => ("windows", "x86_64"),
        "windows-aarch64" => ("windows", "aarch64"),
        "macos-aarch64" => ("macos", "aarch64"),
        "macos-x86_64" => ("macos", "x86_64"),
        "linux-x86_64" => ("linux", "x86_64"),
        "linux-aarch64" => ("linux", "aarch64"),
        _ => ("unknown", "unknown"),
    };
    let variant = match (os, kind) {
        ("windows", "desktop-installer") => "setup",
        ("windows", "desktop-archive") => "portable",
        (_, "headless") => "headless",
        _ => "desktop",
    };
    (os, arch, variant)
}

fn is_loopback_or_private_host(host: &str) -> bool {
    let h = host.trim().trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
    if h.is_empty() || h == "localhost" || h.ends_with(".localhost") || h == "::1" {
        return true;
    }
    if let Ok(ip) = h.parse::<std::net::IpAddr>() {
        return is_rfc1918_or_loopback_ip(ip);
    }
    false
}

fn sanitize_public_https_base_url(raw: Option<&str>) -> Option<String> {
    let clean = sanitize_hub_base_url(raw?)?;
    let parsed = url::Url::parse(&clean).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    let host = parsed.host_str()?;
    if is_loopback_or_private_host(host) {
        return None;
    }
    Some(clean)
}

fn sanitize_lan_base_url(raw: Option<&str>) -> Option<String> {
    let clean = sanitize_hub_base_url(raw?)?;
    let parsed = url::Url::parse(&clean).ok()?;
    let host = parsed.host_str()?;
    let h = host.trim().trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
    if h.is_empty() || h == "localhost" || h.ends_with(".localhost") || h == "127.0.0.1" || h == "::1" {
        return None;
    }
    Some(clean)
}

/// 构建托管产物能力清单（供 `GET /api/dist/manifest` 与 `GET /node/manifest` 共用）。
pub async fn build_dist_manifest_json(
    data_dir: &Path,
    disable_node_dist: bool,
    ticket_opt: Option<&str>,
    base_prefix: Option<&str>,
    os_filter: Option<&str>,
    arch_filter: Option<&str>,
) -> Value {
    build_dist_manifest_json_with_urls(
        data_dir, disable_node_dist, ticket_opt, base_prefix, os_filter, arch_filter, None, None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn build_dist_manifest_json_with_urls(
    data_dir: &Path,
    disable_node_dist: bool,
    ticket_opt: Option<&str>,
    base_prefix: Option<&str>,
    os_filter: Option<&str>,
    arch_filter: Option<&str>,
    lan_base_url: Option<&str>,
    public_base_url: Option<&str>,
) -> Value {
    let clean_lan = sanitize_lan_base_url(lan_base_url);
    let clean_public = sanitize_public_https_base_url(public_base_url);
    let clean_cdn_base = std::env::var("NEXUS_DIST_CDN_URL")
        .ok()
        .as_deref()
        .and_then(|v| sanitize_public_https_base_url(Some(v)));

    if disable_node_dist {
        let disabled_targets: Vec<Value> = STANDARD_NODE_TARGETS
            .iter()
            .map(|(os, arch)| {
                json!({
                    "os": os, "arch": arch, "available": false, "selfFallback": false,
                    "filename": Value::Null, "size": Value::Null, "sha256": Value::Null,
                    "downloadPath": Value::Null, "cdnUrl": Value::Null,
                })
            })
            .collect();
        return json!({
            "enabled": false, "hosted": false, "available": false,
            "version": VERSION, "githubRepo": GITHUB_REPO,
            "lanBaseUrl": clean_lan, "publicBaseUrl": clean_public, "cdnBaseUrl": clean_cdn_base,
            "nodeTargets": disabled_targets, "packages": [],
        });
    }

    let prefix = base_prefix.map(|s| s.trim_end_matches('/')).filter(|s| !s.is_empty()).unwrap_or("");
    let dist_secret = ticket_opt.map(|_| load_or_init_dist_secret(data_dir));
    let scoped_ticket_qs = |target_key: &str| -> String {
        if let Some(ref sec) = dist_secret {
            let tok = sign_dist_ticket_bucketed(sec, target_key);
            format!("&ticket={}", url::form_urlencoded::byte_serialize(tok.as_bytes()).collect::<String>())
        } else {
            String::new()
        }
    };

    let mut seen_pkgs: HashMap<String, (PathBuf, &'static str, &'static str)> = HashMap::new();
    for dir in candidate_dist_dirs(data_dir) {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue; };
        for entry in entries.flatten() {
            let p = entry.path();
            if !is_nonempty_regular_file(&p) { continue; }
            let Some(fname) = p.file_name().and_then(|n| n.to_str()) else { continue; };
            if parse_node_bin_filename(fname).is_none()
                && let Some((plat, kind)) = classify_package_filename(fname)
            {
                seen_pkgs.entry(fname.to_string()).or_insert((p, plat, kind));
            }
        }
    }

    let mut node_targets = Vec::with_capacity(STANDARD_NODE_TARGETS.len());
    for (os, arch) in STANDARD_NODE_TARGETS {
        let resolved = resolve_node_binary_path(data_dir, os, arch).filter(|p| is_nonempty_regular_file(p));
        if let Some(path) = resolved
            && let Ok((size, sha256)) = compute_file_sha256_cached(&path).await
            && size > 0
        {
            let inside_dist = is_file_inside_dist_dirs(data_dir, &path);
            let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
            let hash16 = &sha256[..sha256.len().min(16)];
            let enc_name = url::form_urlencoded::byte_serialize(fname.as_bytes()).collect::<String>();
            let cdn_url = if inside_dist { resolve_external_cdn_url(&fname) } else { None };
            let dl_path = if let Some(u) = cdn_url.as_deref() {
                u.to_string()
            } else if inside_dist {
                let tqs = scoped_ticket_qs(&format!("node/dl:{fname}"));
                if tqs.is_empty() { format!("{prefix}/node/dl/{hash16}/{enc_name}") }
                else { format!("{prefix}/node/dl/{hash16}/{enc_name}?{}", tqs.trim_start_matches('&')) }
            } else {
                let tqs = scoped_ticket_qs(&format!("node/bin:{os}-{arch}"));
                format!("{prefix}/node/bin?os={os}&arch={arch}{tqs}")
            };
            node_targets.push(json!({
                "os": os, "arch": arch, "available": true, "selfFallback": !inside_dist,
                "filename": fname, "size": size, "sha256": sha256,
                "downloadPath": dl_path, "cdnUrl": cdn_url,
            }));
        } else {
            node_targets.push(json!({
                "os": os, "arch": arch, "available": false, "selfFallback": false,
                "filename": Value::Null, "size": Value::Null, "sha256": Value::Null,
                "downloadPath": Value::Null, "cdnUrl": Value::Null,
            }));
        }
    }

    let mut pkg_list: Vec<(String, PathBuf, &'static str, &'static str)> = seen_pkgs
        .into_iter().map(|(k, (p, plat, kind))| (k, p, plat, kind)).collect();
    pkg_list.sort_by(|a, b| a.0.cmp(&b.0));
    let mut packages = Vec::new();
    for (fname, path, plat, kind) in &pkg_list {
        let Ok((size, sha256)) = compute_file_sha256_cached(path).await else { continue; };
        if size == 0 { continue; }
        let hash16 = &sha256[..sha256.len().min(16)];
        let enc_name = url::form_urlencoded::byte_serialize(fname.as_bytes()).collect::<String>();
        let cdn_url = resolve_external_cdn_url(fname);
        let dl_path = if let Some(u) = cdn_url.as_deref() {
            u.to_string()
        } else {
            let tqs = scoped_ticket_qs(&format!("node/dl:{fname}"));
            if tqs.is_empty() { format!("{prefix}/node/dl/{hash16}/{enc_name}") }
            else { format!("{prefix}/node/dl/{hash16}/{enc_name}?{}", tqs.trim_start_matches('&')) }
        };
        let (os, arch, variant) = package_variant_fields(plat, kind);
        packages.push(json!({
            "platform": plat, "kind": kind, "os": os, "arch": arch, "variant": variant,
            "filename": fname, "size": size, "sha256": sha256,
            "downloadPath": dl_path, "cdnUrl": cdn_url,
        }));
    }

    let any_node_available = node_targets.iter().any(|t| t.get("available").and_then(Value::as_bool) == Some(true));
    let hosted = any_node_available || !packages.is_empty();
    let available = if os_filter.is_some() || arch_filter.is_some() {
        let target_os = normalize_os_tag(os_filter);
        let target_arch = normalize_arch_tag(arch_filter);
        let target_plat = format!("{target_os}-{target_arch}");
        let has_node = resolve_node_binary_path(data_dir, target_os, target_arch).is_some_and(|p| is_nonempty_regular_file(&p));
        let has_pkg = pkg_list.iter().any(|(_, _, p, _)| *p == target_plat.as_str());
        has_node || has_pkg
    } else {
        hosted
    };

    json!({
        "enabled": true, "hosted": hosted, "available": available,
        "version": VERSION, "githubRepo": GITHUB_REPO,
        "lanBaseUrl": clean_lan, "publicBaseUrl": clean_public, "cdnBaseUrl": clean_cdn_base,
        "nodeTargets": node_targets, "packages": packages,
    })
}


fn text_response(status: StatusCode, content_type: &'static str, body: String) -> Response {
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = status;
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn json_response(status: StatusCode, val: &Value) -> Response {
    let body = serde_json::to_string(val).unwrap_or_else(|_| "{}".to_string());
    let mut resp = text_response(status, "application/json; charset=utf-8", body);
    resp.headers_mut().insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    resp.headers_mut().insert(HeaderName::from_static("x-robots-tag"), HeaderValue::from_static("noindex, nofollow"));
    resp
}

/// 严格清洗并规范化将嵌入安装脚本的 `hub_base_url`。
pub fn sanitize_hub_base_url(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") { return None; }
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.query().is_some() || parsed.fragment().is_some() {
        return None;
    }
    let host = parsed.host_str()?;
    if host.is_empty() || !host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '[' | ']' | '-')) {
        return None;
    }
    let raw_path = parsed.path().trim_end_matches('/');
    let clean_path = raw_path.strip_suffix("/mcp").unwrap_or(raw_path).trim_end_matches('/');
    if !clean_path.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-')) {
        return None;
    }
    let authority = match parsed.port() { Some(p) => format!("{host}:{p}"), None => host.to_string() };
    Some(format!("{}://{}{}", parsed.scheme(), authority, clean_path))
}

fn escape_ps_single_quoted(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 8);
    for ch in raw.chars() {
        if matches!(ch, '\'' | '‘' | '’' | '‚' | '‛') {
            out.push(ch); out.push(ch);
        } else { out.push(ch); }
    }
    out
}

pub fn build_powershell_install_script(hub_base_url: &str, code: Option<&str>) -> String {
    build_powershell_install_script_with_ticket(hub_base_url, code, None)
}

pub fn build_powershell_install_script_with_ticket(
    hub_base_url: &str,
    code: Option<&str>,
    ticket: Option<&str>,
) -> String {
    let clean_hub = sanitize_hub_base_url(hub_base_url)
        .unwrap_or_else(|| "http://127.0.0.1:8787".to_string());
    let safe_hub = escape_ps_single_quoted(&clean_hub);
    let mut auth_qs = String::new();
    if let Some(t) = ticket {
        auth_qs.push_str(&format!(
            "&ticket={}",
            url::form_urlencoded::byte_serialize(t.as_bytes()).collect::<String>()
        ));
    } else if let Some(c) = code {
        auth_qs.push_str(&format!(
            "&code={}",
            url::form_urlencoded::byte_serialize(c.as_bytes()).collect::<String>()
        ));
    }
    let safe_auth_qs = escape_ps_single_quoted(&auth_qs);
    let run_args = match code {
        Some(c) => {
            let safe_c = escape_ps_single_quoted(c);
            format!("@('--install', '--server', '{safe_hub}', '--pair', '{safe_c}')")
        }
        None => format!("@('--install', '--knock', '{safe_hub}')"),
    };

    format!(
        r#"$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
try {{
  [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
}} catch {{}}
$isArm64 = ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') -or ($env:PROCESSOR_ARCHITEW6432 -eq 'ARM64')
$arch = if ($isArm64) {{ 'aarch64' }} else {{ 'x86_64' }}
$dir = Join-Path $env:LOCALAPPDATA 'nexus-mcp-node'
New-Item -ItemType Directory -Force -Path $dir | Out-Null
$tmp = Join-Path $dir ("nexus-node.download." + $PID + ".exe")
$exe = Join-Path $dir 'nexus-node.exe'
$binUrl = '{safe_hub}/node/bin?os=windows&arch=' + $arch + '{safe_auth_qs}'

Write-Host '[1/3] 正在从主控拉取纯 Rust 节点客户端…' -ForegroundColor Cyan
$fromServer = $false
$expectedSha = ''
try {{
  $resp = Invoke-WebRequest -Uri $binUrl -OutFile $tmp -PassThru -UseBasicParsing
  $expectedSha = $resp.Headers['X-Nexus-Sha256']
  if ($expectedSha -is [array]) {{ $expectedSha = $expectedSha[0] }}
  $fromServer = $true
}} catch {{
  Remove-Item -Force $tmp -ErrorAction SilentlyContinue
  $sc = if ($_.Exception.Response -and $_.Exception.Response.StatusCode) {{ [int]$_.Exception.Response.StatusCode }} else {{ 0 }}
  if ($sc -ne 404) {{ throw }}
  Write-Host '主控未托管该架构客户端，自动回退至 GitHub Releases…' -ForegroundColor Yellow
}}
if (-not $fromServer) {{
  $repo = '{GITHUB_REPO}'
  $latest = Invoke-WebRequest -Uri "https://github.com/$repo/releases/latest" -MaximumRedirection 5 -UseBasicParsing
  $latestUri = if ($latest.BaseResponse.ResponseUri) {{ $latest.BaseResponse.ResponseUri.AbsoluteUri }} else {{ $latest.BaseResponse.RequestMessage.RequestUri.AbsoluteUri }}
  if ($latestUri -match '/releases/tag/([^/?#]+)') {{ $tag = $matches[1] }} else {{ throw '无法解析 GitHub Releases 最新版本' }}
  $ver = $tag -replace '^v', ''
  $zipName = "nexus-mcp-$ver-win64.zip"
  $sumName = 'SHA256SUMS-win64.txt'
  $ghBase = "https://github.com/$repo/releases/download/$tag"
  $zipTmp = Join-Path $dir ("nexus-mcp." + $PID + ".zip")
  $sumTmp = Join-Path $dir ("SHA256SUMS." + $PID + ".txt")
  $extDir = Join-Path $dir ("extract." + $PID)
  try {{
    Invoke-WebRequest -Uri "$ghBase/$zipName" -OutFile $zipTmp -UseBasicParsing
    Invoke-WebRequest -Uri "$ghBase/$sumName" -OutFile $sumTmp -UseBasicParsing
    $sumLine = Get-Content $sumTmp | Where-Object {{ $_ -match [regex]::Escape($zipName) }} | Select-Object -First 1
    if (-not $sumLine) {{ throw "缺少 $zipName 校验和" }}
    $ghExp = ($sumLine -split '\s+')[0].Trim().ToLowerInvariant()
    $ghAct = (Get-FileHash -Algorithm SHA256 -Path $zipTmp).Hash.ToLowerInvariant()
    if ($ghAct -ne $ghExp) {{ throw 'GitHub 包 SHA-256 校验失败' }}
    Expand-Archive -Path $zipTmp -DestinationPath $extDir -Force
    $found = Get-ChildItem -Path $extDir -Recurse -Filter 'nexus-node.exe' | Select-Object -First 1
    if (-not $found) {{ $found = Get-ChildItem -Path $extDir -Recurse -Filter 'nexus-server.exe' | Select-Object -First 1 }}
    if (-not $found) {{ throw '压缩包内未找到 nexus-node.exe' }}
    Copy-Item -Force -Path $found.FullName -Destination $tmp
  }} finally {{
    Remove-Item -Force $zipTmp, $sumTmp -ErrorAction SilentlyContinue
    Remove-Item -Recurse -Force $extDir -ErrorAction SilentlyContinue
  }}
}} else {{
  if ([string]::IsNullOrWhiteSpace($expectedSha)) {{ Remove-Item -Force $tmp -ErrorAction SilentlyContinue; throw '缺少 X-Nexus-Sha256 校验头' }}
  $actualSha = (Get-FileHash -Algorithm SHA256 -Path $tmp).Hash.ToLowerInvariant()
  if ($actualSha -ne $expectedSha.Trim().ToLowerInvariant()) {{ Remove-Item -Force $tmp -ErrorAction SilentlyContinue; throw "SHA-256 校验失败（期望 $expectedSha，实际 $actualSha）" }}
}}

Write-Host '[2/3] 正在部署本地常驻程序…' -ForegroundColor Cyan
$pidFile = Join-Path $dir 'node.pid'
if (Test-Path $pidFile) {{
  $rawPid = Get-Content $pidFile -ErrorAction SilentlyContinue | Select-Object -First 1
  $oldPid = if ($null -ne $rawPid) {{ "$rawPid".Trim() }} else {{ '' }}
  if ($oldPid -match '^\d+$') {{
    $proc = Get-Process -Id ([int]$oldPid) -ErrorAction SilentlyContinue
    if ($proc -and ($proc.ProcessName -eq 'nexus-node' -or $proc.ProcessName -eq 'nexus-server')) {{ Stop-Process -Id ([int]$oldPid) -Force -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 300 }}
  }}
}}
try {{ Get-Process -Name 'nexus-node' -ErrorAction SilentlyContinue | Where-Object {{ $_.Path -eq $exe }} | ForEach-Object {{ Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue }}; Start-Sleep -Milliseconds 200 }} catch {{}}
$moved = $false
for ($i = 0; $i -lt 8; $i++) {{
  try {{ Move-Item -Force -Path $tmp -Destination $exe; $moved = $true; break }} catch {{ if ($i -eq 7) {{ Remove-Item -Force $tmp -ErrorAction SilentlyContinue; throw }}; Start-Sleep -Milliseconds 250 }}
}}
if (-not $moved) {{ throw "替换 $exe 失败" }}

Write-Host '[3/3] 正在完成配对并注册无黑框后台常驻服务…' -ForegroundColor Cyan
$nodeArgs = {run_args}
& $exe @nodeArgs
if ($LASTEXITCODE -ne 0) {{ throw "节点配对或安装失败（退出码 $LASTEXITCODE）" }}
Write-Host '✓ Nexus MCP 节点已接入并在后台静默运行！' -ForegroundColor Green
"#
    )
}

pub fn build_posix_install_script(hub_base_url: &str, code: Option<&str>) -> String {
    build_posix_install_script_with_ticket(hub_base_url, code, None)
}

pub fn build_posix_install_script_with_ticket(hub_base_url: &str, code: Option<&str>, ticket: Option<&str>) -> String {
    let clean_hub = sanitize_hub_base_url(hub_base_url).unwrap_or_else(|| "http://127.0.0.1:8787".to_string());
    let safe_hub = clean_hub.replace('\'', "'\\''");
    let mut auth_qs = String::new();
    if let Some(t) = ticket {
        auth_qs.push_str(&format!("&ticket={}", url::form_urlencoded::byte_serialize(t.as_bytes()).collect::<String>()));
    } else if let Some(c) = code {
        auth_qs.push_str(&format!("&code={}", url::form_urlencoded::byte_serialize(c.as_bytes()).collect::<String>()));
    }
    let safe_auth_qs = auth_qs.replace('\'', "'\\''");
    let invoke_tail = match code {
        Some(c) => { let safe_c = c.replace('\'', "'\\''"); format!("--install --server '{safe_hub}' --pair '{safe_c}'") }
        None => format!("--install --knock '{safe_hub}'"),
    };
    format!(r#"#!/bin/sh
set -eu
RAW_OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
case "$RAW_OS" in
  darwin*) OS="macos" ;;
  linux*)  OS="linux" ;;
  *) echo "暂不支持的系统: $RAW_OS" >&2; exit 1 ;;
esac
RAW_ARCH="$(uname -m)"
case "$RAW_ARCH" in
  x86_64|amd64) ARCH="x86_64" ;;
  arm64|aarch64) ARCH="aarch64" ;;
  *) echo "暂不支持的架构: $RAW_ARCH" >&2; exit 1 ;;
esac
if [ "$OS" = "macos" ] && [ "$ARCH" = "x86_64" ]; then
  if [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = "1" ]; then
    ARCH="aarch64"
  fi
fi
if [ "$OS" = "macos" ]; then INSTALL_DIR="$HOME/Library/Application Support/nexus-mcp-node"
else INSTALL_DIR="$HOME/.local/share/nexus-mcp-node"; fi
mkdir -p "$INSTALL_DIR"
TMP_BIN="$INSTALL_DIR/nexus-node.tmp.$$"
HDR_TMP="$INSTALL_DIR/nexus-node.hdr.$$"
WORK_DIR="$INSTALL_DIR/work.$$"
TARGET_BIN="$INSTALL_DIR/nexus-node"
trap 'rm -rf "$TMP_BIN" "$HDR_TMP" "$WORK_DIR"' EXIT
sha256_file() {{
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | awk '{{print tolower($1)}}'
  elif command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1" | awk '{{print tolower($1)}}'
  else echo "未找到 sha256sum 或 shasum" >&2; exit 1; fi
}}
BIN_URL='{safe_hub}/node/bin?os='"$OS"'&arch='"$ARCH"'{safe_auth_qs}'
echo "[1/3] 正在从主控拉取纯 Rust 节点客户端 ($OS/$ARCH)…"
HTTP_CODE="$(curl -sSL --retry 3 --retry-delay 1 -D "$HDR_TMP" -w '%{{http_code}}' "$BIN_URL" -o "$TMP_BIN" || echo 000)"
if [ "$HTTP_CODE" = "200" ]; then
  EXPECTED_SHA="$(awk 'tolower($1)=="x-nexus-sha256:" {{gsub(/\r/,"",$2); print tolower($2)}}' "$HDR_TMP" | tail -n 1)"
  [ -n "$EXPECTED_SHA" ] || {{ echo "缺少 X-Nexus-Sha256 校验头" >&2; exit 1; }}
  ACTUAL_SHA="$(sha256_file "$TMP_BIN")"
  [ "$ACTUAL_SHA" = "$EXPECTED_SHA" ] || {{ echo "SHA-256 校验失败" >&2; exit 1; }}
elif [ "$HTTP_CODE" = "404" ]; then
  echo "主控未托管 $OS/$ARCH 客户端，自动回退至 GitHub Releases…"
  REPO="{GITHUB_REPO}"
  EFF_URL="$(curl -fsSL -o /dev/null -w '%{{url_effective}}' "https://github.com/$REPO/releases/latest" 2>/dev/null || true)"
  TAG=""
  case "$EFF_URL" in */releases/tag/*) TAG="${{EFF_URL##*/releases/tag/}}"; TAG="${{TAG%%[?#]*}}"; TAG="${{TAG%/}}" ;; esac
  [ -n "$TAG" ] || {{ echo "无法获取 GitHub Releases 最新版本" >&2; exit 1; }}
  VER="${{TAG#v}}"
  if [ "$OS" = "macos" ] && [ "$ARCH" = "aarch64" ]; then
    PKG_NAME="nexus-mcp-$VER-darwin-arm64.zip"; SUM_NAME="SHA256SUMS-darwin-arm64.txt"
  elif [ "$OS" = "linux" ] && [ "$ARCH" = "x86_64" ]; then
    PKG_NAME="nexus-mcp-headless-$VER-linux-x64.tar.gz"; SUM_NAME="SHA256SUMS-linux-x64.txt"
  else
    echo "GitHub Releases 暂无 $OS/$ARCH 预编译包" >&2; exit 1
  fi
  mkdir -p "$WORK_DIR/out"
  GH_BASE="https://github.com/$REPO/releases/download/$TAG"
  curl -fsSL "$GH_BASE/$PKG_NAME" -o "$WORK_DIR/$PKG_NAME"
  curl -fsSL "$GH_BASE/$SUM_NAME" -o "$WORK_DIR/$SUM_NAME"
  EXPECTED_SHA="$(awk -v f="$PKG_NAME" '$2 == f || $2 == ("*" f) {{ print tolower($1); exit }}' "$WORK_DIR/$SUM_NAME")"
  [ -n "$EXPECTED_SHA" ] || {{ echo "缺少 $PKG_NAME 校验和" >&2; exit 1; }}
  ACTUAL_SHA="$(sha256_file "$WORK_DIR/$PKG_NAME")"
  [ "$ACTUAL_SHA" = "$EXPECTED_SHA" ] || {{ echo "GitHub 包 SHA-256 校验失败" >&2; exit 1; }}
  case "$PKG_NAME" in
    *.zip) unzip -q -o "$WORK_DIR/$PKG_NAME" -d "$WORK_DIR/out" ;;
    *.tar.gz) tar -xzf "$WORK_DIR/$PKG_NAME" -C "$WORK_DIR/out" ;;
  esac
  FOUND_BIN="$(find "$WORK_DIR/out" -type f \( -name 'nexus-node' -o -name 'nexus-server' \) | head -n 1 || true)"
  [ -n "$FOUND_BIN" ] || {{ echo "压缩包内未找到可执行文件" >&2; exit 1; }}
  cp "$FOUND_BIN" "$TMP_BIN"
else
  echo "拉取客户端失败（HTTP $HTTP_CODE）" >&2; exit 1
fi
chmod 755 "$TMP_BIN"
mv -f "$TMP_BIN" "$TARGET_BIN"
echo "[2/3] 正在完成配对并注册后台常驻服务…"
"$TARGET_BIN" {invoke_tail}
echo "[3/3] ✓ Nexus MCP 节点已接入并在后台常驻运行！"
"#
    )
}

fn resolve_script_hub_base_url(
    code_opt: Option<&str>,
    is_lan: bool,
    headers: &HeaderMap,
    fallback_hub_base_url: &str,
) -> String {
    if let Some(code) = code_opt
        && let Ok(decoded) = nexus_executor::wire::decode_pair_code(code)
        && let Some(clean) = sanitize_hub_base_url(&decoded.u)
    {
        return clean;
    }
    if is_lan
        && let Some(raw_host) = headers.get(header::HOST).and_then(|v| v.to_str().ok())
        && let Some(clean) = sanitize_hub_base_url(&format!("http://{}", raw_host.trim()))
    {
        return clean;
    }
    sanitize_hub_base_url(fallback_hub_base_url)
        .unwrap_or_else(|| "http://127.0.0.1:8787".to_string())
}

fn derive_stream_enc_key(secret: &str, code_opt: Option<&str>) -> [u8; 32] {
    match code_opt {
        Some(code) => {
            let msg = format!("nexus-dist-enc-v1:code:{code}");
            hmac_sha256(secret.as_bytes(), msg.as_bytes())
        }
        None => hmac_sha256(secret.as_bytes(), b"nexus-dist-enc-v1:secret"),
    }
}

fn build_hmac_ctr_stream(
    file: tokio::fs::File,
    enc_key: [u8; 32],
    nonce: [u8; 16],
    guard: DistStreamGuard,
) -> Body {
    struct CtrState {
        file: tokio::fs::File,
        enc_key: [u8; 32],
        nonce: [u8; 16],
        counter: u64,
        keystream: [u8; 32],
        ks_pos: usize,
        buf: Vec<u8>,
        _guard: DistStreamGuard,
    }
    let state = CtrState {
        file,
        enc_key,
        nonce,
        counter: 0,
        keystream: [0u8; 32],
        ks_pos: 32,
        buf: vec![0u8; 64 * 1024],
        _guard: guard,
    };
    let s = stream::unfold(state, |mut st| async move {
        let n = match st.file.read(&mut st.buf).await {
            Ok(0) => return None,
            Ok(n) => n,
            Err(e) => return Some((Err(e), st)),
        };
        let mut out = st.buf[..n].to_vec();
        let mut msg = [0u8; 24];
        msg[..16].copy_from_slice(&st.nonce);
        for byte in &mut out {
            if st.ks_pos >= 32 {
                msg[16..24].copy_from_slice(&st.counter.to_be_bytes());
                st.keystream = hmac_sha256(&st.enc_key, &msg);
                st.counter = st.counter.wrapping_add(1);
                st.ks_pos = 0;
            }
            *byte ^= st.keystream[st.ks_pos];
            st.ks_pos += 1;
        }
        Some((Ok::<Bytes, std::io::Error>(Bytes::from(out)), st))
    });
    Body::from_stream(s)
}

fn resolve_content_addressed_artifact(data_dir: &Path, filename: &str) -> Option<PathBuf> {
    if !is_safe_artifact_filename(filename) { return None; }
    for dir in candidate_dist_dirs(data_dir) {
        let p = dir.join(filename);
        if is_nonempty_regular_file(&p) { return Some(p); }
    }
    None
}

#[allow(clippy::too_many_arguments)]
async fn serve_artifact_response(
    is_head: bool, req_headers: &HeaderMap, path: &Path, dl_name: &str,
    secret: &str, code_opt: Option<&str>, want_enc: bool, is_immutable_dl: bool,
) -> Response {
    let Ok((size, sha256)) = compute_file_sha256_cached(path).await else {
        return text_response(StatusCode::INTERNAL_SERVER_ERROR, "text/plain; charset=utf-8", "读取客户端二进制并计算校验和失败\n".to_string());
    };
    let etag_val = format!("\"{sha256}\"");
    let immutable_cache = is_immutable_dl && !want_enc;
    let apply_hdrs = |resp: &mut Response, len: Option<u64>| {
        let h = resp.headers_mut();
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
        if immutable_cache {
            h.insert(header::CACHE_CONTROL, resolve_dl_cache_control());
            h.insert(HeaderName::from_static("cdn-cache-control"), HeaderValue::from_static(DEFAULT_CDN_CACHE_CONTROL));
        } else {
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
        }
        h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        if let Ok(cd) = HeaderValue::from_str(&format!("attachment; filename=\"{dl_name}\"")) { h.insert(header::CONTENT_DISPOSITION, cd); }
        if let Ok(ev) = HeaderValue::from_str(&etag_val) { h.insert(header::ETAG, ev); }
        if let Ok(sh) = HeaderValue::from_str(&sha256) { h.insert(HeaderName::from_static("x-nexus-sha256"), sh); }
        if let Some(l) = len && let Ok(cl) = HeaderValue::from_str(&l.to_string()) { h.insert(header::CONTENT_LENGTH, cl); }
    };
    if !want_enc && let Some(inm) = req_headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) && etag_matches(inm, &etag_val) {
        let mut r = Response::new(Body::empty()); *r.status_mut() = StatusCode::NOT_MODIFIED; apply_hdrs(&mut r, None); return r;
    }
    if is_head {
        let mut r = Response::new(Body::empty()); *r.status_mut() = StatusCode::OK; apply_hdrs(&mut r, Some(size)); return r;
    }
    let Some(guard) = try_acquire_dist_stream_slot() else {
        return text_response(StatusCode::TOO_MANY_REQUESTS, "text/plain; charset=utf-8", "当前并发下载数已达上限，请稍后重试。\n".to_string());
    };
    let mut byte_range: Option<(u64, u64)> = None;
    if !want_enc && req_headers.get(header::IF_RANGE).and_then(|v| v.to_str().ok()).is_none_or(|ir| etag_matches(ir, &etag_val))
        && let Some(rv) = req_headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        match parse_byte_range(rv, size) {
            Some(Ok(rg)) => byte_range = Some(rg),
            Some(Err(())) => {
                drop(guard);
                let mut r = Response::new(Body::empty()); *r.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
                if let Ok(cr) = HeaderValue::from_str(&format!("bytes */{size}")) { r.headers_mut().insert(header::CONTENT_RANGE, cr); }
                return r;
            }
            None => {}
        }
    }
    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return text_response(StatusCode::INTERNAL_SERVER_ERROR, "text/plain; charset=utf-8", "打开客户端二进制失败\n".to_string());
    };
    if let Some((start, end)) = byte_range {
        let rlen = end.saturating_sub(start).saturating_add(1);
        if file.seek(SeekFrom::Start(start)).await.is_err() {
            return text_response(StatusCode::INTERNAL_SERVER_ERROR, "text/plain; charset=utf-8", "定位文件分片失败\n".to_string());
        }
        let reader = ReaderStream::with_capacity(file.take(rlen), 64 * 1024);
        let guarded = stream::unfold((reader, Some(guard)), |(mut r, g)| async move { use futures_util::StreamExt; match r.next().await { Some(i) => Some((i, (r, g))), None => { drop(g); None } } });
        let mut r = Response::new(Body::from_stream(guarded)); *r.status_mut() = StatusCode::PARTIAL_CONTENT; apply_hdrs(&mut r, Some(rlen));
        if let Ok(cr) = HeaderValue::from_str(&format!("bytes {start}-{end}/{size}")) { r.headers_mut().insert(header::CONTENT_RANGE, cr); }
        return r;
    }
    let (body, enc_nonce_opt) = if want_enc {
        let mut nonce = [0u8; 16]; rand::rngs::OsRng.fill_bytes(&mut nonce);
        (build_hmac_ctr_stream(file, derive_stream_enc_key(secret, code_opt), nonce, guard), Some(nonce))
    } else {
        let reader = ReaderStream::with_capacity(file, 64 * 1024);
        let guarded = stream::unfold((reader, Some(guard)), |(mut r, g)| async move { use futures_util::StreamExt; match r.next().await { Some(i) => Some((i, (r, g))), None => { drop(g); None } } });
        (Body::from_stream(guarded), None)
    };
    let mut r = Response::new(body); *r.status_mut() = StatusCode::OK; apply_hdrs(&mut r, Some(size));
    if let Some(nonce) = enc_nonce_opt {
        r.headers_mut().insert(HeaderName::from_static("x-nexus-enc"), HeaderValue::from_static("hmac-ctr-v1"));
        if let Ok(nv) = HeaderValue::from_str(&bytes_to_hex(&nonce)) { r.headers_mut().insert(HeaderName::from_static("x-nexus-nonce"), nv); }
    }
    r
}
#[allow(clippy::too_many_arguments)]
pub async fn handle_node_dist_request(
    pathname: &str, query: Option<&str>, remote_addr: Option<SocketAddr>,
    headers: &HeaderMap, hub_base_url: &str, data_dir: &Path, node_hub: &NodeHub,
) -> Response {
    handle_node_dist_request_with_mode(pathname, query, remote_addr, headers, hub_base_url, data_dir, node_hub, false, false).await
}

#[allow(clippy::too_many_arguments)]
pub async fn handle_node_dist_request_with_mode(
    pathname: &str, query: Option<&str>, remote_addr: Option<SocketAddr>,
    headers: &HeaderMap, hub_base_url: &str, data_dir: &Path, node_hub: &NodeHub,
    disable_node_dist: bool, is_head: bool,
) -> Response {
    let q_items = parse_query_map(query);
    let code_opt = get_q(&q_items, "code");
    let ticket_opt = extract_dist_ticket(&q_items, headers);
    let is_lan = is_lan_direct_request(remote_addr, headers);
    let secret = load_or_init_dist_secret(data_dir);
    let dl_route = parse_dl_route(pathname);
    let target_key = if let Some((_h16, fname)) = dl_route {
        format!("node/dl:{fname}")
    } else {
        match pathname {
            "/node/bin" => format!("node/bin:{}-{}", normalize_os_tag(get_q(&q_items, "os")), normalize_arch_tag(get_q(&q_items, "arch"))),
            "/node/pkg" => format!("node/pkg:{}", get_q(&q_items, "name").unwrap_or("")),
            "/node/manifest" => "node/manifest".to_string(),
            "/node/install.sh" => "node/install.sh".to_string(),
            "/node/install.ps1" => "node/install.ps1".to_string(),
            _ => return stealth_404_response(),
        }
    };
    let has_valid_code = code_opt.is_some_and(|c| node_hub.has_valid_pair_code(c));
    let has_valid_ticket = ticket_opt.is_some_and(|t| verify_dist_ticket(&secret, &target_key, t));
    let cdn_pass = dl_route.is_some() && is_public_cdn_pass_enabled();
    if !is_lan && !has_valid_code && !has_valid_ticket && !cdn_pass {
        let ip_key = remote_addr.map(|a| a.ip().to_string()).unwrap_or_else(|| "unknown".to_string());
        let _ = record_dist_auth_failure(&ip_key);
        return stealth_404_response();
    }
    if is_lan && code_opt.is_some() && !has_valid_code && !has_valid_ticket && !cdn_pass {
        return text_response(StatusCode::UNAUTHORIZED, "text/plain; charset=utf-8", "配对码无效或已过期，请在主控面板重新点击「刷新配对码」获取最新命令。\n".to_string());
    }
    if is_lan && ticket_opt.is_some() && !has_valid_ticket && !has_valid_code && !cdn_pass {
        return stealth_404_response();
    }
    if pathname == "/node/manifest" {
        let signed_ticket = if disable_node_dist { None } else { Some("scoped") };
        let manifest = build_dist_manifest_json(data_dir, disable_node_dist, signed_ticket.as_deref(), None, get_q(&q_items, "os"), get_q(&q_items, "arch")).await;
        return json_response(StatusCode::OK, &manifest);
    }
    let allow_script_only = disable_node_dist
        && has_valid_code
        && matches!(pathname, "/node/install.sh" | "/node/install.ps1");
    if disable_node_dist && !allow_script_only { return stealth_404_response(); }
    let script_hub_base = resolve_script_hub_base_url(code_opt, is_lan, headers, hub_base_url);
    let want_enc = get_q(&q_items, "enc").is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    if let Some((hash16, fname)) = dl_route {
        let Some(p) = resolve_content_addressed_artifact(data_dir, fname) else { return stealth_404_response(); };
        let Ok((_size, sha256)) = compute_file_sha256_cached(&p).await else { return stealth_404_response(); };
        if !sha256.starts_with(&hash16.to_ascii_lowercase()) { return stealth_404_response(); }
        return serve_artifact_response(is_head, headers, &p, fname, &secret, code_opt, want_enc, true).await;
    }
    match pathname {
        "/node/install.ps1" => {
            let t = (!disable_node_dist).then(|| sign_dist_ticket_bucketed(&secret, "*"));
            text_response(StatusCode::OK, "text/plain; charset=utf-8", format!("\u{feff}{}", build_powershell_install_script_with_ticket(&script_hub_base, code_opt, t.as_deref())))
        }
        "/node/install.sh" => {
            let t = (!disable_node_dist).then(|| sign_dist_ticket_bucketed(&secret, "*"));
            text_response(StatusCode::OK, "text/x-shellscript; charset=utf-8", build_posix_install_script_with_ticket(&script_hub_base, code_opt, t.as_deref()))
        }
        "/node/bin" => {
            let target_os = normalize_os_tag(get_q(&q_items, "os"));
            let target_arch = normalize_arch_tag(get_q(&q_items, "arch"));
            let Some(bin_path) = resolve_node_binary_path(data_dir, target_os, target_arch) else {
                let msg = format!("主控当前运行于 {}/{}，尚未预置目标平台 {}/{} 的客户端包。\n", std::env::consts::OS, std::env::consts::ARCH, target_os, target_arch);
                return text_response(StatusCode::NOT_FOUND, "text/plain; charset=utf-8", msg);
            };
            let dl_name = if target_os == "windows" { "nexus-node.exe" } else { "nexus-node" };
            serve_artifact_response(is_head, headers, &bin_path, dl_name, &secret, code_opt, want_enc, false).await
        }
        "/node/pkg" => {
            let Some(name_or_plat) = get_q(&q_items, "name") else {
                return text_response(StatusCode::BAD_REQUEST, "text/plain; charset=utf-8", "缺少必填参数 name\n".to_string());
            };
            let Some((pkg_path, dl_name, _plat, _kind)) = resolve_package_path(data_dir, name_or_plat, get_q(&q_items, "kind")) else {
                return text_response(StatusCode::NOT_FOUND, "text/plain; charset=utf-8", format!("未找到托管安装包: {name_or_plat}\n"));
            };
            serve_artifact_response(is_head, headers, &pkg_path, &dl_name, &secret, code_opt, want_enc, false).await
        }
        _ => stealth_404_response(),
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_hub_base_url_blocks_shell_injection_and_strips_mcp_suffix() {
        assert_eq!(sanitize_hub_base_url("https://hub.example.com:8443/mcp/"), Some("https://hub.example.com:8443".to_string()));
        assert_eq!(sanitize_hub_base_url("http://192.168.1.25:8787/"), Some("http://192.168.1.25:8787".to_string()));
        assert!(sanitize_hub_base_url("http://evil.com'; calc.exe #").is_none());
        assert!(sanitize_hub_base_url("http://evil.com/$(whoami)").is_none());
        assert!(sanitize_hub_base_url("http://user:pass@192.168.1.25:8787").is_none());
        assert!(sanitize_hub_base_url("javascript:alert(1)").is_none());
    }

    #[test]
    fn lan_zero_code_install_uses_lan_host_instead_of_public_tunnel() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("192.168.1.10:8787"));
        let resolved = resolve_script_hub_base_url(None, true, &headers, "https://random-quick.trycloudflare.com");
        assert_eq!(resolved, "http://192.168.1.10:8787");
        let ps1 = build_powershell_install_script(&resolved, None);
        assert!(ps1.contains("http://192.168.1.10:8787/node/bin"));
        assert!(!ps1.contains("trycloudflare.com"));
        assert!(ps1.contains("PROCESSOR_ARCHITEW6432"));
        assert!(ps1.contains("$ProgressPreference = 'SilentlyContinue'"));
        assert!(ps1.contains("$null -ne $rawPid"));
    }

    #[test]
    fn posix_install_script_corrects_macos_rosetta_to_aarch64() {
        let sh = build_posix_install_script("https://hub.example.com", None);
        assert!(sh.contains("sysctl.proc_translated"));
        assert!(sh.contains("ARCH=\"aarch64\""));
    }

    #[test]
    fn resolve_node_binary_windows_arm64_falls_back_to_x64_only() {
        let tmp = std::env::temp_dir().join(format!("nexus-node-dist-test-{}-{}", std::process::id(), crate::oauth::now_ms()));
        let dist_dir = tmp.join("node-dist");
        std::fs::create_dir_all(&dist_dir).unwrap();
        let win_x64 = dist_dir.join("nexus-node-windows-x86_64.exe");
        let mac_arm64 = dist_dir.join("nexus-node-macos-aarch64");
        std::fs::write(&win_x64, b"win-x64").unwrap();
        std::fs::write(&mac_arm64, b"mac-arm64").unwrap();
        assert_eq!(resolve_node_binary_path(&tmp, "windows", "aarch64"), Some(win_x64.clone()));
        assert_eq!(resolve_node_binary_path(&tmp, "macos", "aarch64"), Some(mac_arm64));
        assert_eq!(resolve_node_binary_path(&tmp, "macos", "x86_64"), None);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn dist_ticket_sign_and_verify_roundtrip_and_expiry() {
        let secret = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let t = sign_dist_ticket(secret, "node/bin:linux-x86_64", 120);
        assert!(verify_dist_ticket(secret, "node/bin:linux-x86_64", &t));
        assert!(!verify_dist_ticket(secret, "node/bin:macos-aarch64", &t));
        assert!(!verify_dist_ticket("wrong-secret", "node/bin:linux-x86_64", &t));
        let wildcard = sign_dist_ticket(secret, "*", 120);
        assert!(verify_dist_ticket(secret, "node/pkg:foo.zip", &wildcard));
        let expired_sig = bytes_to_hex(&hmac_sha256(secret.as_bytes(), format!("{DIST_TICKET_DOMAIN}1:node/bin:linux-x86_64").as_bytes()));
        assert!(!verify_dist_ticket(secret, "node/bin:linux-x86_64", &format!("1.{expired_sig}")));
    }

    #[test]
    fn package_classifier_and_path_traversal_guard() {
        assert_eq!(classify_package_filename("nexus-mcp-2.1.0-darwin-arm64.zip"), Some(("macos-aarch64", "desktop-archive")));
        assert_eq!(classify_package_filename("nexus-mcp-headless-2.1.0-linux-x64.tar.gz"), Some(("linux-x86_64", "headless")));
        assert_eq!(classify_package_filename("nexus-mcp-2.1.0-setup.exe"), Some(("windows-x86_64", "desktop-installer")));
        assert_eq!(classify_package_filename("nexus-node-linux-x86_64"), None);
        assert!(!is_safe_artifact_filename("../secret.key"));
        assert!(!is_safe_artifact_filename("a/b.zip"));
        assert!(!is_safe_artifact_filename(".hidden.zip"));
    }

    #[test]
    fn first_boot_secret_persists_with_high_entropy() {
        let tmp = std::env::temp_dir().join(format!("nexus-dist-secret-test-{}-{}", std::process::id(), crate::oauth::now_ms()));
        let s1 = load_or_init_dist_secret(&tmp);
        let s2 = load_or_init_dist_secret(&tmp);
        assert_eq!(s1.len(), 64);
        assert_eq!(s1, s2);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn dl_route_parser_validates_hash16_and_filename() {
        assert_eq!(parse_dl_route("/node/dl/0123456789abcdef/nexus-mcp-2.1.0-darwin-arm64.zip"), Some(("0123456789abcdef", "nexus-mcp-2.1.0-darwin-arm64.zip")));
        assert!(parse_dl_route("/node/dl/short/a.zip").is_none());
        assert!(parse_dl_route("/node/dl/zzzz456789abcdef/a.zip").is_none());
        assert!(parse_dl_route("/node/dl/0123456789abcdef/../secret.key").is_none());
    }

    #[test]
    fn etag_and_byte_range_parsing_handle_304_206_and_416() {
        assert!(etag_matches("\"abc123\"", "\"abc123\""));
        assert!(etag_matches("W/\"abc123\"", "\"abc123\""));
        assert!(etag_matches("\"other\", \"abc123\"", "\"abc123\""));
        assert!(!etag_matches("\"nope\"", "\"abc123\""));
        assert_eq!(parse_byte_range("bytes=0-9", 100), Some(Ok((0, 9))));
        assert_eq!(parse_byte_range("bytes=90-", 100), Some(Ok((90, 99))));
        assert_eq!(parse_byte_range("bytes=-10", 100), Some(Ok((90, 99))));
        assert_eq!(parse_byte_range("bytes=100-120", 100), Some(Err(())));
        assert_eq!(parse_byte_range("bytes=50-10", 100), Some(Err(())));
        assert_eq!(parse_byte_range("bytes=0-1,2-3", 100), None);
    }

    #[tokio::test]
    async fn dist_manifest_reports_unavailable_without_fake_links_and_detects_real_files() {
        let tmp = std::env::temp_dir().join(format!("nexus-manifest-test-{}-{}", std::process::id(), crate::oauth::now_ms()));
        let dist_dir = tmp.join("node-dist");
        std::fs::create_dir_all(&dist_dir).unwrap();
        // 空文件应被视为不存在
        std::fs::write(dist_dir.join("nexus-node-linux-aarch64"), b"").unwrap();
        // 真实非空包应被识别并标注 os/arch/variant
        std::fs::write(dist_dir.join("nexus-mcp-2.1.0-setup.exe"), b"setup-bytes").unwrap();
        // 未预置的 linux-x86_64（在 Windows/macOS 主机上）必须 available=false 且 downloadPath=null
        let manifest = build_dist_manifest_json_with_urls(
            &tmp, false, None, None, None, None,
            Some("http://192.168.1.50:18787"),
            Some("https://hub.example.com"),
        ).await;
        assert_eq!(manifest["lanBaseUrl"], "http://192.168.1.50:18787");
        assert_eq!(manifest["publicBaseUrl"], "https://hub.example.com");
        let targets = manifest["nodeTargets"].as_array().unwrap();
        assert_eq!(targets.len(), 6);
        let linux_arm = targets.iter().find(|t| t["os"] == "linux" && t["arch"] == "aarch64").unwrap();
        assert_eq!(linux_arm["available"], false);
        assert!(linux_arm["downloadPath"].is_null());
        assert!(linux_arm["cdnUrl"].is_null());
        let pkgs = manifest["packages"].as_array().unwrap();
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0]["os"], "windows");
        assert_eq!(pkgs[0]["variant"], "setup");
        assert!(pkgs[0]["downloadPath"].as_str().is_some_and(|u| u.starts_with("/node/dl/")));
        // disable_node_dist=true 时所有目标 available=false 且无 downloadPath
        let disabled = build_dist_manifest_json_with_urls(&tmp, true, None, None, None, None, None, None).await;
        assert_eq!(disabled["enabled"], false);
        assert_eq!(disabled["hosted"], false);
        assert!(disabled["nodeTargets"].as_array().unwrap().iter().all(|t| t["available"] == false && t["downloadPath"].is_null()));
        assert!(disabled["packages"].as_array().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn bucketed_ticket_is_deterministic_within_window_and_cdn_url_formats() {
        let secret = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let t1 = sign_dist_ticket_bucketed(secret, "*");
        let t2 = sign_dist_ticket_bucketed(secret, "*");
        assert_eq!(t1, t2);
        assert!(verify_dist_ticket(secret, "node/dl:foo.zip", &t1));
        let plain = resolve_external_cdn_url_from_env("nexus-mcp-2.1.0.zip", Some("https://cdn.example.com/dist/"), None);
        assert_eq!(plain.as_deref(), Some("https://cdn.example.com/dist/nexus-mcp-2.1.0.zip"));
        let signed = resolve_external_cdn_url_from_env("nexus-mcp-2.1.0.zip", Some("https://cdn.example.com/dist"), Some("k123"));
        assert!(signed.as_deref().is_some_and(|u| u.starts_with("https://cdn.example.com/dist/nexus-mcp-2.1.0.zip?exp=") && u.contains("&sig=")));
    }
}
