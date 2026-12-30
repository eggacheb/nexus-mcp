//! 全链路内置更新模块（纯 Rust，零额外依赖）：
//! - SemVer 2.0.0 语义化版本校验与比较（供客户端更新检测与服务端最低版本拦截共用）；
//! - GitHub Releases 最新版本查询（API 优先 + 403/429 限流时自动回退 `/releases/latest` 302 重定向解析）；
//! - 流式下载 + `SHA256SUMS*.txt` 强制完整性校验；
//! - Windows（静默 NSIS `/S /D=<当前目录>` 原路径覆盖并重启）与 macOS（`ditto` 解压 + 优雅 `/quit` + 原子换包重启）原生安装。

use std::cmp::Ordering;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures_util::StreamExt;
use rand::RngCore;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::config::VERSION;
use crate::oauth::now_ms;

pub const CLIENT_VERSION_HEADER: &str = "x-nexus-client-version";
pub const MIN_CLIENT_VERSION_HEADER: &str = "x-nexus-min-client-version";
pub const SERVER_VERSION_HEADER: &str = "x-nexus-server-version";

pub const DEFAULT_GITHUB_REPO: &str = "eggacheb/nexus-mcp";
const DEFAULT_UPDATE_API_URL: &str =
    "https://api.github.com/repos/eggacheb/nexus-mcp/releases/latest";
const DEFAULT_RELEASES_BASE: &str = "https://github.com/eggacheb/nexus-mcp/releases";
const CHECK_CACHE_TTL_MS: u64 = 10 * 60 * 1000;
const MAX_UPDATE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_CHECKSUM_BYTES: usize = 64 * 1024;
const MAX_RELEASE_API_BYTES: usize = 512 * 1024;
const MAX_REDIRECT_HOPS: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSemver {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Vec<String>,
}

fn parse_semver(raw: &str) -> Option<ParsedSemver> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    if stripped.is_empty() || stripped.len() > 64 {
        return None;
    }
    let no_build = stripped.split('+').next()?;
    let (core, pre_opt) = match no_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (no_build, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let mut pre = Vec::new();
    if let Some(p) = pre_opt {
        if p.is_empty() {
            return None;
        }
        for seg in p.split('.') {
            if seg.is_empty()
                || !seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return None;
            }
            pre.push(seg.to_string());
        }
    }
    Some(ParsedSemver {
        major,
        minor,
        patch,
        pre,
    })
}

/// 校验并归一化语义化版本号（剥离可选前导 `v`），非法格式返回 `None`。
pub fn normalize_semver(raw: &str) -> Option<String> {
    let p = parse_semver(raw)?;
    if p.pre.is_empty() {
        Some(format!("{}.{}.{}", p.major, p.minor, p.patch))
    } else {
        Some(format!(
            "{}.{}.{}-{}",
            p.major,
            p.minor,
            p.patch,
            p.pre.join(".")
        ))
    }
}

/// 按 SemVer 2.0.0 规则比较两个版本号（支持预发布标签 `2.1.0-alpha.1 < 2.1.0`）。
pub fn compare_semver(a: &str, b: &str) -> Option<Ordering> {
    let pa = parse_semver(a)?;
    let pb = parse_semver(b)?;
    let core_ord = (pa.major, pa.minor, pa.patch).cmp(&(pb.major, pb.minor, pb.patch));
    if core_ord != Ordering::Equal {
        return Some(core_ord);
    }
    match (pa.pre.is_empty(), pb.pre.is_empty()) {
        (true, true) => Some(Ordering::Equal),
        (true, false) => Some(Ordering::Greater),
        (false, true) => Some(Ordering::Less),
        (false, false) => {
            for (sa, sb) in pa.pre.iter().zip(pb.pre.iter()) {
                let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => sa.cmp(sb),
                };
                if ord != Ordering::Equal {
                    return Some(ord);
                }
            }
            Some(pa.pre.len().cmp(&pb.pre.len()))
        }
    }
}

/// 判断 `current` 是否严格低于 `minimum`（任一版本非法时返回 `false`）。
pub fn is_version_below(current: &str, minimum: &str) -> bool {
    matches!(compare_semver(current, minimum), Some(Ordering::Less))
}

#[derive(Debug, Clone)]
pub struct UpdaterConfig {
    pub current_version: String,
    pub api_url: String,
    pub releases_base: String,
    pub dry_run: bool,
}

impl UpdaterConfig {
    pub fn from_env() -> Self {
        let api_url = std::env::var("NEXUS_UPDATE_API_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_UPDATE_API_URL.to_string());
        let releases_base = std::env::var("NEXUS_UPDATE_RELEASES_BASE")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_RELEASES_BASE.to_string());
        let dry_run = std::env::var("NEXUS_UPDATE_DRY_RUN")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
        Self {
            current_version: VERSION.to_string(),
            api_url,
            releases_base,
            dry_run,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSnapshot {
    pub current_version: String,
    pub state: String,
    pub has_update: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checksum_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    pub downloaded_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub can_auto_install: bool,
    pub required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_client_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
}

struct PlatformAssetSpec {
    file_name: String,
    checksum_file: String,
    can_auto_install: bool,
}

#[cfg(not(any(windows, target_os = "macos")))]
fn is_linux_desktop_install() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("nexus-mcp").is_file()))
        .unwrap_or(false)
}

fn platform_asset_spec(version: &str) -> PlatformAssetSpec {
    if cfg!(windows) {
        PlatformAssetSpec {
            file_name: format!("nexus-mcp_{version}_x64-setup.exe"),
            checksum_file: "SHA256SUMS.txt".to_string(),
            can_auto_install: true,
        }
    } else if cfg!(target_os = "macos") {
        PlatformAssetSpec {
            file_name: format!("nexus-mcp-{version}-darwin-arm64.zip"),
            checksum_file: "SHA256SUMS-darwin-arm64.txt".to_string(),
            can_auto_install: true,
        }
    } else {
        #[cfg(not(any(windows, target_os = "macos")))]
        let is_desktop = is_linux_desktop_install();
        #[cfg(any(windows, target_os = "macos"))]
        let is_desktop = false;
        if is_desktop {
            PlatformAssetSpec {
                file_name: format!("nexus-mcp-{version}-linux-x64.tar.gz"),
                checksum_file: "SHA256SUMS-linux-x64.txt".to_string(),
                can_auto_install: true,
            }
        } else {
            PlatformAssetSpec {
                file_name: format!("nexus-mcp-headless-{version}-linux-x64.tar.gz"),
                checksum_file: "SHA256SUMS-linux-x64.txt".to_string(),
                can_auto_install: false,
            }
        }
    }
}

fn build_http_client(timeout_secs: u64, releases_base: &str) -> Result<reqwest::Client, String> {
    let allowed_base = releases_base.to_string();
    let policy = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= MAX_REDIRECT_HOPS {
            attempt.error("重定向次数过多")
        } else if !is_allowed_download_url(attempt.url().as_str(), &allowed_base) {
            attempt.error("重定向目标不在官方 GitHub 白名单内")
        } else {
            attempt.follow()
        }
    });
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(timeout_secs))
        .redirect(policy)
        .user_agent(format!("nexus-mcp/{VERSION}"))
        .build()
        .map_err(|e| format!("初始化更新 HTTP 客户端失败: {e}"))
}

fn has_encoded_path_traversal(path_lower: &str) -> bool {
    path_lower.contains("%2e") || path_lower.contains("%2f") || path_lower.contains("%5c")
}

fn is_safe_asset_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
        && !name.contains("..")
        && !name.bytes().any(|b| b < 0x20 || b == 0x7f)
}

fn is_allowed_download_url(raw_url: &str, releases_base: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw_url) else {
        return false;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    let Some(host) = parsed.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    let path_lower = parsed.path().to_ascii_lowercase();
    if has_encoded_path_traversal(&path_lower) {
        return false;
    }

    if parsed.scheme() == "https" && parsed.port_or_known_default() == Some(443) {
        if host == "github.com" && path_lower.starts_with("/eggacheb/nexus-mcp/releases/") {
            return true;
        }
        if host == "objects.githubusercontent.com"
            || host == "release-assets.githubusercontent.com"
            || host == "github-releases.githubusercontent.com"
        {
            return true;
        }
    }

    if let Ok(base) = url::Url::parse(releases_base)
        && base.scheme() == parsed.scheme()
        && base.host_str().map(str::to_ascii_lowercase).as_deref() == Some(host.as_str())
        && base.port_or_known_default() == parsed.port_or_known_default()
    {
        let base_path = base.path().trim_end_matches('/').to_ascii_lowercase();
        if host == "github.com" && base_path.is_empty() {
            return false;
        }
        let required_prefix = if base_path.is_empty() {
            "/".to_string()
        } else {
            format!("{base_path}/")
        };
        return path_lower.starts_with(&required_prefix);
    }
    false
}

async fn read_bounded_bytes(
    resp: reqwest::Response,
    max_bytes: usize,
    label: &str,
) -> Result<Vec<u8>, String> {
    if resp.content_length().is_some_and(|n| n > max_bytes as u64) {
        return Err(format!(
            "{label}响应体积超出安全上限（最大 {max_bytes} 字节）"
        ));
    }
    let mut buf = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|e| format!("读取{label}响应流失败: {e}"))?;
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!(
                "{label}响应体积超出安全上限（最大 {max_bytes} 字节）"
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

fn format_reqwest_error(prefix: &str, err: &reqwest::Error) -> String {
    use std::error::Error as _;

    let mut detail = err.to_string();
    let mut cur = err.source();
    while let Some(src) = cur {
        let msg = src.to_string();
        if !msg.is_empty() && !detail.contains(&msg) {
            detail.push_str(": ");
            detail.push_str(&msg);
        }
        cur = src.source();
    }
    format!("{prefix}: {detail}")
}

fn create_secure_update_temp_dir(version: &str) -> Result<std::path::PathBuf, String> {
    use std::fmt::Write as _;

    let mut nonce = [0u8; 8];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let mut hex = String::with_capacity(16);
    for b in nonce {
        let _ = write!(&mut hex, "{b:02x}");
    }
    let base = std::env::temp_dir();
    let _ = std::fs::create_dir_all(&base);
    let temp_dir = base.join(format!(
        "nexus-mcp-update-{version}-{}-{hex}",
        std::process::id()
    ));
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(&temp_dir)
        .map_err(|e| format!("创建临时更新目录失败: {e}"))?;
    Ok(temp_dir)
}

struct InstallInFlightGuard {
    flag: Arc<AtomicBool>,
}

impl Drop for InstallInFlightGuard {
    fn drop(&mut self) {
        self.flag.store(false, AtomicOrdering::Release);
    }
}

pub fn parse_sha256sums_entry(text: &str, file_name: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(name_raw) = parts.next() else {
            continue;
        };
        let clean_name = name_raw.trim_start_matches('*');
        if clean_name == file_name
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

struct FetchedReleaseMeta {
    version: String,
    notes: Option<String>,
    release_url: String,
    download_url: String,
    file_name: String,
    checksum_url: String,
    published_at: Option<String>,
    can_auto_install: bool,
}

pub struct UpdaterManager {
    cfg: UpdaterConfig,
    state: Mutex<UpdateSnapshot>,
    install_in_flight: Arc<AtomicBool>,
}

impl UpdaterManager {
    pub fn global() -> &'static Arc<Self> {
        static GLOBAL: OnceLock<Arc<UpdaterManager>> = OnceLock::new();
        GLOBAL.get_or_init(|| Arc::new(Self::with_config(UpdaterConfig::from_env())))
    }

    pub fn with_config(cfg: UpdaterConfig) -> Self {
        let spec = platform_asset_spec(&cfg.current_version);
        let init = UpdateSnapshot {
            current_version: cfg.current_version.clone(),
            state: "idle".to_string(),
            has_update: false,
            latest_version: None,
            release_notes: None,
            release_url: None,
            download_url: None,
            file_name: None,
            checksum_url: None,
            published_at: None,
            downloaded_bytes: 0,
            total_bytes: None,
            checked_at: None,
            error: None,
            can_auto_install: spec.can_auto_install,
            required: false,
            min_client_version: None,
            server_version: None,
        };
        Self {
            cfg,
            state: Mutex::new(init),
            install_in_flight: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn snapshot(&self) -> UpdateSnapshot {
        self.state
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    pub fn snapshot_with_policy(
        &self,
        min_client_version: Option<String>,
        server_version: Option<String>,
    ) -> UpdateSnapshot {
        let mut snap = self.snapshot();
        let required = min_client_version
            .as_deref()
            .is_some_and(|m| is_version_below(&snap.current_version, m));
        snap.required = required;
        snap.min_client_version = min_client_version;
        snap.server_version = server_version;
        snap
    }

    pub async fn check_for_update(&self, force: bool) -> UpdateSnapshot {
        let now = now_ms();
        {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(
                guard.state.as_str(),
                "downloading" | "verifying" | "installing"
            ) {
                return guard.clone();
            }
            if !force
                && let Some(checked) = guard.checked_at
                && now.saturating_sub(checked) < CHECK_CACHE_TTL_MS
                && guard.error.is_none()
            {
                return guard.clone();
            }
        }

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.state = "checking".to_string();
            guard.error = None;
        }

        match self.fetch_latest_release().await {
            Ok(meta) => {
                let has_update = is_version_below(&self.cfg.current_version, &meta.version);
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(
                    guard.state.as_str(),
                    "downloading" | "verifying" | "installing"
                ) {
                    return guard.clone();
                }
                guard.state = if has_update {
                    "available".to_string()
                } else {
                    "up_to_date".to_string()
                };
                guard.has_update = has_update;
                guard.latest_version = Some(meta.version);
                guard.release_notes = meta.notes;
                guard.release_url = Some(meta.release_url);
                guard.download_url = Some(meta.download_url);
                guard.file_name = Some(meta.file_name);
                guard.checksum_url = Some(meta.checksum_url);
                guard.published_at = meta.published_at;
                guard.can_auto_install = meta.can_auto_install;
                guard.checked_at = Some(now_ms());
                guard.error = None;
                guard.clone()
            }
            Err(err) => {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(
                    guard.state.as_str(),
                    "downloading" | "verifying" | "installing"
                ) {
                    return guard.clone();
                }
                guard.state = "error".to_string();
                guard.checked_at = Some(now_ms());
                guard.error = Some(err);
                guard.clone()
            }
        }
    }

    async fn fetch_latest_release(&self) -> Result<FetchedReleaseMeta, String> {
        let client = build_http_client(18, &self.cfg.releases_base)?;
        let api_res = client
            .get(&self.cfg.api_url)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .send()
            .await;

        let mut rate_limited = false;
        if let Ok(resp) = api_res {
            let status = resp.status();
            if status.is_success() {
                let bytes =
                    read_bounded_bytes(resp, MAX_RELEASE_API_BYTES, "GitHub Release 元数据")
                        .await?;
                let json: Value = serde_json::from_slice(&bytes)
                    .map_err(|e| format!("解析 GitHub Release 响应失败: {e}"))?;
                return self.meta_from_api_json(&json);
            }
            if status == reqwest::StatusCode::FORBIDDEN
                || status == reqwest::StatusCode::TOO_MANY_REQUESTS
            {
                rate_limited = true;
            } else {
                return Err(format!("查询 GitHub Release 失败（HTTP {}）", status.as_u16()));
            }
        } else if let Err(e) = api_res {
            return self
                .fetch_latest_via_redirect(&client)
                .await
                .map_err(|_| format!("连接 GitHub 检查更新失败: {e}"));
        }

        if rate_limited {
            return self.fetch_latest_via_redirect(&client).await;
        }
        Err("未能获取最新版本信息".to_string())
    }

    fn meta_from_api_json(&self, json: &Value) -> Result<FetchedReleaseMeta, String> {
        let raw_tag = json
            .get("tag_name")
            .and_then(Value::as_str)
            .ok_or_else(|| "GitHub Release 响应缺少 tag_name".to_string())?;
        let version = normalize_semver(raw_tag)
            .ok_or_else(|| format!("GitHub Release tag 版本格式非法: {raw_tag}"))?;
        let tag = format!("v{version}");
        let spec = platform_asset_spec(&version);

        let mut download_url = format!("{}/download/{}/{}", self.cfg.releases_base, tag, spec.file_name);
        let mut checksum_url = format!(
            "{}/download/{}/{}",
            self.cfg.releases_base, tag, spec.checksum_file
        );

        if let Some(assets) = json.get("assets").and_then(Value::as_array) {
            for item in assets {
                let name = item.get("name").and_then(Value::as_str).unwrap_or("");
                let url = item
                    .get("browser_download_url")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if name == spec.file_name && !url.is_empty() {
                    if !is_allowed_download_url(url, &self.cfg.releases_base) {
                        return Err("GitHub Release 安装包下载地址不在官方白名单内".to_string());
                    }
                    download_url = url.to_string();
                } else if name == spec.checksum_file && !url.is_empty() {
                    if !is_allowed_download_url(url, &self.cfg.releases_base) {
                        return Err("GitHub Release 校验和下载地址不在官方白名单内".to_string());
                    }
                    checksum_url = url.to_string();
                }
            }
        }

        let release_url = json
            .get("html_url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && is_allowed_download_url(s, &self.cfg.releases_base))
            .map(String::from)
            .unwrap_or_else(|| format!("{}/tag/{tag}", self.cfg.releases_base));
        let notes = json
            .get("body")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(4000).collect::<String>());
        let published_at = json
            .get("published_at")
            .and_then(Value::as_str)
            .map(String::from);

        Ok(FetchedReleaseMeta {
            version,
            notes,
            release_url,
            download_url,
            file_name: spec.file_name,
            checksum_url,
            published_at,
            can_auto_install: spec.can_auto_install,
        })
    }

    async fn fetch_latest_via_redirect(
        &self,
        client: &reqwest::Client,
    ) -> Result<FetchedReleaseMeta, String> {
        let latest_url = format!("{}/latest", self.cfg.releases_base);
        let resp = client
            .get(&latest_url)
            .send()
            .await
            .map_err(|e| format_reqwest_error("回退访问 releases/latest 失败", &e))?;
        if !resp.status().is_success() {
            return Err(format!(
                "回退访问 releases/latest 失败（HTTP {}）",
                resp.status().as_u16()
            ));
        }
        let final_url = resp.url().as_str().to_string();
        let is_cdn_host = url::Url::parse(&final_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
            .is_some_and(|h| {
                h == "objects.githubusercontent.com" || h == "release-assets.githubusercontent.com"
            });
        if is_cdn_host || !is_allowed_download_url(&final_url, &self.cfg.releases_base) {
            return Err(format!("重定向地址不在官方白名单内: {final_url}"));
        }
        let tag_segment = final_url
            .rsplit("/tag/")
            .next()
            .filter(|s| *s != final_url.as_str())
            .map(|s| s.split(['?', '#']).next().unwrap_or(s).trim_end_matches('/'))
            .ok_or_else(|| format!("未能从重定向地址解析最新版本号: {final_url}"))?;
        let version = normalize_semver(tag_segment)
            .ok_or_else(|| format!("重定向 tag 版本格式非法: {tag_segment}"))?;
        let tag = format!("v{version}");
        let spec = platform_asset_spec(&version);
        Ok(FetchedReleaseMeta {
            version,
            notes: None,
            release_url: format!("{}/tag/{tag}", self.cfg.releases_base),
            download_url: format!("{}/download/{}/{}", self.cfg.releases_base, tag, spec.file_name),
            file_name: spec.file_name,
            checksum_url: format!(
                "{}/download/{}/{}",
                self.cfg.releases_base, tag, spec.checksum_file
            ),
            published_at: None,
            can_auto_install: spec.can_auto_install,
        })
    }

    /// 启动异步下载 + SHA-256 校验 + 平台原生安装重启流程。
    pub async fn start_install(self: &Arc<Self>) -> Result<UpdateSnapshot, String> {
        {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(
                guard.state.as_str(),
                "downloading" | "verifying" | "installing"
            ) {
                return Ok(guard.clone());
            }
        }

        if self
            .install_in_flight
            .compare_exchange(
                false,
                true,
                AtomicOrdering::AcqRel,
                AtomicOrdering::Acquire,
            )
            .is_err()
        {
            return Ok(self.snapshot());
        }
        let install_guard = InstallInFlightGuard {
            flag: Arc::clone(&self.install_in_flight),
        };

        {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(
                guard.state.as_str(),
                "downloading" | "verifying" | "installing"
            ) {
                return Ok(guard.clone());
            }
        }

        let snap = {
            let cur = self.snapshot();
            if cur.download_url.is_none() || cur.latest_version.is_none() {
                self.check_for_update(true).await
            } else {
                cur
            }
        };

        if let Some(err) = snap.error.as_deref()
            && snap.download_url.is_none()
        {
            return Err(err.to_string());
        }
        let version = snap
            .latest_version
            .clone()
            .ok_or_else(|| "尚未检测到可安装的新版本".to_string())?;
        if !is_version_below(&self.cfg.current_version, &version) {
            return Err(format!(
                "当前版本 v{} 已不低于目标版本 v{}，禁止降级或同版本重复安装",
                self.cfg.current_version, version
            ));
        }
        if !snap.can_auto_install && !self.cfg.dry_run {
            return Err("当前平台不支持自动覆盖安装，请点击 GitHub 链接手动下载更新".to_string());
        }
        let download_url = snap
            .download_url
            .clone()
            .ok_or_else(|| "缺少更新包下载地址".to_string())?;
        let checksum_url = snap
            .checksum_url
            .clone()
            .ok_or_else(|| "缺少更新包校验和地址".to_string())?;
        let file_name = snap
            .file_name
            .clone()
            .ok_or_else(|| "缺少更新包文件名".to_string())?;

        if !is_safe_asset_file_name(&file_name) {
            return Err("更新包文件名非法，已中止安装".to_string());
        }
        if !is_allowed_download_url(&download_url, &self.cfg.releases_base)
            || !is_allowed_download_url(&checksum_url, &self.cfg.releases_base)
        {
            return Err("更新下载地址不在官方 GitHub 白名单内，已中止安装".to_string());
        }

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.state = "downloading".to_string();
            guard.downloaded_bytes = 0;
            guard.total_bytes = None;
            guard.error = None;
        }

        let this = Arc::clone(self);
        tokio::spawn(async move {
            let _guard = install_guard;
            if let Err(err) = this
                .run_download_verify_install(&version, &file_name, &download_url, &checksum_url)
                .await
            {
                let mut guard = this.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.state = "error".to_string();
                guard.error = Some(err);
            }
        });

        Ok(self.snapshot())
    }

    async fn run_download_verify_install(
        &self,
        version: &str,
        file_name: &str,
        download_url: &str,
        checksum_url: &str,
    ) -> Result<(), String> {
        if !is_safe_asset_file_name(file_name) {
            return Err("更新包文件名非法，已中止安装".to_string());
        }
        let client = build_http_client(300, &self.cfg.releases_base)?;
        let temp_dir = create_secure_update_temp_dir(version)?;
        let dest_path = temp_dir.join(file_name);

        let res = async {
            let resp = client
                .get(download_url)
                .send()
                .await
                .map_err(|e| format_reqwest_error("下载更新包失败", &e))?;
            if !resp.status().is_success() {
                return Err(format!(
                    "下载更新包失败（HTTP {}）",
                    resp.status().as_u16()
                ));
            }
            if !is_allowed_download_url(resp.url().as_str(), &self.cfg.releases_base) {
                return Err("下载重定向至未信任域名，已中止更新".to_string());
            }
            let total = resp.content_length();
            if total.is_some_and(|n| n > MAX_UPDATE_BYTES) {
                return Err("更新包体积超出安全上限，已中止下载".to_string());
            }
            {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.total_bytes = total;
            }

            let mut file = tokio::fs::File::create(&dest_path)
                .await
                .map_err(|e| format!("创建临时安装包文件失败: {e}"))?;
            let mut hasher = Sha256::new();
            let mut downloaded: u64 = 0;
            let mut stream = resp.bytes_stream();
            while let Some(chunk_res) = stream.next().await {
                let chunk = chunk_res.map_err(|e| format!("读取更新包数据流失败: {e}"))?;
                downloaded = downloaded.saturating_add(chunk.len() as u64);
                if downloaded > MAX_UPDATE_BYTES {
                    return Err("更新包下载字节数超出安全上限，已中止".to_string());
                }
                hasher.update(&chunk);
                file.write_all(&chunk)
                    .await
                    .map_err(|e| format!("写入更新包失败: {e}"))?;
                if let Ok(mut guard) = self.state.lock() {
                    guard.downloaded_bytes = downloaded;
                }
            }
            file.flush()
                .await
                .map_err(|e| format!("落盘更新包失败: {e}"))?;
            drop(file);

            {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.state = "verifying".to_string();
            }
            let actual_sha = format!("{:x}", hasher.finalize());

            let sums_resp = client
                .get(checksum_url)
                .send()
                .await
                .map_err(|e| format_reqwest_error("拉取校验和文件失败", &e))?;
            if !sums_resp.status().is_success() {
                return Err(format!(
                    "拉取校验和文件失败（HTTP {}），已中止安装",
                    sums_resp.status().as_u16()
                ));
            }
            if !is_allowed_download_url(sums_resp.url().as_str(), &self.cfg.releases_base) {
                return Err("校验和文件重定向至未信任域名，已中止更新".to_string());
            }
            let sums_bytes =
                read_bounded_bytes(sums_resp, MAX_CHECKSUM_BYTES, "校验和文件").await?;
            let sums_text = String::from_utf8(sums_bytes)
                .map_err(|_| "校验和文件不是合法 UTF-8 文本，已中止安装".to_string())?;
            let expected_sha = parse_sha256sums_entry(&sums_text, file_name).ok_or_else(|| {
                format!("校验和文件中未找到 {file_name} 的 SHA-256 记录，已中止安装")
            })?;
            if actual_sha != expected_sha {
                return Err(format!(
                    "SHA-256 校验失败（期望 {expected_sha}，实际 {actual_sha}），已清理损坏文件"
                ));
            }

            {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.state = "installing".to_string();
            }

            if self.cfg.dry_run {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.state = "installed_dry_run".to_string();
                return Ok(());
            }

            launch_platform_installer(&dest_path, &temp_dir)
        }
        .await;

        if res.is_err() || self.cfg.dry_run {
            let _ = std::fs::remove_dir_all(&temp_dir);
        }
        res
    }
}

#[cfg(windows)]
fn launch_platform_installer(setup_path: &Path, temp_dir: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const ERROR_ACCESS_DENIED: i32 = 5;

    const SCRIPT: &str = "\
Start-Sleep -Milliseconds 350; \
$setup = $env:NEXUS_UPD_SETUP; \
$dir = $env:NEXUS_UPD_DIR; \
$tmp = $env:NEXUS_UPD_TEMP; \
Remove-Item Env:NEXUS_UPD_SETUP,Env:NEXUS_UPD_DIR,Env:NEXUS_UPD_TEMP -ErrorAction SilentlyContinue; \
try { \
  $argStr = '/S /D=' + $dir; \
  $p = Start-Process -FilePath $setup -ArgumentList $argStr -PassThru -Wait; \
  if ($p -and $p.ExitCode -eq 0) { \
    $app = Join-Path $dir 'nexus-mcp.exe'; \
    if (Test-Path -LiteralPath $app) { \
      Start-Process -FilePath $app -WorkingDirectory $dir \
    } \
  } \
} finally { \
  if ($tmp) { Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue } \
}";

    let cur_exe = std::env::current_exe().map_err(|e| format!("定位当前程序路径失败: {e}"))?;
    let install_dir = cur_exe
        .parent()
        .ok_or_else(|| "定位安装目录失败".to_string())?;
    let raw_install_dir = install_dir.to_string_lossy();
    let install_dir_owned: std::borrow::Cow<'_, str> =
        if let Some(unc_tail) = raw_install_dir.strip_prefix(r"\\?\UNC\") {
            std::borrow::Cow::Owned(format!(r"\\{unc_tail}"))
        } else {
            std::borrow::Cow::Borrowed(
                raw_install_dir
                    .strip_prefix(r"\\?\")
                    .unwrap_or(&raw_install_dir),
            )
        };
    let install_dir_str = install_dir_owned.as_ref();
    let setup_str = setup_path.to_string_lossy();
    let temp_str = temp_dir.to_string_lossy();
    if install_dir_str.is_empty()
        || setup_str.is_empty()
        || temp_str.is_empty()
        || install_dir_str.contains(['\0', '\r', '\n', '"'])
        || setup_str.contains(['\0', '\r', '\n', '"'])
        || temp_str.contains(['\0', '\r', '\n', '"'])
    {
        return Err("安装路径包含非法控制字符，已中止自动升级".to_string());
    }

    let ps_exe = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .map(|root| {
            root.join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe")
        })
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("powershell.exe"));

    let build_cmd = |allow_breakaway: bool| -> Command {
        let mut cmd = Command::new(&ps_exe);
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            SCRIPT,
        ])
        .env("NEXUS_UPD_SETUP", setup_path)
        .env("NEXUS_UPD_DIR", install_dir_str)
        .env("NEXUS_UPD_TEMP", temp_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        let flags = if allow_breakaway {
            CREATE_BREAKAWAY_FROM_JOB | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW
        } else {
            CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW
        };
        cmd.creation_flags(flags);
        cmd
    };

    match build_cmd(true).spawn() {
        Ok(_) => Ok(()),
        Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED) => build_cmd(false)
            .spawn()
            .map(|_| ())
            .map_err(|err| format!("拉起 Windows 安装程序失败: {err}")),
        Err(e) => Err(format!("拉起 Windows 安装程序失败: {e}")),
    }
}

#[cfg(target_os = "macos")]
fn resolve_macos_app_bundle() -> std::path::PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            if anc.extension().and_then(|e| e.to_str()) == Some("app") {
                return anc.to_path_buf();
            }
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    std::path::PathBuf::from(home)
        .join("Applications")
        .join("Nexus MCP.app")
}

#[cfg(target_os = "macos")]
fn launch_platform_installer(zip_path: &Path, temp_dir: &Path) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::unix::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    const SCRIPT: &str = r#"set -eu
ZIP_PATH="$1"
TMP_DIR="$2"
DEST_APP="$3"
DEST_PARENT="$4"
APP_NAME="$5"
STAGED="${DEST_PARENT}/.${APP_NAME}.new.$$"
PREV="${DEST_PARENT}/.${APP_NAME}.prev.$$"
trap 'rm -rf "$TMP_DIR" "$STAGED"' EXIT
sleep 0.35
EXTRACT="${TMP_DIR}/extracted"
mkdir -p "$EXTRACT" "$DEST_PARENT"
ditto -x -k "$ZIP_PATH" "$EXTRACT"
SRC="${EXTRACT}/Nexus MCP.app"
[ -d "$SRC" ] || exit 1
CTRL="${HOME:-/tmp}/Library/Application Support/nexus-mcp/.tray-control.json"
if [ -f "$CTRL" ]; then
  P="$(sed -n 's/.*"port"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$CTRL" | head -n 1)"
  T="$(sed -n 's/.*"token"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$CTRL" | head -n 1)"
  PID="$(sed -n 's/.*"pid"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$CTRL" | head -n 1)"
  if [ -n "$P" ] && [ -n "$T" ]; then
    curl -fsS -m 3 -X POST -H "Content-Type: application/json" -H "X-Tray-Token: $T" -d '{"includeTunnel":false}' "http://127.0.0.1:${P}/quit" >/dev/null 2>&1 || true
  fi
  if [ -n "$PID" ]; then
    i=0
    while [ "$i" -lt 25 ] && kill -0 "$PID" 2>/dev/null; do /bin/sleep 0.2; i=$((i+1)); done
  fi
fi
rm -rf "$STAGED" "$PREV"
ditto "$SRC" "$STAGED"
if [ -d "$DEST_APP" ]; then
  mv "$DEST_APP" "$PREV"
fi
if ! mv "$STAGED" "$DEST_APP"; then
  rm -rf "$STAGED"
  if [ -d "$PREV" ]; then
    mv "$PREV" "$DEST_APP" || true
  fi
  exit 1
fi
rm -rf "$PREV"
xattr -dr com.apple.quarantine "$DEST_APP" >/dev/null 2>&1 || true
open "$DEST_APP"
"#;

    let dest_app = resolve_macos_app_bundle();
    let dest_parent = dest_app
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("/Applications"));
    let app_name = dest_app
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "Nexus MCP.app".to_string());
    if !is_safe_asset_file_name(&app_name) {
        return Err("应用包名称非法，已中止自动升级".to_string());
    }

    Command::new("/bin/sh")
        .args([
            OsStr::new("-c"),
            OsStr::new(SCRIPT),
            OsStr::new("nexus-updater"),
            zip_path.as_os_str(),
            temp_dir.as_os_str(),
            dest_app.as_os_str(),
            dest_parent.as_os_str(),
            OsStr::new(&app_name),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("拉起 macOS 更新脚本失败: {e}"))?;
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn launch_platform_installer(pkg_path: &Path, temp_dir: &Path) -> Result<(), String> {
    use std::ffi::OsStr;
    #[cfg(unix)]
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    const SCRIPT: &str = r#"set -eu
PKG_PATH="$1"
TMP_DIR="$2"
INSTALL_DIR="$3"
STAGED_APP="${INSTALL_DIR}/.nexus-mcp.new.$$"
STAGED_SRV="${INSTALL_DIR}/.nexus-server.new.$$"
trap 'rm -rf "$TMP_DIR" "$STAGED_APP" "$STAGED_SRV"' EXIT
sleep 0.35
EXTRACT="${TMP_DIR}/extracted"
mkdir -p "$EXTRACT"
tar -xzf "$PKG_PATH" -C "$EXTRACT"
[ -f "$EXTRACT/nexus-mcp" ] && [ -f "$EXTRACT/nexus-server" ] || exit 1
CTRL="${INSTALL_DIR}/.tray-control.json"
if [ -f "$CTRL" ]; then
  P="$(sed -n 's/.*"port"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$CTRL" | head -n 1)"
  T="$(sed -n 's/.*"token"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$CTRL" | head -n 1)"
  PID="$(sed -n 's/.*"pid"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$CTRL" | head -n 1)"
  if [ -n "$P" ] && [ -n "$T" ]; then
    curl -fsS -m 3 -X POST -H "Content-Type: application/json" -H "X-Tray-Token: $T" -d '{"includeTunnel":false}' "http://127.0.0.1:${P}/quit" >/dev/null 2>&1 || true
  fi
  if [ -n "$PID" ]; then
    i=0
    while [ "$i" -lt 25 ] && kill -0 "$PID" 2>/dev/null; do sleep 0.2; i=$((i+1)); done
  fi
fi
cp -f "$EXTRACT/nexus-mcp" "$STAGED_APP"
cp -f "$EXTRACT/nexus-server" "$STAGED_SRV"
chmod 755 "$STAGED_APP" "$STAGED_SRV"
mv -f "$STAGED_APP" "${INSTALL_DIR}/nexus-mcp"
mv -f "$STAGED_SRV" "${INSTALL_DIR}/nexus-server"
nohup "${INSTALL_DIR}/nexus-mcp" >/dev/null 2>&1 &
"#;

    if !is_linux_desktop_install() {
        return Err("Linux 无头模式请直接使用 GitHub 链接下载解压替换".to_string());
    }
    let cur_exe = std::env::current_exe().map_err(|e| format!("定位当前程序路径失败: {e}"))?;
    let install_dir = cur_exe
        .parent()
        .ok_or_else(|| "定位安装目录失败".to_string())?;

    let mut cmd = Command::new("/bin/sh");
    cmd.args([
        OsStr::new("-c"),
        OsStr::new(SCRIPT),
        OsStr::new("nexus-updater"),
        pkg_path.as_os_str(),
        temp_dir.as_os_str(),
        install_dir.as_os_str(),
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    #[cfg(unix)]
    cmd.process_group(0);
    cmd.spawn()
        .map_err(|e| format!("拉起 Linux 桌面更新脚本失败: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::http::StatusCode;
    use axum::response::{IntoResponse, Redirect};
    use axum::routing::get;
    use serde_json::json;
    use tokio::net::TcpListener;

    #[test]
    fn semver_parsing_and_ordering() {
        assert_eq!(normalize_semver("v2.1.0"), Some("2.1.0".to_string()));
        assert_eq!(
            normalize_semver("2.2.0-alpha.1"),
            Some("2.2.0-alpha.1".to_string())
        );
        assert_eq!(normalize_semver(""), None);
        assert_eq!(normalize_semver("2.1"), None);
        assert_eq!(normalize_semver("2.1.0;rm"), None);

        assert_eq!(compare_semver("2.1.0", "v2.1.0"), Some(Ordering::Equal));
        assert!(is_version_below("2.1.0", "2.2.0"));
        assert!(is_version_below("2.2.0", "2.10.0"));
        assert!(is_version_below("2.1.0-alpha.1", "2.1.0"));
        assert!(is_version_below("2.1.0-alpha.2", "2.1.0-alpha.10"));
        assert!(is_version_below("2.1.0-alpha.1", "2.1.0-beta.1"));
        assert!(!is_version_below("2.2.0", "2.1.0"));
    }

    #[test]
    fn sha256sums_parser_matches_exact_filename() {
        let hash = "a".repeat(64);
        let text = format!("{hash}  nexus-mcp_2.2.0_x64-setup.exe\n{hash} *other.zip\n");
        assert_eq!(
            parse_sha256sums_entry(&text, "nexus-mcp_2.2.0_x64-setup.exe"),
            Some(hash.clone())
        );
        assert_eq!(parse_sha256sums_entry(&text, "other.zip"), Some(hash));
        assert_eq!(parse_sha256sums_entry(&text, "missing.exe"), None);
    }

    #[test]
    fn download_url_allowlist_and_asset_filename_validation() {
        let base = DEFAULT_RELEASES_BASE;
        // 放行官方仓库 releases 路径与精确 CDN 域名
        assert!(is_allowed_download_url(
            "https://github.com/eggacheb/nexus-mcp/releases/download/v2.2.0/nexus-mcp_2.2.0_x64-setup.exe",
            base
        ));
        assert!(is_allowed_download_url(
            "https://github.com/Eggacheb/Nexus-MCP/releases/tag/v2.2.0",
            base
        ));
        assert!(is_allowed_download_url(
            "https://objects.githubusercontent.com/github-production-release-asset-2e65be/12345/asset.exe",
            base
        ));
        assert!(is_allowed_download_url(
            "https://release-assets.githubusercontent.com/github-production-release-asset/12345/asset.exe",
            base
        ));

        // 拦截恶意仓库、非白名单 githubusercontent 子域、路径穿越、明文 HTTP 与 userinfo
        assert!(!is_allowed_download_url(
            "https://github.com/evil/repo/releases/download/v1.0.0/a.exe",
            base
        ));
        assert!(!is_allowed_download_url(
            "https://raw.githubusercontent.com/evil/repo/main/a.exe",
            base
        ));
        assert!(!is_allowed_download_url(
            "https://gist.githubusercontent.com/evil/123/raw/a.exe",
            base
        ));
        assert!(!is_allowed_download_url(
            "https://github.com/eggacheb/nexus-mcp/releases-evil/download/v1.0.0/a.exe",
            base
        ));
        assert!(!is_allowed_download_url(
            "https://github.com/eggacheb/nexus-mcp/releases/../evil/a.exe",
            base
        ));
        assert!(!is_allowed_download_url(
            "https://github.com/eggacheb/nexus-mcp/releases/%2e%2e/evil/a.exe",
            base
        ));
        assert!(!is_allowed_download_url(
            "http://github.com/eggacheb/nexus-mcp/releases/download/v2.2.0/a.exe",
            base
        ));
        assert!(!is_allowed_download_url(
            "https://user@github.com/eggacheb/nexus-mcp/releases/download/v2.2.0/a.exe",
            base
        ));
        assert!(!is_allowed_download_url(
            "https://github.com/evil/repo/releases/download/v1.0.0/a.exe",
            "https://github.com"
        ));

        // 自定义本地测试 releases_base 仅放行其路径前缀下级
        assert!(is_allowed_download_url(
            "http://127.0.0.1:8888/releases/download/v9.9.9/a.exe",
            "http://127.0.0.1:8888/releases"
        ));
        assert!(!is_allowed_download_url(
            "http://127.0.0.1:8888/other/a.exe",
            "http://127.0.0.1:8888/releases"
        ));

        // 更新包文件名防路径穿越校验
        assert!(is_safe_asset_file_name("nexus-mcp_2.2.0_x64-setup.exe"));
        assert!(is_safe_asset_file_name("nexus-mcp-2.2.0-darwin-arm64.zip"));
        assert!(!is_safe_asset_file_name(""));
        assert!(!is_safe_asset_file_name("."));
        assert!(!is_safe_asset_file_name(".."));
        assert!(!is_safe_asset_file_name("../evil.exe"));
        assert!(!is_safe_asset_file_name("dir/evil.exe"));
        assert!(!is_safe_asset_file_name("dir\\evil.exe"));
        assert!(!is_safe_asset_file_name("a..b.exe"));
        assert!(!is_safe_asset_file_name("C:evil.exe"));
    }

    async fn spawn_mock_release_server(
        tamper_payload: bool,
        rate_limit_api: bool,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let spec = platform_asset_spec("9.9.9");
        let good_payload = b"nexus-mcp-mock-installer-v9.9.9-binary".to_vec();
        let expected_sha = format!("{:x}", Sha256::digest(&good_payload));
        let served_payload = if tamper_payload {
            b"tampered-corrupted-binary".to_vec()
        } else {
            good_payload
        };
        let sums_body = format!("{expected_sha}  {}\n", spec.file_name);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");
        let dl_url = format!("{base}/releases/download/v9.9.9/{}", spec.file_name);
        let sum_url = format!("{base}/releases/download/v9.9.9/{}", spec.checksum_file);
        let tag_url = format!("{base}/releases/tag/v9.9.9");
        let fname = spec.file_name.clone();
        let sname = spec.checksum_file.clone();

        let app = Router::new()
            .route(
                "/api/latest",
                get(move || {
                    let dl_url = dl_url.clone();
                    let sum_url = sum_url.clone();
                    let tag_url = tag_url.clone();
                    let fname = fname.clone();
                    let sname = sname.clone();
                    async move {
                        if rate_limit_api {
                            return (StatusCode::FORBIDDEN, "rate limited").into_response();
                        }
                        axum::Json(json!({
                            "tag_name": "v9.9.9",
                            "html_url": tag_url,
                            "body": "Mock release 9.9.9 notes",
                            "published_at": "2026-12-30T00:00:00Z",
                            "assets": [
                                { "name": fname, "browser_download_url": dl_url },
                                { "name": sname, "browser_download_url": sum_url }
                            ]
                        }))
                        .into_response()
                    }
                }),
            )
            .route(
                "/releases/latest",
                get(|| async { Redirect::temporary("/releases/tag/v9.9.9") }),
            )
            .route("/releases/tag/v9.9.9", get(|| async { "ok" }))
            .route(
                &format!("/releases/download/v9.9.9/{}", spec.file_name),
                get(move || {
                    let body = served_payload.clone();
                    async move { body }
                }),
            )
            .route(
                &format!("/releases/download/v9.9.9/{}", spec.checksum_file),
                get(move || {
                    let body = sums_body.clone();
                    async move { body }
                }),
            );

        let jh = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (base, jh)
    }

    #[tokio::test]
    async fn updater_end_to_end_check_download_sha256_and_dry_run_install() {
        let (base, jh) = spawn_mock_release_server(false, false).await;
        let mgr = Arc::new(UpdaterManager::with_config(UpdaterConfig {
            current_version: "2.1.0".to_string(),
            api_url: format!("{base}/api/latest"),
            releases_base: format!("{base}/releases"),
            dry_run: true,
        }));

        let checked = mgr.check_for_update(true).await;
        assert_eq!(checked.state, "available");
        assert!(checked.has_update);
        assert_eq!(checked.latest_version.as_deref(), Some("9.9.9"));
        assert_eq!(
            checked.release_notes.as_deref(),
            Some("Mock release 9.9.9 notes")
        );

        let _ = mgr.start_install().await.expect("start install");
        for _ in 0..80 {
            let s = mgr.snapshot();
            if s.state == "installed_dry_run" {
                assert!(s.downloaded_bytes > 0);
                assert!(s.error.is_none());
                jh.abort();
                return;
            }
            if s.state == "error" {
                panic!("unexpected updater error: {:?}", s.error);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        jh.abort();
        panic!("updater dry-run install timed out: {:?}", mgr.snapshot());
    }

    #[tokio::test]
    async fn updater_rejects_tampered_sha256_and_supports_rate_limit_redirect_fallback() {
        let (base, jh) = spawn_mock_release_server(true, true).await;
        let mgr = Arc::new(UpdaterManager::with_config(UpdaterConfig {
            current_version: "2.1.0".to_string(),
            api_url: format!("{base}/api/latest"),
            releases_base: format!("{base}/releases"),
            dry_run: true,
        }));

        let checked = mgr.check_for_update(true).await;
        assert_eq!(
            checked.state, "available",
            "API 403 限流时必须自动回退 releases/latest 重定向解析"
        );
        assert_eq!(checked.latest_version.as_deref(), Some("9.9.9"));

        let _ = mgr.start_install().await.expect("start install");
        for _ in 0..80 {
            let s = mgr.snapshot();
            if s.state == "error" {
                assert!(
                    s.error.as_deref().unwrap_or("").contains("SHA-256"),
                    "篡改包必须因 SHA-256 校验失败拦截: {:?}",
                    s.error
                );
                jh.abort();
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        jh.abort();
        panic!("expected SHA-256 mismatch error, got: {:?}", mgr.snapshot());
    }

    #[tokio::test]
    async fn start_install_rejects_downgrade_and_same_version() {
        let (base, jh) = spawn_mock_release_server(false, false).await;

        for current in ["9.9.9", "10.0.0"] {
            let mgr = Arc::new(UpdaterManager::with_config(UpdaterConfig {
                current_version: current.to_string(),
                api_url: format!("{base}/api/latest"),
                releases_base: format!("{base}/releases"),
                dry_run: true,
            }));

            let checked = mgr.check_for_update(true).await;
            assert_eq!(checked.state, "up_to_date");
            assert!(!checked.has_update);

            let err = mgr
                .start_install()
                .await
                .expect_err("最新版本不高于当前版本时必须拒绝安装");
            assert!(
                err.contains("禁止降级"),
                "预期返回明确降级拒绝错误，实际: {err}"
            );
            assert!(
                !mgr.install_in_flight.load(AtomicOrdering::Acquire),
                "拒绝后必须释放 install_in_flight 并发守卫"
            );
            assert_ne!(mgr.snapshot().state, "downloading");
        }

        jh.abort();
    }

    #[tokio::test]
    async fn start_install_deduplicates_concurrent_calls_and_blocks_untrusted_checksum_redirect() {
        use std::sync::atomic::AtomicUsize;

        let spec = platform_asset_spec("9.9.9");
        let good_payload = b"nexus-mcp-mock-concurrent-v9.9.9".to_vec();
        let expected_sha = format!("{:x}", Sha256::digest(&good_payload));
        let sums_body = format!("{expected_sha}  {}\n", spec.file_name);
        let dl_hits = Arc::new(AtomicUsize::new(0));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");
        let dl_url = format!("{base}/releases/download/v9.9.9/{}", spec.file_name);
        let sum_url = format!("{base}/releases/download/v9.9.9/{}", spec.checksum_file);
        let bad_sum_url = format!("{base}/releases/download/v9.9.9/bad-redirect-sums.txt");
        let tag_url = format!("{base}/releases/tag/v9.9.9");
        let fname = spec.file_name.clone();
        let sname = spec.checksum_file.clone();
        let dl_hits_srv = Arc::clone(&dl_hits);

        let app = Router::new()
            .route(
                "/api/latest",
                get(move || {
                    let dl_url = dl_url.clone();
                    let sum_url = sum_url.clone();
                    let tag_url = tag_url.clone();
                    let fname = fname.clone();
                    let sname = sname.clone();
                    async move {
                        tokio::time::sleep(Duration::from_millis(30)).await;
                        axum::Json(json!({
                            "tag_name": "v9.9.9",
                            "html_url": tag_url,
                            "assets": [
                                { "name": fname, "browser_download_url": dl_url },
                                { "name": sname, "browser_download_url": sum_url }
                            ]
                        }))
                    }
                }),
            )
            .route(
                &format!("/releases/download/v9.9.9/{}", spec.file_name),
                get(move || {
                    let body = good_payload.clone();
                    let hits = Arc::clone(&dl_hits_srv);
                    async move {
                        hits.fetch_add(1, AtomicOrdering::SeqCst);
                        body
                    }
                }),
            )
            .route(
                &format!("/releases/download/v9.9.9/{}", spec.checksum_file),
                get(move || {
                    let body = sums_body.clone();
                    async move { body }
                }),
            )
            .route(
                "/releases/download/v9.9.9/bad-redirect-sums.txt",
                get(|| async {
                    Redirect::temporary("https://raw.githubusercontent.com/evil/repo/main/SHA256SUMS.txt")
                }),
            );

        let jh = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        // 1. 并发双击 start_install（跨越 check_for_update().await）仅触发单次下载并释放守卫
        let mgr = Arc::new(UpdaterManager::with_config(UpdaterConfig {
            current_version: "2.1.0".to_string(),
            api_url: format!("{base}/api/latest"),
            releases_base: format!("{base}/releases"),
            dry_run: true,
        }));
        let (r1, r2) = tokio::join!(mgr.start_install(), mgr.start_install());
        assert!(r1.is_ok() && r2.is_ok());

        let mut finished = false;
        for _ in 0..80 {
            let s = mgr.snapshot();
            if s.state == "installed_dry_run"
                && !mgr.install_in_flight.load(AtomicOrdering::Acquire)
            {
                finished = true;
                break;
            }
            if s.state == "error" {
                jh.abort();
                panic!("unexpected concurrent updater error: {:?}", s.error);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(finished, "concurrent updater timed out: {:?}", mgr.snapshot());
        assert_eq!(
            dl_hits.load(AtomicOrdering::SeqCst),
            1,
            "并发双击 start_install 严禁拉起两份下载任务"
        );

        // 2. 校验和重定向至未信任域名（raw.githubusercontent.com）时必须在客户端重定向阶段即被拦截
        let err = mgr
            .run_download_verify_install(
                "9.9.9",
                &spec.file_name,
                &format!("{base}/releases/download/v9.9.9/{}", spec.file_name),
                &bad_sum_url,
            )
            .await
            .expect_err("校验和重定向至未信任域名必须被拦截");
        assert!(
            err.contains("白名单") || err.contains("未信任"),
            "预期重定向白名单拦截错误，实际: {err}"
        );

        jh.abort();
    }
}
