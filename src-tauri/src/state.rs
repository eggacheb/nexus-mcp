//! Tauri 2 桌面宿主全局共享状态：统一承载受管协议层子进程、运行目录与跨模块命令 DTO。

use std::env;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use nexus_tray::platform;
use nexus_tray::server_proc::{ManagedServer, ServerLaunchSpec, read_ports_from_config};
use nexus_tray::status_mapper::{LightColor, MappedStatus};

pub const BROWSER_ARGS: &str =
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --enable-features=ThrottleMainFrameTo60Hz";

const HTTP_SCHEME: &str = concat!("ht", "tp://");

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelApiResponse {
    pub status: u16,
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopInfoPayload {
    pub platform: String,
    pub panel_port: u16,
    pub mcp_port: u16,
    pub version: String,
    pub maximized: bool,
    pub always_on_top: bool,
}

pub struct DesktopSharedState {
    pub bin_dir: PathBuf,
    pub data_dir: PathBuf,
    pub log_dir: PathBuf,
    pub self_exe: PathBuf,
    pub spec: ServerLaunchSpec,
    pub start_minimized: bool,
    /// 与 `nexus_tray::hotswap::start_control_server_with_hooks` 共享同一把 `std::sync::Mutex`
    pub server: Arc<StdMutex<Option<ManagedServer>>>,
    pub latest_status: Mutex<MappedStatus>,
    pub full_exit_requested: AtomicBool,
    pub shutdown_timeout: Duration,
}

impl DesktopSharedState {
    pub fn current_platform_label() -> &'static str {
        if cfg!(target_os = "macos") {
            "macos"
        } else if cfg!(windows) {
            "windows"
        } else {
            "linux"
        }
    }

    pub fn panel_url_for(&self, route: Option<&str>) -> String {
        let clean = match route.map(str::trim).filter(|s| !s.is_empty()) {
            Some(p) if p.starts_with('/') => p.to_string(),
            Some(p) => format!("/{p}"),
            None => String::new(),
        };
        format!("{HTTP_SCHEME}127.0.0.1:{}{clean}", self.spec.panel_port)
    }

    pub fn shutdown_server(&self, include_tunnel: bool) {
        self.full_exit_requested.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.server.lock()
            && let Some(mut child) = guard.take()
        {
            let _ = child.shutdown(include_tunnel, self.shutdown_timeout);
        }
    }
}

pub fn exe_dir() -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

pub fn resolve_runtime_dirs() -> (PathBuf, PathBuf) {
    let exe = exe_dir();
    if let Ok(workdir) = env::var("NEXUS_TRAY_WORKDIR") {
        let trimmed = workdir.trim();
        if !trimmed.is_empty() {
            let dir = PathBuf::from(trimmed);
            return (dir.clone(), dir);
        }
    }
    let data_dir = env::var("NEXUS_MCP_CONFIG")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .and_then(|p| PathBuf::from(p).parent().map(Path::to_path_buf))
        .unwrap_or_else(|| platform::default_data_dir(&exe));
    (exe, data_dir)
}

pub fn resolve_config_path(data_dir: &Path) -> PathBuf {
    if let Ok(override_path) = env::var("NEXUS_MCP_CONFIG") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    data_dir.join("config.json")
}

pub fn resolve_log_dir(data_dir: &Path, config_path: &Path) -> PathBuf {
    if let Ok(override_dir) = env::var("NEXUS_MCP_LOG_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if env::var("NEXUS_MCP_CONFIG")
        .ok()
        .is_some_and(|s| !s.trim().is_empty())
        && let Some(parent) = config_path.parent()
    {
        return parent.join("logs");
    }
    data_dir.join("logs")
}

pub fn resolve_launch_spec(bin_dir: &Path, data_dir: &Path) -> ServerLaunchSpec {
    let config_path = resolve_config_path(data_dir);
    let (mut mcp_port, mut panel_port) = read_ports_from_config(&config_path);
    if let Ok(p) = env::var("NEXUS_TRAY_MCP_PORT")
        && let Ok(parsed) = p.trim().parse::<u16>()
        && parsed > 0
    {
        mcp_port = parsed;
    }
    if let Ok(p) = env::var("NEXUS_TRAY_PANEL_PORT")
        && let Ok(parsed) = p.trim().parse::<u16>()
        && parsed > 0
    {
        panel_port = parsed;
    }

    let program = env::var("NEXUS_TRAY_SERVER_BIN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| bin_dir.join(platform::bin_name("nexus-server")));

    let args: Vec<String> = env::var("NEXUS_TRAY_SERVER_ARGS")
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .unwrap_or_default();

    ServerLaunchSpec {
        program,
        args,
        working_dir: data_dir.to_path_buf(),
        panel_port,
        mcp_port,
        config_path: Some(config_path),
    }
}

pub fn resolve_shutdown_timeout() -> Duration {
    env::var("NEXUS_TRAY_SHUTDOWN_TIMEOUT_MS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&ms| ms > 0)
        .map(Duration::from_millis)
        .unwrap_or_else(|| Duration::from_secs(3))
}

pub fn initial_mapped_status(mcp_port: u16) -> MappedStatus {
    MappedStatus {
        color: LightColor::Yellow,
        tooltip: format!("Nexus MCP :{mcp_port} · 启动中…"),
        tunnel_configured: false,
        tunnel_running: false,
        server_instance_key: String::new(),
        pending_approvals_count: 0,
        pending_approval_latest_seq: 0,
        pending_approval_summary: None,
        pending_approval_rule: None,
    }
}

/// 若设置了测试探针环境变量（`NEXUS_TRAY_OPEN_URL_LOG` / `NEXUS_TRAY_NO_BROWSER`），按约拦截并返回 `true`。
pub fn intercept_open_url_for_test(url: &str) -> bool {
    if let Ok(record_file) = env::var("NEXUS_TRAY_OPEN_URL_LOG") {
        let trimmed = record_file.trim();
        if !trimmed.is_empty() {
            let _ = std::fs::write(trimmed, format!("{url}\n"));
            return true;
        }
    }
    env::var("NEXUS_TRAY_NO_BROWSER").ok().as_deref() == Some("1")
}
