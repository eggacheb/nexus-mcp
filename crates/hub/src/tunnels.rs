//! 内置公网隧道单通道互斥编排器（`none` / `quick` / `tailscale` / `named`）与公网可达性探测。
//!
//! 100% 对齐 `crates/tray` 三色状态灯映射（`state: "up" | "down" | "connecting" | "unavailable" | "unconfigured"`）
//! 与 WebUI `AccessPage` 控制契约。

use std::collections::VecDeque;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::sync::RwLock;

use crate::config::{AppConfig, TunnelMode, save_config_to_path};
use crate::ingress::PROBE_HEADER_NAME;
use crate::log_store::LogStore;
use crate::oauth::now_ms;

pub const DEFAULT_METRICS_PORT: u16 = 20241;
pub const CLOUDFLARED_VERSION: &str = "2026.11.2";
pub const CLOUDFLARED_WIN_AMD64_URL: &str =
    "https://github.com/cloudflare/cloudflared/releases/download/2026.11.2/cloudflared-windows-amd64.exe";
pub const CLOUDFLARED_WIN_AMD64_SHA256: &str =
    "555b46c85582461d189cac30d14ad05480d612613801be9f110b8ce08c5b2113";
pub const CLOUDFLARED_DARWIN_ARM64_URL: &str =
    "https://github.com/cloudflare/cloudflared/releases/download/2026.11.2/cloudflared-darwin-arm64.tgz";
pub const CLOUDFLARED_DARWIN_ARM64_SHA256: &str =
    "8654fbdc9057f3e13e95f7892f417f8643113bee1b91ee2388fd0acb05210d55";

const TAIL_LINES: usize = 8;
const TAIL_BYTES: u64 = 4096;
const TAILSCALE_CACHE_TTL_MS: u64 = 3_000;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub struct TunnelOpError {
    pub bad_request: bool,
    pub message: String,
}

impl TunnelOpError {
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self {
            bad_request: true,
            message: msg.into(),
        }
    }

    pub fn runtime(msg: impl Into<String>) -> Self {
        Self {
            bad_request: false,
            message: msg.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TunnelStartResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tailscale_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TunnelProcessInfo {
    pub running: bool,
    pub managed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_exit_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_restarting: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tail: Vec<String>,
    pub cloudflared_path: String,
    pub config_path: String,
    pub exe_missing: bool,
    pub config_missing: bool,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct QuickTunnelInfo {
    pub running: bool,
    pub downloading: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tail: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TailscaleInfo {
    pub installed: bool,
    pub logged_in: bool,
    pub funnel_active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dns_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TunnelStatus {
    pub mode: String,
    pub state: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ephemeral: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process: Option<TunnelProcessInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quick: Option<QuickTunnelInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tailscale: Option<TailscaleInfo>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub ms: u64,
}

#[derive(Debug, Clone)]
pub struct MetricsProbe {
    pub ok: bool,
    pub ready_connections: u64,
    pub error: Option<String>,
}

fn configure_hidden_command(cmd: &mut Command) {
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = cmd;
}

fn home_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(p) = std::env::var("USERPROFILE")
            && !p.trim().is_empty()
        {
            return PathBuf::from(p);
        }
    }
    if let Ok(p) = std::env::var("HOME")
        && !p.trim().is_empty()
    {
        return PathBuf::from(p);
    }
    PathBuf::from(".")
}

pub fn default_cloudflared_cache_dir() -> PathBuf {
    if let Ok(ov) = std::env::var("NEXUS_CLOUDFLARED_CACHE_DIR")
        && !ov.trim().is_empty()
    {
        return PathBuf::from(ov.trim());
    }
    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA")
            && !local.trim().is_empty()
        {
            return PathBuf::from(local).join("nexus-mcp").join("bin");
        }
        home_dir().join("AppData").join("Local").join("nexus-mcp").join("bin")
    }
    #[cfg(target_os = "macos")]
    {
        home_dir()
            .join("Library")
            .join("Application Support")
            .join("nexus-mcp")
            .join("bin")
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        home_dir()
            .join(".local")
            .join("share")
            .join("nexus-mcp")
            .join("bin")
    }
}

fn cloudflared_bin_name() -> &'static str {
    if cfg!(windows) {
        "cloudflared.exe"
    } else {
        "cloudflared"
    }
}

fn resolve_cloudflared_binary(config: &AppConfig) -> Option<PathBuf> {
    if let Ok(ov) = std::env::var("NEXUS_QUICK_TUNNEL_EXE")
        && !ov.trim().is_empty()
    {
        let p = PathBuf::from(ov.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(ref tun) = config.tunnel
        && let Some(ref cfg_path) = tun.cloudflared_path
        && !cfg_path.trim().is_empty()
    {
        let p = PathBuf::from(cfg_path.trim());
        if p.is_file() {
            return Some(p);
        }
    }

    if std::env::var("NEXUS_CLOUDFLARED_SKIP_SYSTEM").ok().as_deref() != Some("1") {
        let mut candidates: Vec<PathBuf> = Vec::new();
        #[cfg(windows)]
        {
            let pf86 = std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into());
            let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
            candidates.push(PathBuf::from(pf86).join("cloudflared").join(cloudflared_bin_name()));
            candidates.push(PathBuf::from(pf).join("cloudflared").join(cloudflared_bin_name()));
        }
        #[cfg(target_os = "macos")]
        {
            candidates.push(PathBuf::from("/opt/homebrew/bin/cloudflared"));
            candidates.push(PathBuf::from("/usr/local/bin/cloudflared"));
        }
        if let Some(path_os) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_os) {
                if !dir.as_os_str().is_empty() {
                    candidates.push(dir.join(cloudflared_bin_name()));
                }
            }
        }
        for c in candidates {
            if c.is_file() {
                return Some(c);
            }
        }
    }

    let cached = default_cloudflared_cache_dir().join(cloudflared_bin_name());
    if cached.is_file() {
        return Some(cached);
    }
    None
}

async fn download_cloudflared(logs: &LogStore) -> Result<PathBuf, String> {
    let custom_url = std::env::var("NEXUS_CLOUDFLARED_DOWNLOAD_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if cfg!(target_os = "macos") && std::env::consts::ARCH != "aarch64" && custom_url.is_none() {
        return Err(format!(
            "内置按需下载仅提供 macOS Apple Silicon (arm64) 版 cloudflared（当前架构：{}）；请先通过 brew install cloudflared 安装。",
            std::env::consts::ARCH
        ));
    }
    if !cfg!(windows) && !cfg!(target_os = "macos") && custom_url.is_none() {
        return Err("Linux 环境请先安装 cloudflared（或放到 PATH 中）后再开启临时隧道".to_string());
    }

    let (default_url, default_sha) = if cfg!(target_os = "macos") {
        (CLOUDFLARED_DARWIN_ARM64_URL, CLOUDFLARED_DARWIN_ARM64_SHA256)
    } else {
        (CLOUDFLARED_WIN_AMD64_URL, CLOUDFLARED_WIN_AMD64_SHA256)
    };
    let url = custom_url.unwrap_or_else(|| default_url.to_string());
    let expected_sha = std::env::var("NEXUS_CLOUDFLARED_SHA256")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_sha.to_string());

    let target = default_cloudflared_cache_dir().join(cloudflared_bin_name());
    let Some(dir) = target.parent() else {
        return Err("无法解析 cloudflared 缓存目录".to_string());
    };
    fs::create_dir_all(dir).map_err(|e| format!("创建 cloudflared 缓存目录失败: {e}"))?;

    logs.info(
        "quick_tunnel.download_start",
        &[("version", json!(CLOUDFLARED_VERSION))],
    );

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| format!("构建下载客户端失败: {e}"))?;
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("下载 cloudflared 失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("下载 cloudflared 失败：HTTP {}", resp.status().as_u16()));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("读取 cloudflared 下载流失败: {e}"))?;

    let is_tgz = url.ends_with(".tgz") || url.ends_with(".tar.gz");
    if is_tgz {
        let tmp_dir = dir.join(format!(".cloudflared-extract-{}-{}", std::process::id(), now_ms()));
        fs::create_dir_all(&tmp_dir).map_err(|e| format!("创建临时解压目录失败: {e}"))?;
        let archive = tmp_dir.join("cloudflared.tgz");
        let res: Result<PathBuf, String> = async {
            fs::write(&archive, &bytes).map_err(|e| format!("写入临时归档失败: {e}"))?;
            let mut cmd = Command::new("tar");
            cmd.args([
                "-xzf",
                &archive.to_string_lossy(),
                "-C",
                &tmp_dir.to_string_lossy(),
                "cloudflared",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
            configure_hidden_command(&mut cmd);
            let out = tokio::time::timeout(Duration::from_secs(60), cmd.output())
                .await
                .map_err(|_| "解压 cloudflared 超时".to_string())?
                .map_err(|e| format!("调用 tar 解压失败: {e}"))?;
            if !out.status.success() {
                let err_txt = String::from_utf8_lossy(&out.stderr);
                return Err(format!("解压 cloudflared 失败: {}", err_txt.trim()));
            }
            let extracted = tmp_dir.join("cloudflared");
            let bin_bytes = fs::read(&extracted).map_err(|e| format!("读取解压产物失败: {e}"))?;
            let mut hasher = Sha256::new();
            hasher.update(&bin_bytes);
            let actual_sha = format!("{:x}", hasher.finalize());
            if actual_sha != expected_sha {
                return Err(format!(
                    "cloudflared 校验和不符（期望 {}…，实际 {}…），已拒绝落盘",
                    &expected_sha[..expected_sha.len().min(12)],
                    &actual_sha[..actual_sha.len().min(12)]
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&extracted, fs::Permissions::from_mode(0o755));
            }
            fs::rename(&extracted, &target).map_err(|e| format!("落盘 cloudflared 失败: {e}"))?;
            logs.info("quick_tunnel.download_ok", &[("bytes", json!(bin_bytes.len()))]);
            Ok(target.clone())
        }
        .await;
        let _ = fs::remove_dir_all(&tmp_dir);
        return res;
    }

    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let actual_sha = format!("{:x}", hasher.finalize());
    if actual_sha != expected_sha {
        return Err(format!(
            "cloudflared 校验和不符（期望 {}…，实际 {}…），已拒绝落盘",
            &expected_sha[..expected_sha.len().min(12)],
            &actual_sha[..actual_sha.len().min(12)]
        ));
    }

    let tmp_path = dir.join(format!(
        ".cloudflared.tmp.{}.{}",
        std::process::id(),
        now_ms()
    ));
    fs::write(&tmp_path, &bytes).map_err(|e| format!("写入 cloudflared 临时文件失败: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o755));
    }
    if let Err(e) = fs::rename(&tmp_path, &target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("原子落盘 cloudflared 失败: {e}"));
    }
    logs.info("quick_tunnel.download_ok", &[("bytes", json!(bytes.len()))]);
    Ok(target)
}

fn read_logfile_tail(path: &Path) -> Vec<String> {
    let Ok(meta) = fs::metadata(path) else {
        return Vec::new();
    };
    let size = meta.len();
    if size == 0 {
        return Vec::new();
    }
    let start = size.saturating_sub(TAIL_BYTES);
    let Ok(mut file) = fs::File::open(path) else {
        return Vec::new();
    };
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let lines: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    let skip = lines.len().saturating_sub(TAIL_LINES);
    lines.into_iter().skip(skip).collect()
}

/// 探测本机 cloudflared metrics `/ready`（直连 127.0.0.1 TCP，绕过任何系统代理）。
pub async fn probe_cloudflared_metrics(port: u16) -> MetricsProbe {
    let addr = format!("127.0.0.1:{port}");
    let connect_fut = TcpStream::connect(&addr);
    let Ok(Ok(mut stream)) = tokio::time::timeout(Duration::from_millis(800), connect_fut).await
    else {
        return MetricsProbe {
            ok: false,
            ready_connections: 0,
            error: Some("连接 metrics 端口超时或未监听".to_string()),
        };
    };

    let req = format!(
        "GET /ready HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(req.as_bytes()).await.is_err() {
        return MetricsProbe {
            ok: false,
            ready_connections: 0,
            error: Some("写入 metrics 请求失败".to_string()),
        };
    }

    let mut raw = vec![0u8; 4096];
    let Ok(Ok(n)) = tokio::time::timeout(Duration::from_millis(800), stream.read(&mut raw)).await
    else {
        return MetricsProbe {
            ok: false,
            ready_connections: 0,
            error: Some("读取 metrics 响应超时".to_string()),
        };
    };
    let text = String::from_utf8_lossy(&raw[..n]);
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return MetricsProbe {
            ok: false,
            ready_connections: 0,
            error: Some("metrics 响应格式无效".to_string()),
        };
    };
    let code = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if code != 200 && code != 503 {
        return MetricsProbe {
            ok: false,
            ready_connections: 0,
            error: Some(format!("HTTP {code}")),
        };
    }
    if let Ok(val) = serde_json::from_str::<Value>(body.trim())
        && let Some(rc) = val.get("readyConnections").and_then(Value::as_u64)
    {
        return MetricsProbe {
            ok: true,
            ready_connections: rc,
            error: None,
        };
    }
    if code == 200 {
        return MetricsProbe {
            ok: true,
            ready_connections: 0,
            error: None,
        };
    }
    MetricsProbe {
        ok: false,
        ready_connections: 0,
        error: Some("HTTP 503".to_string()),
    }
}

/// 一次性手动探测公网入口 `/health`（携带进程内随机 `X-Nexus-Probe` 头穿透 google 门禁）。
pub async fn probe_public_tunnel(target_url: Option<&str>, probe_token: &str) -> ProbeResult {
    let Some(raw) = target_url.map(str::trim).filter(|s| !s.is_empty()) else {
        return ProbeResult {
            ok: false,
            status: None,
            error: Some("当前没有可用的公网隧道地址".to_string()),
            ms: 0,
        };
    };
    let started = Instant::now();
    let endpoint = format!("{}/health", raw.trim_end_matches('/'));
    let client = match reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return ProbeResult {
                ok: false,
                status: None,
                error: Some(e.to_string()),
                ms: started.elapsed().as_millis() as u64,
            };
        }
    };

    let mut req = client.get(&endpoint);
    if !probe_token.is_empty() {
        req = req.header(PROBE_HEADER_NAME, probe_token);
    }
    match req.send().await {
        Ok(resp) => {
            let code = resp.status().as_u16();
            let ms = started.elapsed().as_millis() as u64;
            if code == 200 {
                ProbeResult {
                    ok: true,
                    status: Some(code),
                    error: None,
                    ms,
                }
            } else {
                ProbeResult {
                    ok: false,
                    status: Some(code),
                    error: Some(format!("HTTP {code}")),
                    ms,
                }
            }
        }
        Err(e) => ProbeResult {
            ok: false,
            status: None,
            error: Some(e.to_string()),
            ms: started.elapsed().as_millis() as u64,
        },
    }
}

async fn is_external_cloudflared_running() -> bool {
    if std::env::var("NEXUS_TUNNEL_EXTERNAL")
        .ok()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("off"))
    {
        return false;
    }
    #[cfg(windows)]
    {
        let mut cmd = Command::new("tasklist");
        cmd.args([
            "/FI",
            "IMAGENAME eq cloudflared.exe",
            "/FO",
            "CSV",
            "/NH",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
        configure_hidden_command(&mut cmd);
        if let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(3), cmd.output()).await {
            return String::from_utf8_lossy(&out.stdout)
                .to_ascii_lowercase()
                .contains("cloudflared.exe");
        }
        false
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("pgrep");
        cmd.args(["-x", "cloudflared"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(3), cmd.output()).await {
            return out.status.success() && !String::from_utf8_lossy(&out.stdout).trim().is_empty();
        }
        false
    }
}

// ============================================================================
// Quick Tunnel State
// ============================================================================

struct QuickInner {
    child: Option<Child>,
    downloading: bool,
    pid: Option<u32>,
    url: Option<String>,
    error: Option<String>,
    tail: VecDeque<String>,
    binary_path: Option<String>,
}

struct QuickManager {
    inner: Arc<Mutex<QuickInner>>,
    logs: Arc<LogStore>,
}

impl QuickManager {
    fn new(logs: Arc<LogStore>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(QuickInner {
                child: None,
                downloading: false,
                pid: None,
                url: None,
                error: None,
                tail: VecDeque::with_capacity(TAIL_LINES + 1),
                binary_path: None,
            })),
            logs,
        }
    }

    fn refresh_liveness(&self) {
        if let Ok(mut g) = self.inner.lock()
            && let Some(ref mut child) = g.child
            && let Ok(Some(status)) = child.try_wait()
        {
            g.child = None;
            g.pid = None;
            g.url = None;
            if g.error.is_none() && !status.success() {
                g.error = Some(format!("cloudflared 已退出 ({status})"));
            }
        }
    }

    fn info(&self) -> QuickTunnelInfo {
        self.refresh_liveness();
        let Ok(g) = self.inner.lock() else {
            return QuickTunnelInfo::default();
        };
        QuickTunnelInfo {
            running: g.child.is_some(),
            downloading: g.downloading,
            pid: g.pid,
            url: g.url.clone(),
            error: g.error.clone(),
            tail: g.tail.iter().cloned().collect(),
            binary_path: g.binary_path.clone(),
        }
    }

    fn current_url(&self) -> Option<String> {
        self.refresh_liveness();
        self.inner
            .lock()
            .ok()
            .and_then(|g| if g.child.is_some() { g.url.clone() } else { None })
    }

    fn is_running(&self) -> bool {
        self.refresh_liveness();
        self.inner.lock().map(|g| g.child.is_some()).unwrap_or(false)
    }

    async fn stop(&self) {
        let child_opt = self.inner.lock().ok().and_then(|mut g| {
            g.url = None;
            g.pid = None;
            g.downloading = false;
            g.child.take()
        });
        if let Some(mut child) = child_opt {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
        }
    }

    async fn stop_fast(&self) {
        let child_opt = self.inner.lock().ok().and_then(|mut g| {
            g.url = None;
            g.pid = None;
            g.downloading = false;
            g.child.take()
        });
        if let Some(mut child) = child_opt {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_millis(200), child.wait()).await;
        }
    }

    async fn start(&self, local_port: u16, config: &AppConfig) -> Result<QuickTunnelInfo, TunnelOpError> {
        if self.is_running() {
            return Ok(self.info());
        }

        let bin_path = match resolve_cloudflared_binary(config) {
            Some(p) => p,
            None => {
                if let Ok(mut g) = self.inner.lock() {
                    g.downloading = true;
                    g.error = None;
                }
                let dl = download_cloudflared(&self.logs).await;
                if let Ok(mut g) = self.inner.lock() {
                    g.downloading = false;
                }
                match dl {
                    Ok(p) => p,
                    Err(e) => {
                        if let Ok(mut g) = self.inner.lock() {
                            g.error = Some(e.clone());
                        }
                        return Err(TunnelOpError::runtime(e));
                    }
                }
            }
        };

        let mut cmd = Command::new(&bin_path);
        cmd.args([
            "tunnel",
            "--no-autoupdate",
            "--url",
            &format!("http://127.0.0.1:{local_port}"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        configure_hidden_command(&mut cmd);

        let mut child = cmd
            .spawn()
            .map_err(|e| TunnelOpError::runtime(format!("启动 cloudflared 临时隧道失败: {e}")))?;
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        if let Ok(mut g) = self.inner.lock() {
            g.child = Some(child);
            g.pid = pid;
            g.url = None;
            g.error = None;
            g.tail.clear();
            g.binary_path = Some(bin_path.to_string_lossy().into_owned());
        }

        let (url_tx, mut url_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let url_re = Regex::new(r"(?i)https://[a-z0-9-]+\.trycloudflare\.com")
            .expect("trycloudflare 正则合法");

        let spawn_reader = |reader_opt: Option<_>,
                            inner_arc: Arc<Mutex<QuickInner>>,
                            tx: tokio::sync::mpsc::UnboundedSender<String>,
                            re: Regex| {
            if let Some(stream) = reader_opt {
                tokio::spawn(async move {
                    let mut lines = BufReader::new(stream).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let trimmed = line.trim().to_string();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Some(m) = re.find(&trimmed) {
                            let found = m.as_str().to_ascii_lowercase();
                            if let Ok(mut g) = inner_arc.lock()
                                && g.url.is_none()
                            {
                                g.url = Some(found.clone());
                            }
                            let _ = tx.send(found);
                        }
                        if let Ok(mut g) = inner_arc.lock() {
                            if g.tail.len() >= TAIL_LINES {
                                g.tail.pop_front();
                            }
                            g.tail.push_back(trimmed);
                        }
                    }
                });
            }
        };

        if let Some(out) = stdout {
            let inner_arc = Arc::clone(&self.inner);
            let tx = url_tx.clone();
            let re = url_re.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(out).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let trimmed = line.trim().to_string();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Some(m) = re.find(&trimmed) {
                        let found = m.as_str().to_ascii_lowercase();
                        if let Ok(mut g) = inner_arc.lock()
                            && g.url.is_none()
                        {
                            g.url = Some(found.clone());
                        }
                        let _ = tx.send(found);
                    }
                }
            });
        }
        spawn_reader(stderr, Arc::clone(&self.inner), url_tx, url_re);

        // 最多等待 15 秒捕获 trycloudflare 临时域名；若进程仍存活但尚未吐出域名，返回 connecting 状态不阻塞
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            tokio::select! {
                maybe_url = url_rx.recv() => {
                    if maybe_url.is_some() {
                        break;
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(200)) => {
                    self.refresh_liveness();
                    let alive = self.is_running();
                    if !alive {
                        let err_msg = self
                            .inner
                            .lock()
                            .ok()
                            .and_then(|g| g.tail.back().cloned().or_else(|| g.error.clone()))
                            .unwrap_or_else(|| "cloudflared 临时隧道进程提前退出".to_string());
                        if let Ok(mut g) = self.inner.lock() {
                            g.error = Some(err_msg.clone());
                        }
                        return Err(TunnelOpError::runtime(err_msg));
                    }
                    if tokio::time::Instant::now() >= deadline {
                        break;
                    }
                }
            }
        }

        Ok(self.info())
    }
}

// ============================================================================
// Named Tunnel State
// ============================================================================

struct NamedInner {
    child: Option<Child>,
    last_exit_code: Option<i32>,
    last_exit_at: Option<String>,
}

struct NamedManager {
    inner: Mutex<NamedInner>,
    log_dir: PathBuf,
}

impl NamedManager {
    fn new(log_dir: PathBuf) -> Self {
        Self {
            inner: Mutex::new(NamedInner {
                child: None,
                last_exit_code: None,
                last_exit_at: None,
            }),
            log_dir,
        }
    }

    fn resolve_paths(&self, config: &AppConfig) -> Option<(PathBuf, PathBuf, PathBuf)> {
        let tun = config.tunnel.as_ref()?;
        let cf_path = tun
            .cloudflared_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| resolve_cloudflared_binary(config))
            .unwrap_or_else(|| {
                if cfg!(windows) {
                    let pf86 = std::env::var("ProgramFiles(x86)")
                        .unwrap_or_else(|_| r"C:\Program Files (x86)".into());
                    PathBuf::from(pf86).join("cloudflared").join("cloudflared.exe")
                } else {
                    PathBuf::from("/opt/homebrew/bin/cloudflared")
                }
            });
        let cfg_path = tun
            .config_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join(".cloudflared").join("config.yml"));
        let logfile = self.log_dir.join("cloudflared.log");
        Some((cf_path, cfg_path, logfile))
    }

    fn refresh_liveness(&self) -> (bool, Option<u32>, Option<i32>, Option<String>) {
        let Ok(mut g) = self.inner.lock() else {
            return (false, None, None, None);
        };
        if let Some(ref mut child) = g.child {
            if let Ok(Some(st)) = child.try_wait() {
                g.last_exit_code = st.code();
                g.last_exit_at = Some(chrono::Utc::now().to_rfc3339());
                g.child = None;
            } else {
                return (true, child.id(), g.last_exit_code, g.last_exit_at.clone());
            }
        }
        (false, None, g.last_exit_code, g.last_exit_at.clone())
    }

    async fn start(&self, config: &AppConfig) -> Result<TunnelStartResult, TunnelOpError> {
        let Some((cf_path, cfg_path, logfile)) = self.resolve_paths(config) else {
            return Err(TunnelOpError::bad_request(
                "未启用隧道管理（config.json 里没有 tunnel 段）",
            ));
        };
        if !cf_path.is_file() {
            return Err(TunnelOpError::runtime(format!(
                "找不到 cloudflared: {}",
                cf_path.display()
            )));
        }
        if !cfg_path.is_file() {
            return Err(TunnelOpError::runtime(format!(
                "找不到隧道配置: {}",
                cfg_path.display()
            )));
        }

        let (alive, pid, _, _) = self.refresh_liveness();
        if alive {
            return Ok(TunnelStartResult {
                started: Some(false),
                pid,
                reason: Some("已在运行（本面板拉起）".to_string()),
                active: Some(true),
                tailscale_url: None,
            });
        }
        if is_external_cloudflared_running().await {
            return Ok(TunnelStartResult {
                started: Some(false),
                pid: None,
                reason: Some("已在运行（外部进程）".to_string()),
                active: Some(true),
                tailscale_url: None,
            });
        }

        if let Some(parent) = logfile.parent() {
            let _ = fs::create_dir_all(parent);
        }

        let build_named_cmd = |allow_breakaway: bool| -> Command {
            let mut cmd = Command::new(&cf_path);
            cmd.args([
                "--config",
                &cfg_path.to_string_lossy(),
                "--logfile",
                &logfile.to_string_lossy(),
                "tunnel",
                "run",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
            #[cfg(windows)]
            {
                const DETACHED_PROCESS: u32 = 0x0000_0008;
                const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
                let flags = if allow_breakaway {
                    CREATE_BREAKAWAY_FROM_JOB | DETACHED_PROCESS | CREATE_NO_WINDOW
                } else {
                    DETACHED_PROCESS | CREATE_NO_WINDOW
                };
                cmd.creation_flags(flags);
            }
            #[cfg(unix)]
            {
                let _ = allow_breakaway;
                cmd.process_group(0);
            }
            #[cfg(all(not(windows), not(unix)))]
            {
                let _ = allow_breakaway;
            }
            cmd
        };

        let child = match build_named_cmd(true).spawn() {
            Ok(c) => c,
            Err(_) if cfg!(windows) => build_named_cmd(false)
                .spawn()
                .map_err(|e| TunnelOpError::runtime(format!("启动 cloudflared 命名隧道失败: {e}")))?,
            Err(e) => {
                return Err(TunnelOpError::runtime(format!(
                    "启动 cloudflared 命名隧道失败: {e}"
                )));
            }
        };
        let pid = child.id();
        if let Ok(mut g) = self.inner.lock() {
            g.child = Some(child);
        }
        Ok(TunnelStartResult {
            started: Some(true),
            pid,
            reason: None,
            active: Some(true),
            tailscale_url: None,
        })
    }

    async fn stop_managed(&self) {
        let child_opt = self.inner.lock().ok().and_then(|mut g| g.child.take());
        if let Some(mut child) = child_opt {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
        }
    }

    async fn stop_managed_fast(&self) {
        let child_opt = self.inner.lock().ok().and_then(|mut g| g.child.take());
        if let Some(mut child) = child_opt {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_millis(200), child.wait()).await;
        }
    }

    async fn status(&self, config: &AppConfig) -> TunnelStatus {
        let named_url = config
            .tunnel_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);

        let Some((cf_path, cfg_path, logfile)) = self.resolve_paths(config) else {
            return TunnelStatus {
                mode: "named".to_string(),
                state: "unconfigured".to_string(),
                label: "未启用管理".to_string(),
                detail: Some("config.json 加 tunnel 段，面板才能在这里验证隧道连通性".to_string()),
                ephemeral: None,
                url: named_url.clone(),
                public_url: named_url,
                process: None,
                quick: None,
                tailscale: None,
            };
        };

        let (alive, pid, exit_code, last_exit_at) = self.refresh_liveness();
        let mut running = alive;
        let managed = alive;
        if !alive && is_external_cloudflared_running().await {
            running = true;
        }

        let exe_missing = !cf_path.is_file();
        let config_missing = !cfg_path.is_file();
        let proc_info = TunnelProcessInfo {
            running,
            managed,
            pid,
            exit_code,
            last_exit_at,
            auto_restarting: Some(false),
            tail: read_logfile_tail(&logfile),
            cloudflared_path: cf_path.to_string_lossy().into_owned(),
            config_path: cfg_path.to_string_lossy().into_owned(),
            exe_missing,
            config_missing,
        };

        if exe_missing {
            return TunnelStatus {
                mode: "named".to_string(),
                state: "unavailable".to_string(),
                label: "不可用".to_string(),
                detail: Some(format!("找不到 cloudflared：{}", proc_info.cloudflared_path)),
                ephemeral: None,
                url: named_url.clone(),
                public_url: named_url,
                process: Some(proc_info),
                quick: None,
                tailscale: None,
            };
        }
        if config_missing {
            return TunnelStatus {
                mode: "named".to_string(),
                state: "unavailable".to_string(),
                label: "不可用".to_string(),
                detail: Some(format!("找不到隧道配置：{}", proc_info.config_path)),
                ephemeral: None,
                url: named_url.clone(),
                public_url: named_url,
                process: Some(proc_info),
                quick: None,
                tailscale: None,
            };
        }

        let metrics_port = config
            .tunnel
            .as_ref()
            .and_then(|t| t.metrics_port)
            .unwrap_or(DEFAULT_METRICS_PORT);
        let metrics = probe_cloudflared_metrics(metrics_port).await;
        if metrics.ok {
            if metrics.ready_connections > 0 {
                return TunnelStatus {
                    mode: "named".to_string(),
                    state: "up".to_string(),
                    label: "在线".to_string(),
                    detail: Some(format!("{} 条就绪连接", metrics.ready_connections)),
                    ephemeral: None,
                    url: named_url.clone(),
                    public_url: named_url,
                    process: Some(proc_info),
                    quick: None,
                    tailscale: None,
                };
            }
            return TunnelStatus {
                mode: "named".to_string(),
                state: "connecting".to_string(),
                label: "连接中".to_string(),
                detail: Some(format!(
                    "cloudflared 在跑，还没连上 Cloudflare 边缘（metrics :{metrics_port}）"
                )),
                ephemeral: None,
                url: named_url.clone(),
                public_url: named_url,
                process: Some(proc_info),
                quick: None,
                tailscale: None,
            };
        }

        if !running {
            let detail = match proc_info.exit_code {
                Some(c) => format!("未运行，退出码 {c}"),
                None => "未运行".to_string(),
            };
            return TunnelStatus {
                mode: "named".to_string(),
                state: "down".to_string(),
                label: "离线".to_string(),
                detail: Some(detail),
                ephemeral: None,
                url: named_url.clone(),
                public_url: named_url,
                process: Some(proc_info),
                quick: None,
                tailscale: None,
            };
        }

        TunnelStatus {
            mode: "named".to_string(),
            state: "connecting".to_string(),
            label: "运行中".to_string(),
            detail: Some(format!(
                "进程在跑（metrics :{metrics_port} 不通，未验证边缘连接）"
            )),
            ephemeral: None,
            url: named_url.clone(),
            public_url: named_url,
            process: Some(proc_info),
            quick: None,
            tailscale: None,
        }
    }
}

// ============================================================================
// Tailscale Funnel State
// ============================================================================

fn resolve_tailscale_binary() -> Option<PathBuf> {
    if let Ok(env_bin) = std::env::var("NEXUS_TAILSCALE_BIN") {
        let trimmed = env_bin.trim();
        if trimmed == "missing" {
            return None;
        }
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    let bin_name = if cfg!(windows) {
        "tailscale.exe"
    } else {
        "tailscale"
    };
    let mut candidates: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    {
        let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
        let pf86 =
            std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into());
        candidates.push(PathBuf::from(pf).join("Tailscale").join(bin_name));
        candidates.push(PathBuf::from(pf86).join("Tailscale").join(bin_name));
    }
    #[cfg(target_os = "macos")]
    {
        candidates.push(PathBuf::from(
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        ));
        candidates.push(PathBuf::from("/opt/homebrew/bin/tailscale"));
        candidates.push(PathBuf::from("/usr/local/bin/tailscale"));
    }
    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            if !dir.as_os_str().is_empty() {
                candidates.push(dir.join(bin_name));
            }
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

async fn run_tailscale_cmd(bin: &Path, args: &[&str], timeout: Duration) -> (i32, String, String) {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_hidden_command(&mut cmd);
    match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(Ok(out)) => (
            out.status.code().unwrap_or(if out.status.success() { 0 } else { 1 }),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ),
        Ok(Err(e)) => (-1, String::new(), e.to_string()),
        Err(_) => (-1, String::new(), "tailscale 命令超时".to_string()),
    }
}

fn parse_funnel_active(output: &str, local_port: u16) -> bool {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return false;
    }
    let port_suffix = format!(":{local_port}");
    if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
        let has_allow = parsed
            .get("AllowFunnel")
            .and_then(Value::as_object)
            .is_some_and(|m| m.values().any(|v| v.as_bool() == Some(true)));
        if !has_allow {
            return false;
        }
        let Some(web) = parsed.get("Web").and_then(Value::as_object) else {
            return true;
        };
        for host_entry in web.values() {
            if let Some(handlers) = host_entry.get("Handlers").and_then(Value::as_object) {
                for h in handlers.values() {
                    if h.get("Proxy")
                        .and_then(Value::as_str)
                        .is_some_and(|p| p.contains(&port_suffix))
                    {
                        return true;
                    }
                }
            }
        }
        false
    } else {
        trimmed.to_ascii_lowercase().contains("funnel on") && trimmed.contains(&port_suffix)
    }
}

async fn detect_tailscale_env(local_port: u16) -> TailscaleInfo {
    let Some(bin) = resolve_tailscale_binary() else {
        return TailscaleInfo {
            installed: false,
            logged_in: false,
            funnel_active: false,
            ..Default::default()
        };
    };
    let bin_str = Some(bin.to_string_lossy().into_owned());

    let (code, stdout, stderr) =
        run_tailscale_cmd(&bin, &["status", "--json"], Duration::from_secs(6)).await;
    if code != 0 || stdout.trim().is_empty() {
        return TailscaleInfo {
            installed: true,
            logged_in: false,
            funnel_active: false,
            binary_path: bin_str,
            error: Some(if stderr.trim().is_empty() {
                "无法读取 Tailscale 状态".to_string()
            } else {
                stderr.trim().to_string()
            }),
            ..Default::default()
        };
    }

    let Ok(parsed) = serde_json::from_str::<Value>(&stdout) else {
        return TailscaleInfo {
            installed: true,
            logged_in: false,
            funnel_active: false,
            binary_path: bin_str,
            error: Some("tailscale status --json 输出解析失败".to_string()),
            ..Default::default()
        };
    };

    let running = parsed.get("BackendState").and_then(Value::as_str) == Some("Running");
    let dns_name = parsed
        .get("Self")
        .and_then(|s| s.get("DNSName"))
        .and_then(Value::as_str)
        .map(|s| s.trim().trim_end_matches('.').to_string())
        .filter(|s| !s.is_empty());

    let Some(dns) = dns_name.filter(|_| running) else {
        return TailscaleInfo {
            installed: true,
            logged_in: false,
            funnel_active: false,
            binary_path: bin_str,
            ..Default::default()
        };
    };

    let (f_code, f_out, _) =
        run_tailscale_cmd(&bin, &["funnel", "status", "--json"], Duration::from_secs(6)).await;
    let funnel_active = f_code == 0 && parse_funnel_active(&f_out, local_port);
    let url = format!("https://{dns}");

    TailscaleInfo {
        installed: true,
        logged_in: true,
        funnel_active,
        dns_name: Some(dns),
        url: Some(url),
        approval_url: None,
        error: None,
        binary_path: bin_str,
    }
}

struct TailscaleManager {
    cached: Mutex<Option<(TailscaleInfo, u64)>>,
    logs: Arc<LogStore>,
}

impl TailscaleManager {
    fn new(logs: Arc<LogStore>) -> Self {
        Self {
            cached: Mutex::new(None),
            logs,
        }
    }

    fn cached_info(&self) -> Option<TailscaleInfo> {
        self.cached
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|(i, _)| i.clone()))
    }

    async fn detect(&self, local_port: u16) -> TailscaleInfo {
        let info = detect_tailscale_env(local_port).await;
        if let Ok(mut g) = self.cached.lock() {
            *g = Some((info.clone(), now_ms()));
        }
        info
    }

    async fn start(&self, local_port: u16) -> Result<TunnelStartResult, TunnelOpError> {
        let detected = detect_tailscale_env(local_port).await;
        if !detected.installed {
            return Err(TunnelOpError::runtime(
                "未检测到 Tailscale，请先安装并登录 Tailscale 客户端",
            ));
        }
        let Some(ref url) = detected.url.clone().filter(|_| detected.logged_in) else {
            return Err(TunnelOpError::runtime(
                "Tailscale 尚未登录，请先在 Tailscale 客户端完成登录",
            ));
        };
        let Some(bin) = resolve_tailscale_binary() else {
            return Err(TunnelOpError::runtime("找不到 tailscale 可执行文件"));
        };

        let port_str = local_port.to_string();
        let (code, stdout, stderr) =
            run_tailscale_cmd(&bin, &["funnel", "--bg", &port_str], Duration::from_secs(15)).await;
        let combined = format!("{stdout}\n{stderr}");
        let approval_re = Regex::new(r"(?i)https://login\.tailscale\.com/[^\s\x22'<>]+")
            .expect("tailscale 授权正则合法");
        if let Some(m) = approval_re.find(&combined) {
            let approval = m.as_str().to_string();
            self.logs
                .info("tailscale.funnel_approval_required", &[("url", json!(approval))]);
            let next = TailscaleInfo {
                funnel_active: false,
                approval_url: Some(approval),
                error: Some("需先在 Tailscale 后台点一下启用 Funnel，完成后再点「启动隧道」".to_string()),
                ..detected
            };
            if let Ok(mut g) = self.cached.lock() {
                *g = Some((next, now_ms()));
            }
            return Ok(TunnelStartResult {
                started: Some(false),
                active: Some(false),
                ..Default::default()
            });
        }
        if code != 0 {
            let detail = if !stderr.trim().is_empty() {
                stderr.trim().to_string()
            } else if !stdout.trim().is_empty() {
                stdout.trim().to_string()
            } else {
                format!("退出码 {code}")
            };
            return Err(TunnelOpError::runtime(format!(
                "开启 Tailscale Funnel 失败：{detail}"
            )));
        }

        self.logs
            .info("tailscale.funnel_enabled", &[("port", json!(local_port))]);
        let next = TailscaleInfo {
            funnel_active: true,
            approval_url: None,
            error: None,
            ..detected
        };
        if let Ok(mut g) = self.cached.lock() {
            *g = Some((next, now_ms()));
        }
        Ok(TunnelStartResult {
            started: Some(true),
            active: Some(true),
            tailscale_url: Some(url.clone()),
            ..Default::default()
        })
    }

    async fn stop(&self) {
        if let Some(bin) = resolve_tailscale_binary() {
            let _ = run_tailscale_cmd(&bin, &["funnel", "--https=443", "off"], Duration::from_secs(10)).await;
            let _ = run_tailscale_cmd(&bin, &["funnel", "reset"], Duration::from_secs(10)).await;
        }
        if let Ok(mut g) = self.cached.lock() {
            *g = None;
        }
    }

    async fn status(&self, local_port: u16, config: &AppConfig) -> TunnelStatus {
        let should_refresh = {
            let Ok(g) = self.cached.lock() else {
                return TunnelStatus {
                    mode: "tailscale".to_string(),
                    state: "unavailable".to_string(),
                    label: "不可用".to_string(),
                    detail: None,
                    ephemeral: None,
                    url: None,
                    public_url: None,
                    process: None,
                    quick: None,
                    tailscale: None,
                };
            };
            match *g {
                None => true,
                Some((ref info, ts)) => {
                    info.approval_url.is_none() && now_ms().saturating_sub(ts) > TAILSCALE_CACHE_TTL_MS
                }
            }
        };
        if should_refresh {
            let _ = self.detect(local_port).await;
        }

        let ts = self.cached_info().unwrap_or_default();
        let ts_url = ts
            .url
            .clone()
            .or_else(|| config.tailscale_url.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from));

        if ts.approval_url.is_some() {
            return TunnelStatus {
                mode: "tailscale".to_string(),
                state: "connecting".to_string(),
                label: "待授权".to_string(),
                detail: Some("请先在 Tailscale 后台点一下启用 Funnel，再点「启动隧道」".to_string()),
                ephemeral: None,
                url: ts_url.clone(),
                public_url: ts_url,
                process: None,
                quick: None,
                tailscale: Some(ts),
            };
        }
        if !ts.installed {
            return TunnelStatus {
                mode: "tailscale".to_string(),
                state: "unavailable".to_string(),
                label: "未安装".to_string(),
                detail: Some("未检测到 Tailscale，请先安装并登录客户端".to_string()),
                ephemeral: None,
                url: None,
                public_url: None,
                process: None,
                quick: None,
                tailscale: Some(ts),
            };
        }
        if !ts.logged_in {
            let detail = ts
                .error
                .clone()
                .unwrap_or_else(|| "Tailscale 客户端尚未登录".to_string());
            return TunnelStatus {
                mode: "tailscale".to_string(),
                state: "unavailable".to_string(),
                label: "未登录".to_string(),
                detail: Some(detail),
                ephemeral: None,
                url: None,
                public_url: None,
                process: None,
                quick: None,
                tailscale: Some(ts),
            };
        }
        if ts.funnel_active
            && let Some(ref u) = ts_url
        {
            return TunnelStatus {
                mode: "tailscale".to_string(),
                state: "up".to_string(),
                label: "Funnel 在线".to_string(),
                detail: Some("Tailscale Funnel 固定域名".to_string()),
                ephemeral: None,
                url: Some(u.clone()),
                public_url: Some(u.clone()),
                process: None,
                quick: None,
                tailscale: Some(ts),
            };
        }

        let detail = ts
            .error
            .clone()
            .unwrap_or_else(|| "Tailscale Funnel 未开启，点「启动隧道」一键启用".to_string());
        TunnelStatus {
            mode: "tailscale".to_string(),
            state: "down".to_string(),
            label: "未开启".to_string(),
            detail: Some(detail),
            ephemeral: None,
            url: ts_url.clone(),
            public_url: ts_url,
            process: None,
            quick: None,
            tailscale: Some(ts),
        }
    }
}

// ============================================================================
// Unified TunnelCoordinator
// ============================================================================

pub struct TunnelCoordinator {
    config: Arc<RwLock<AppConfig>>,
    config_path: PathBuf,
    op_lock: tokio::sync::Mutex<()>,
    quick: QuickManager,
    named: NamedManager,
    tailscale: TailscaleManager,
    on_public_urls_change: Arc<dyn Fn(Vec<String>) + Send + Sync>,
    logs: Arc<LogStore>,
}

impl TunnelCoordinator {
    pub fn new(
        config: Arc<RwLock<AppConfig>>,
        config_path: PathBuf,
        log_dir: PathBuf,
        logs: Arc<LogStore>,
        on_public_urls_change: Arc<dyn Fn(Vec<String>) + Send + Sync>,
    ) -> Arc<Self> {
        Arc::new(Self {
            config,
            config_path,
            op_lock: tokio::sync::Mutex::new(()),
            quick: QuickManager::new(Arc::clone(&logs)),
            named: NamedManager::new(log_dir),
            tailscale: TailscaleManager::new(Arc::clone(&logs)),
            on_public_urls_change,
            logs,
        })
    }

    pub async fn active_mode(&self) -> TunnelMode {
        self.config.read().await.effective_tunnel_mode()
    }

    pub async fn is_ephemeral(&self) -> bool {
        self.active_mode().await == TunnelMode::Quick
    }

    pub async fn active_public_url(&self) -> String {
        let cfg = self.config.read().await;
        match cfg.effective_tunnel_mode() {
            TunnelMode::None => cfg.tunnel_url.as_deref().unwrap_or("").trim().to_string(),
            TunnelMode::Quick => self.quick.current_url().unwrap_or_default(),
            TunnelMode::Named => cfg.tunnel_url.as_deref().unwrap_or("").trim().to_string(),
            TunnelMode::Tailscale => self
                .tailscale
                .cached_info()
                .and_then(|t| t.url)
                .or_else(|| cfg.tailscale_url.clone())
                .unwrap_or_default()
                .trim()
                .to_string(),
        }
    }

    /// 供临时媒体链签发使用的活跃公网入口纯 Origin（如 `https://mcp.example.com`，自动剥离 `/mcp` 等尾路径；Tailscale 仅在 `funnel_active == true` 时返回）。
    pub async fn active_media_url(&self) -> Option<String> {
        fn normalize_media_origin(raw: &str) -> Option<String> {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Ok(parsed) = url::Url::parse(trimmed)
                && matches!(parsed.scheme(), "http" | "https")
                && let Some(host) = parsed.host_str()
            {
                return Some(match parsed.port() {
                    Some(p) => format!("{}://{host}:{p}", parsed.scheme()),
                    None => format!("{}://{host}", parsed.scheme()),
                });
            }
            let stripped = trimmed
                .trim_end_matches('/')
                .trim_end_matches("/mcp")
                .trim_end_matches('/');
            if stripped.is_empty() {
                None
            } else {
                Some(stripped.to_string())
            }
        }

        let cfg = self.config.read().await;
        if let Some(ref pub_url) = cfg.public_url
            && let Some(origin) = normalize_media_origin(pub_url)
        {
            return Some(origin);
        }
        match cfg.effective_tunnel_mode() {
            TunnelMode::None => None,
            TunnelMode::Named => cfg
                .tunnel_url
                .as_deref()
                .and_then(normalize_media_origin),
            TunnelMode::Quick => self.quick.current_url().as_deref().and_then(normalize_media_origin),
            TunnelMode::Tailscale => {
                let ts = self.tailscale.cached_info()?;
                if !ts.funnel_active {
                    return None;
                }
                ts.url
                    .or_else(|| cfg.tailscale_url.clone())
                    .as_deref()
                    .and_then(normalize_media_origin)
            }
        }
    }

    fn sync_dynamic_urls(&self) {
        let mut urls = Vec::new();
        if let Some(u) = self.quick.current_url() {
            urls.push(u);
        }
        if let Some(u) = self.tailscale.cached_info().and_then(|t| t.url) {
            urls.push(u);
        }
        (self.on_public_urls_change)(urls);
    }

    pub async fn switch_mode(
        &self,
        next_mode: TunnelMode,
        local_port: u16,
    ) -> Result<(TunnelMode, TunnelMode), TunnelOpError> {
        let _guard = self.op_lock.lock().await;
        let cfg_snapshot = self.config.read().await.clone();
        let active_mode = cfg_snapshot.effective_tunnel_mode();

        if next_mode == TunnelMode::Named && cfg_snapshot.tunnel.is_none() {
            return Err(TunnelOpError::bad_request(
                "未启用命名隧道（config.json 里没有 tunnel 段）",
            ));
        }

        if active_mode != next_mode {
            match active_mode {
                TunnelMode::None => {}
                TunnelMode::Quick => self.quick.stop().await,
                TunnelMode::Tailscale => self.tailscale.stop().await,
                TunnelMode::Named => self.named.stop_managed().await,
            }
            if active_mode != TunnelMode::Quick && self.quick.is_running() {
                self.quick.stop().await;
            }
        }

        let mut new_ts_url: Option<String> = None;
        match next_mode {
            TunnelMode::None => {}
            TunnelMode::Quick => {
                let _ = self.quick.start(local_port, &cfg_snapshot).await?;
            }
            TunnelMode::Tailscale => {
                let res = self.tailscale.start(local_port).await?;
                new_ts_url = res.tailscale_url;
            }
            TunnelMode::Named => {
                let _ = self.named.start(&cfg_snapshot).await?;
            }
        }

        {
            let mut cfg = self.config.write().await;
            cfg.tunnel_mode = Some(next_mode);
            if let Some(ts_u) = new_ts_url {
                cfg.tailscale_url = Some(ts_u);
            }
            let _ = save_config_to_path(&self.config_path, &cfg);
        }
        self.sync_dynamic_urls();
        Ok((active_mode, next_mode))
    }

    pub async fn start(&self, local_port: u16) -> Result<TunnelStartResult, TunnelOpError> {
        let _guard = self.op_lock.lock().await;
        let cfg_snapshot = self.config.read().await.clone();
        let mode = cfg_snapshot.effective_tunnel_mode();
        let res = match mode {
            TunnelMode::None => {
                return Err(TunnelOpError::bad_request(
                    "当前未启用隧道管理（请先选择一种隧道渠道）",
                ));
            }
            TunnelMode::Quick => {
                let info = self.quick.start(local_port, &cfg_snapshot).await?;
                TunnelStartResult {
                    started: Some(info.running),
                    pid: info.pid,
                    reason: None,
                    active: Some(info.running),
                    tailscale_url: None,
                }
            }
            TunnelMode::Tailscale => {
                let r = self.tailscale.start(local_port).await?;
                if let Some(ref ts_u) = r.tailscale_url {
                    let mut cfg = self.config.write().await;
                    if cfg.tailscale_url.as_deref() != Some(ts_u.as_str()) {
                        cfg.tailscale_url = Some(ts_u.clone());
                        let _ = save_config_to_path(&self.config_path, &cfg);
                    }
                }
                r
            }
            TunnelMode::Named => self.named.start(&cfg_snapshot).await?,
        };
        self.sync_dynamic_urls();
        Ok(res)
    }

    pub async fn stop(&self) -> Result<(), TunnelOpError> {
        let _guard = self.op_lock.lock().await;
        let mode = self.config.read().await.effective_tunnel_mode();
        match mode {
            TunnelMode::None => {
                return Err(TunnelOpError::bad_request(
                    "当前未启用隧道管理（请先选择一种隧道渠道）",
                ));
            }
            TunnelMode::Quick => self.quick.stop().await,
            TunnelMode::Tailscale => self.tailscale.stop().await,
            TunnelMode::Named => self.named.stop_managed().await,
        }
        self.sync_dynamic_urls();
        Ok(())
    }

    pub async fn detect_tailscale(&self, local_port: u16) -> TailscaleInfo {
        let info = self.tailscale.detect(local_port).await;
        self.sync_dynamic_urls();
        info
    }

    pub async fn status(&self, local_port: u16) -> TunnelStatus {
        let cfg = self.config.read().await.clone();
        let mode = cfg.effective_tunnel_mode();
        let st = match mode {
            TunnelMode::None => {
                let named_url = cfg
                    .tunnel_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                let has_named = named_url.is_some();
                // 若配置了自定义外部 publicUrl（如 SSH 反向隧道 / VPS 反代），不在未开启隧道时报错红灯，保持黄/就绪说明
                let custom_pub = cfg
                    .public_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                TunnelStatus {
                    mode: "none".to_string(),
                    state: "unconfigured".to_string(),
                    label: if custom_pub.is_some() {
                        "外部入口".to_string()
                    } else if has_named {
                        "未启用管理".to_string()
                    } else {
                        "未开启".to_string()
                    },
                    detail: Some(if let Some(ref pub_u) = custom_pub {
                        format!("使用自定义公网入口 {pub_u}")
                    } else if has_named {
                        "config.json 加 tunnel 段或切换上方渠道，面板才能管理并验证隧道连通性".to_string()
                    } else {
                        "当前仅本机与局域网可访问，可选择公网隧道渠道一键开启".to_string()
                    }),
                    ephemeral: None,
                    url: custom_pub.clone().or(named_url.clone()),
                    public_url: custom_pub.or(named_url),
                    process: None,
                    quick: Some(self.quick.info()),
                    tailscale: None,
                }
            }
            TunnelMode::Quick => {
                let q = self.quick.info();
                if q.downloading {
                    TunnelStatus {
                        mode: "quick".to_string(),
                        state: "connecting".to_string(),
                        label: "下载中".to_string(),
                        detail: Some("正在按需下载并校验 cloudflared…".to_string()),
                        ephemeral: Some(true),
                        url: None,
                        public_url: None,
                        process: None,
                        quick: Some(q),
                        tailscale: None,
                    }
                } else if q.running
                    && let Some(ref u) = q.url
                {
                    TunnelStatus {
                        mode: "quick".to_string(),
                        state: "up".to_string(),
                        label: "临时在线".to_string(),
                        detail: Some("临时域名，重启后会变更".to_string()),
                        ephemeral: Some(true),
                        url: Some(u.clone()),
                        public_url: Some(u.clone()),
                        process: None,
                        quick: Some(q),
                        tailscale: None,
                    }
                } else if q.running {
                    TunnelStatus {
                        mode: "quick".to_string(),
                        state: "connecting".to_string(),
                        label: "连接中".to_string(),
                        detail: Some("正在向 Cloudflare 申请临时域名…".to_string()),
                        ephemeral: Some(true),
                        url: None,
                        public_url: None,
                        process: None,
                        quick: Some(q),
                        tailscale: None,
                    }
                } else {
                    let detail = q
                        .error
                        .clone()
                        .unwrap_or_else(|| "临时隧道未运行".to_string());
                    TunnelStatus {
                        mode: "quick".to_string(),
                        state: "down".to_string(),
                        label: "已停止".to_string(),
                        detail: Some(detail),
                        ephemeral: Some(true),
                        url: None,
                        public_url: None,
                        process: None,
                        quick: Some(q),
                        tailscale: None,
                    }
                }
            }
            TunnelMode::Tailscale => self.tailscale.status(local_port, &cfg).await,
            TunnelMode::Named => {
                let mut s = self.named.status(&cfg).await;
                s.quick = Some(self.quick.info());
                s
            }
        };
        self.sync_dynamic_urls();
        st
    }

    pub async fn auto_start_if_configured(&self) {
        let _guard = self.op_lock.lock().await;
        let cfg = self.config.read().await.clone();
        if cfg.effective_tunnel_mode() == TunnelMode::Named
            && let Some(ref tun) = cfg.tunnel
            && tun.auto_start != Some(false)
        {
            match self.named.start(&cfg).await {
                Ok(r) => {
                    self.logs.info(
                        "tunnel.autostart",
                        &[
                            ("started", json!(r.started)),
                            ("pid", json!(r.pid)),
                            ("reason", json!(r.reason)),
                        ],
                    );
                }
                Err(e) => {
                    self.logs
                        .warn("tunnel.autostart_failed", &[("err", json!(e.message))]);
                }
            }
            self.sync_dynamic_urls();
        }
    }

    /// 优雅关停隧道进程：
    /// - 临时隧道（`quick`）依附当前进程生命周期，始终退出回收；
    /// - 命名隧道（`named`）仅在 `include_tunnel == true` 时停止受管子进程（热切换 `include_tunnel == false` 时保留隧道不断线！）；
    /// - Tailscale Funnel 由系统守护进程维护，退出时不主动关闭。
    pub async fn shutdown(&self, include_tunnel: bool) {
        let _guard = self.op_lock.lock().await;
        self.quick.stop().await;
        if include_tunnel {
            self.named.stop_managed().await;
        }
    }

    /// 供热切换 / 快速退出使用的非阻塞关停：不等待 `op_lock` 且最多等待 200ms，确保 `/api/shutdown` 在 `<300ms` 内完成。
    pub async fn shutdown_fast(&self, include_tunnel: bool) {
        self.quick.stop_fast().await;
        if include_tunnel {
            self.named.stop_managed_fast().await;
        }
    }
}
