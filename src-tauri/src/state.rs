//! Tauri 2 桌面宿主全局共享状态：统一承载受管协议层子进程、双模连接配置、受管本地节点与跨模块命令 DTO。

use std::env;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tauri::async_runtime::Mutex as AsyncMutex;

use nexus_tray::platform;
use nexus_tray::server_proc::{ManagedServer, ServerLaunchSpec, read_ports_from_config};
use nexus_tray::status_mapper::{LightColor, MappedStatus};

use crate::profile::{
    DesktopConnectionConfig, DesktopMode, ManagedLocalNode, PersistedDesktopProfile,
    local_engine_available, read_managed_local_node_id, save_profile,
};

#[cfg(windows)]
pub const BROWSER_ARGS: &str =
    "--disable-features=msWebOOUI,msPdfOOUI --enable-features=ThrottleMainFrameTo60Hz";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelApiResponse {
    pub status: u16,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopInfoPayload {
    pub platform: String,
    pub panel_port: u16,
    pub mcp_port: u16,
    pub version: String,
    pub maximized: bool,
    pub always_on_top: bool,
    pub initialized: bool,
    pub mode: DesktopMode,
    pub remote_url: String,
    pub remote_token_configured: bool,
    pub remote_username: String,
    pub remote_role: String,
    pub attach_local_node: bool,
    pub managed_local_node_id: Option<String>,
    pub local_engine_available: bool,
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
    pub local_node: StdMutex<Option<ManagedLocalNode>>,
    pub profile: Mutex<PersistedDesktopProfile>,
    /// 异步串行切换互斥锁：保证配置切换、登录、登出与异步回写按顺序执行
    pub switch_lock: AsyncMutex<()>,
    /// 连接配置单调代次：每次连接切换、初始化、登录、登出或令牌更新均递增
    pub profile_generation: AtomicU64,
    pub remote_http: crate::profile::RemoteHttpClient,
    pub latest_status: Mutex<MappedStatus>,
    /// 用户主动在独立审批小窗点击关闭/隐藏时记录的已忽略最新审批序号；无待审批时归零。
    pub dismissed_approval_seq: AtomicU64,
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

    pub fn current_profile(&self) -> PersistedDesktopProfile {
        self.profile.lock().clone()
    }

    pub fn current_profile_generation(&self) -> u64 {
        self.profile_generation.load(Ordering::SeqCst)
    }

    pub fn bump_profile_generation(&self) -> u64 {
        self.profile_generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn dismissed_approval_seq(&self) -> u64 {
        self.dismissed_approval_seq.load(Ordering::SeqCst)
    }

    pub fn set_dismissed_approval_seq(&self, seq: u64) {
        self.dismissed_approval_seq.store(seq, Ordering::SeqCst);
    }

    /// 记录用户主动收起审批小窗时当前已见的最新待审批序号，避免轮询立刻重新弹出同一批请求。
    pub fn record_current_approval_dismissed(&self) {
        let latest = self.latest_status.lock().pending_approval_latest_seq;
        if latest > 0 {
            self.dismissed_approval_seq.fetch_max(latest, Ordering::SeqCst);
        }
    }

    /// 校验自 `expected_gen` 以来连接配置代次未变更，且 `initialized` / `mode` / `remote_url` / `remote_username` 保持一致。
    pub fn matches_profile_snapshot(
        &self,
        expected_gen: u64,
        expected: &PersistedDesktopProfile,
    ) -> bool {
        if self.current_profile_generation() != expected_gen {
            return false;
        }
        let current = self.current_profile();
        current.initialized == expected.initialized
            && current.mode == expected.mode
            && current.remote_url == expected.remote_url
            && current.remote_username == expected.remote_username
    }

    /// 校验启动期后台配对完成后，当前仍处于同一远端工作节点会话（未切回本地、未登出、未取消挂接、未换账号/主机）。
    pub fn matches_managed_node_snapshot(
        &self,
        expected_gen: u64,
        expected: &PersistedDesktopProfile,
    ) -> bool {
        if !self.matches_profile_snapshot(expected_gen, expected) {
            return false;
        }
        let current = self.current_profile();
        current.initialized
            && current.mode == DesktopMode::Remote
            && current.attach_local_node
            && current.attach_local_node == expected.attach_local_node
    }

    /// 仅当连接配置代次与远端会话快照均未变化时，原子更新远端会话令牌并递增代次；否则忽略并返回 `Ok(false)`。
    pub fn update_remote_token_if_unchanged(
        &self,
        expected_gen: u64,
        expected: &PersistedDesktopProfile,
        new_token: &str,
    ) -> Result<bool, String> {
        if !self.matches_profile_snapshot(expected_gen, expected) {
            return Ok(false);
        }
        let mut updated = self.current_profile();
        updated.remote_token = new_token.to_string();
        save_profile(&self.data_dir, &updated)?;
        *self.profile.lock() = updated;
        self.bump_profile_generation();
        Ok(true)
    }

    pub fn connection_config(&self) -> DesktopConnectionConfig {
        self.profile.lock().to_connection_config(&self.data_dir)
    }

    pub fn panel_token_dir(&self) -> PathBuf {
        self.spec
            .config_path
            .as_deref()
            .and_then(Path::parent)
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.data_dir.clone())
    }

    pub fn read_local_panel_token(&self) -> Option<String> {
        nexus_tray::http_client::read_panel_token(&self.panel_token_dir())
    }

    pub fn info_payload(&self, maximized: bool, always_on_top: bool) -> DesktopInfoPayload {
        let prof = self.current_profile();
        let managed_local_node_id = if prof.mode == DesktopMode::Remote && prof.attach_local_node {
            read_managed_local_node_id(&self.data_dir, &prof.remote_url)
        } else {
            None
        };
        DesktopInfoPayload {
            platform: Self::current_platform_label().to_string(),
            panel_port: self.spec.panel_port,
            mcp_port: self.spec.mcp_port,
            version: env!("CARGO_PKG_VERSION").to_string(),
            maximized,
            always_on_top,
            initialized: prof.initialized,
            mode: prof.mode,
            remote_url: prof.remote_url,
            remote_token_configured: !prof.remote_token.trim().is_empty(),
            remote_username: prof.remote_username,
            remote_role: prof.remote_role,
            attach_local_node: prof.attach_local_node,
            managed_local_node_id,
            local_engine_available: local_engine_available(),
        }
    }

    /// 优雅停止本地受管服务进程（释放 8787/8788），但不标记桌面端整体退出。
    pub fn stop_local_server(&self, include_tunnel: bool) {
        if let Ok(mut guard) = self.server.lock()
            && let Some(mut child) = guard.take()
        {
            let _ = child.shutdown(include_tunnel, self.shutdown_timeout);
        }
    }

    /// 停止并清理受管本地节点子进程。
    pub fn stop_local_node(&self) {
        if let Ok(mut guard) = self.local_node.lock()
            && let Some(mut node) = guard.take()
        {
            node.shutdown();
        }
    }

    /// 确保本地受管服务正在运行（仅 `local-engine` 特性开启时可用）。
    pub fn ensure_local_server_running(&self) -> Result<(), String> {
        #[cfg(feature = "local-engine")]
        {
            let mut guard = self
                .server
                .lock()
                .map_err(|_| "本地服务锁已损坏".to_string())?;
            if let Some(child) = guard.as_mut()
                && child.is_running()
            {
                return Ok(());
            }
            let managed = ManagedServer::spawn(&self.spec)
                .map_err(|err| format!("启动本地主控服务失败: {err}"))?;
            *guard = Some(managed);
            Ok(())
        }
        #[cfg(not(feature = "local-engine"))]
        {
            Err("当前桌面端为纯远程客户端构建，未包含本地引擎".to_string())
        }
    }

    /// 按需启停受管本地节点子进程（远程模式下 attachLocalNode 开关驱动）。
    pub fn sync_local_node(&self, should_run: bool) -> Result<(), String> {
        let mut guard = self
            .local_node
            .lock()
            .map_err(|_| "本地节点锁已损坏".to_string())?;
        if !should_run {
            if let Some(mut node) = guard.take() {
                node.shutdown();
            }
            return Ok(());
        }
        if let Some(existing) = guard.as_mut()
            && existing.is_running()
        {
            return Ok(());
        }
        let spawned = ManagedLocalNode::spawn(&self.bin_dir, &self.data_dir)?;
        *guard = Some(spawned);
        Ok(())
    }

    /// 强制重启受管本地节点子进程（例如切换到新远程空间或重新配对 `node.json` 后立即生效）。
    pub fn restart_local_node(&self) -> Result<(), String> {
        let mut guard = self
            .local_node
            .lock()
            .map_err(|_| "本地节点锁已损坏".to_string())?;
        if let Some(mut node) = guard.take() {
            node.shutdown();
        }
        let spawned = ManagedLocalNode::spawn(&self.bin_dir, &self.data_dir)?;
        *guard = Some(spawned);
        Ok(())
    }

    /// 原子热切换双模连接配置并持久化至 `{data_dir}/desktop-profile.json`：
    /// 先准备并校验目标运行态（启动新服务 / 持久化配置），全部成功后才停止旧服务；
    /// 任一步骤失败时自动回滚配置文件、内存状态与原运行服务，避免半吊子状态。
    pub fn apply_connection_profile(&self, next: PersistedDesktopProfile) -> Result<(), String> {
        self.apply_connection_profile_with_node_reload(next, false)
    }

    pub fn apply_connection_profile_with_node_reload(
        &self,
        next: PersistedDesktopProfile,
        force_restart_local_node: bool,
    ) -> Result<(), String> {
        let prev_profile = self.current_profile();
        let prev_status = self.latest_status.lock().clone();
        let prev_had_local_server = self
            .server
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|_| true))
            .unwrap_or(false);
        let prev_had_local_node = self
            .local_node
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|_| true))
            .unwrap_or(false);

        match next.mode {
            DesktopMode::Remote => {
                // 1. 先按需拉起或重启受管本地工作节点（失败时不触碰旧本地主控与配置文件）
                if next.attach_local_node {
                    if force_restart_local_node || prev_profile.remote_url != next.remote_url {
                        self.restart_local_node()?;
                    } else {
                        self.sync_local_node(true)?;
                    }
                }
                // 2. 写新配置（失败时回滚新拉起的本地工作节点）
                if let Err(err) = save_profile(&self.data_dir, &next) {
                    if !prev_had_local_node {
                        self.stop_local_node();
                    }
                    return Err(err);
                }
                // 3. 提交内存状态，再关闭不再需要的旧服务
                *self.profile.lock() = next.clone();
                self.bump_profile_generation();
                *self.latest_status.lock() =
                    initial_mapped_status_for_profile(&next, self.spec.mcp_port);
                if !next.attach_local_node {
                    self.stop_local_node();
                }
                self.stop_local_server(true);
                Ok(())
            }
            DesktopMode::Local => {
                // 1. 先确认本地主控可启动（失败时不触碰旧配置与受管本地工作节点）
                if !local_engine_available() {
                    return Err("当前桌面端为纯远程客户端构建，未包含本地引擎".to_string());
                }
                self.ensure_local_server_running()?;
                // 2. 写新配置（失败时回滚新启动的本地主控并恢复旧配置/内存状态）
                if let Err(err) = save_profile(&self.data_dir, &next) {
                    if !prev_had_local_server {
                        self.stop_local_server(true);
                    }
                    let _ = save_profile(&self.data_dir, &prev_profile);
                    *self.profile.lock() = prev_profile;
                    *self.latest_status.lock() = prev_status;
                    return Err(err);
                }
                // 3. 提交内存状态，再优雅停掉旧的受管本地工作节点
                *self.profile.lock() = next.clone();
                self.bump_profile_generation();
                *self.latest_status.lock() =
                    initial_mapped_status_for_profile(&next, self.spec.mcp_port);
                if prev_had_local_node {
                    self.stop_local_node();
                }
                Ok(())
            }
        }
    }

    /// 退出当前连接并返回初始登录引导页：
    /// 清理受管本地工作节点与 `node.json` 凭据；当具备本地主控时切回 `Local` 引导态并重新拉起本地主控。
    pub fn logout_connection(&self) -> Result<(), String> {
        let prev = self.current_profile();
        let next = PersistedDesktopProfile {
            initialized: false,
            mode: if local_engine_available() {
                DesktopMode::Local
            } else {
                prev.mode
            },
            remote_url: prev.remote_url,
            remote_token: String::new(),
            remote_username: prev.remote_username,
            remote_role: String::new(),
            attach_local_node: false,
        };
        save_profile(&self.data_dir, &next)?;
        *self.profile.lock() = next.clone();
        self.bump_profile_generation();
        *self.latest_status.lock() = initial_mapped_status_for_profile(&next, self.spec.mcp_port);
        self.stop_local_node();
        let node_cfg_path = self.data_dir.join("node.json");
        if let Err(err) = std::fs::remove_file(&node_cfg_path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!(
                "[nexus-desktop] 登出清理 {} 失败: {err}",
                node_cfg_path.display()
            );
        }
        if local_engine_available() {
            if let Err(err) = self.ensure_local_server_running() {
                eprintln!("[nexus-desktop] 登出切回本地引导态时拉起本地主控失败: {err}");
            }
        } else {
            self.stop_local_server(false);
        }
        Ok(())
    }

    /// 桌面端退出时统一关闭本地服务与受管本地节点。
    pub fn shutdown_server(&self, include_tunnel: bool) {
        self.full_exit_requested.store(true, Ordering::SeqCst);
        self.stop_local_node();
        self.stop_local_server(include_tunnel);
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

pub fn initial_mapped_status_for_profile(
    profile: &PersistedDesktopProfile,
    mcp_port: u16,
) -> MappedStatus {
    if !profile.initialized {
        return MappedStatus {
            color: LightColor::Yellow,
            tooltip: "Nexus MCP · 等待初始化配置".to_string(),
            tunnel_configured: false,
            tunnel_running: false,
            server_instance_key: String::new(),
            pending_approvals_count: 0,
            pending_approval_latest_seq: 0,
            pending_approval_summary: None,
            pending_approval_rule: None,
        };
    }
    match profile.mode {
        DesktopMode::Local => initial_mapped_status(mcp_port),
        DesktopMode::Remote => MappedStatus {
            color: LightColor::Yellow,
            tooltip: if profile.remote_url.trim().is_empty() {
                "Nexus MCP 远程模式 · 待配置".to_string()
            } else {
                format!("Nexus MCP 远程模式 · 连接 {}…", profile.remote_url)
            },
            tunnel_configured: false,
            tunnel_running: false,
            server_instance_key: String::new(),
            pending_approvals_count: 0,
            pending_approval_latest_seq: 0,
            pending_approval_summary: None,
            pending_approval_rule: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{build_remote_http_client, load_profile};
    use std::fs;

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_test_state(dir: &Path) -> DesktopSharedState {
        let profile = load_profile(dir);
        DesktopSharedState {
            bin_dir: dir.to_path_buf(),
            data_dir: dir.to_path_buf(),
            log_dir: dir.join("logs"),
            self_exe: dir.join("nexus-mcp"),
            spec: ServerLaunchSpec {
                program: dir.join("missing-server"),
                args: Vec::new(),
                working_dir: dir.to_path_buf(),
                panel_port: 8788,
                mcp_port: 8787,
                config_path: Some(dir.join("config.json")),
            },
            start_minimized: false,
            server: Arc::new(StdMutex::new(None)),
            local_node: StdMutex::new(None),
            latest_status: Mutex::new(initial_mapped_status_for_profile(&profile, 8787)),
            dismissed_approval_seq: AtomicU64::new(0),
            profile: Mutex::new(profile),
            switch_lock: AsyncMutex::new(()),
            profile_generation: AtomicU64::new(0),
            remote_http: build_remote_http_client(Duration::from_secs(5)).unwrap(),
            full_exit_requested: AtomicBool::new(false),
            shutdown_timeout: Duration::from_millis(200),
        }
    }

    #[test]
    fn switching_to_remote_mode_persists_profile_and_updates_info_payload() {
        let dir = unique_temp_dir("nexus-state-switch");
        let state = make_test_state(&dir);

        let https_prefix = concat!("ht", "tps://");
        let target = PersistedDesktopProfile {
            initialized: true,
            mode: DesktopMode::Remote,
            remote_url: format!("{https_prefix}hub.example.com:8788"),
            remote_token: "secret-token".to_string(),
            remote_username: String::new(),
            remote_role: String::new(),
            attach_local_node: false,
        };
        state.apply_connection_profile(target.clone()).unwrap();

        let reloaded = load_profile(&dir);
        assert_eq!(reloaded, target);

        let info = state.info_payload(true, false);
        assert!(info.initialized);
        assert_eq!(info.mode, DesktopMode::Remote);
        assert_eq!(info.remote_url, target.remote_url);
        assert!(info.remote_token_configured);
        assert!(!info.attach_local_node);
        assert_eq!(info.local_engine_available, local_engine_available());

        let json_val = serde_json::to_value(&info).unwrap();
        assert_eq!(json_val["initialized"], true);
        assert_eq!(json_val["mode"], "remote");
        assert_eq!(json_val["remoteTokenConfigured"], true);
        assert_eq!(json_val["attachLocalNode"], false);
        assert_eq!(json_val["localEngineAvailable"], local_engine_available());
        assert_eq!(json_val["panelPort"], 8788);
        assert_eq!(json_val["mcpPort"], 8787);

        let conn_val = serde_json::to_value(state.connection_config()).unwrap();
        assert_eq!(conn_val["initialized"], true);
        assert_eq!(conn_val["mode"], "remote");
        assert_eq!(conn_val["remoteToken"], "");
        assert_eq!(conn_val["remoteTokenConfigured"], true);
        assert_eq!(conn_val["localEngineAvailable"], local_engine_available());

        state.logout_connection().unwrap();
        let after_logout = state.info_payload(false, false);
        assert!(!after_logout.initialized);
        assert!(!after_logout.remote_token_configured);
        assert_eq!(after_logout.remote_url, target.remote_url);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_connection_profile_local_failure_preserves_remote_profile_and_state() {
        let dir = unique_temp_dir("nexus-state-rollback-local");
        let state = make_test_state(&dir);

        let https_prefix = concat!("ht", "tps://");
        let remote = PersistedDesktopProfile {
            initialized: true,
            mode: DesktopMode::Remote,
            remote_url: format!("{https_prefix}hub.example.com:8788"),
            remote_token: "secret-token".to_string(),
            remote_username: String::new(),
            remote_role: String::new(),
            attach_local_node: false,
        };
        state.apply_connection_profile(remote.clone()).unwrap();

        // 切回 Local，但 spec.program 指向不存在的 missing-server -> 必须失败且完整保留 Remote 配置与状态
        let to_local = PersistedDesktopProfile {
            initialized: true,
            mode: DesktopMode::Local,
            remote_url: remote.remote_url.clone(),
            remote_token: remote.remote_token.clone(),
            remote_username: String::new(),
            remote_role: String::new(),
            attach_local_node: false,
        };
        assert!(state.apply_connection_profile(to_local).is_err());
        assert_eq!(state.current_profile(), remote);
        assert_eq!(load_profile(&dir), remote);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_connection_profile_remote_attach_node_failure_rolls_back_profile_and_state() {
        let dir = unique_temp_dir("nexus-state-rollback-remote");
        let state = make_test_state(&dir);
        let initial = state.current_profile();

        let https_prefix = concat!("ht", "tps://");
        // bin_dir 下没有 nexus-node 可执行文件，attach_local_node=true 必然启动失败 -> 不得污染持久化与内存状态
        let bad_remote = PersistedDesktopProfile {
            initialized: true,
            mode: DesktopMode::Remote,
            remote_url: format!("{https_prefix}hub.example.com:8788"),
            remote_token: "secret-token".to_string(),
            remote_username: String::new(),
            remote_role: String::new(),
            attach_local_node: true,
        };
        assert!(state.apply_connection_profile(bad_remote).is_err());
        assert_eq!(state.current_profile(), initial);
        assert_eq!(load_profile(&dir), initial);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn profile_generation_guards_stale_token_update_and_managed_node_snapshot() {
        let dir = unique_temp_dir("nexus-state-generation");
        let state = make_test_state(&dir);
        let https_prefix = concat!("ht", "tps://");

        let account_a = PersistedDesktopProfile {
            initialized: true,
            mode: DesktopMode::Remote,
            remote_url: format!("{https_prefix}hub-a.example.com"),
            remote_token: "tok-a-old".to_string(),
            remote_username: "alice".to_string(),
            remote_role: "user".to_string(),
            attach_local_node: false,
        };
        state.apply_connection_profile(account_a.clone()).unwrap();
        let gen_a = state.current_profile_generation();
        assert!(gen_a >= 1);

        // 同一代次内修改密码应成功更新 token 并推进代次
        assert!(
            state
                .update_remote_token_if_unchanged(gen_a, &account_a, "tok-a-new")
                .unwrap()
        );
        assert_eq!(state.current_profile().remote_token, "tok-a-new");
        let gen_after_pw = state.current_profile_generation();
        assert_eq!(gen_after_pw, gen_a + 1);

        // 切到账号 B 后，旧代次 gen_after_pw 与旧账号快照均不得覆盖账号 B 的 token
        let account_b = PersistedDesktopProfile {
            initialized: true,
            mode: DesktopMode::Remote,
            remote_url: format!("{https_prefix}hub-b.example.com"),
            remote_token: "tok-b-live".to_string(),
            remote_username: "bob".to_string(),
            remote_role: "user".to_string(),
            attach_local_node: false,
        };
        state.apply_connection_profile(account_b.clone()).unwrap();
        assert!(
            !state
                .update_remote_token_if_unchanged(gen_after_pw, &account_a, "stale-a-tok")
                .unwrap()
        );
        assert_eq!(state.current_profile().remote_token, "tok-b-live");
        assert_eq!(load_profile(&dir).remote_token, "tok-b-live");

        // 模拟启动后台配对完成后发现已切换账号，matches_managed_node_snapshot 必须返回 false
        assert!(!state.matches_managed_node_snapshot(gen_after_pw, &account_a));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn logout_connection_removes_node_credentials_and_bumps_generation() {
        let dir = unique_temp_dir("nexus-state-logout-clean");
        let mut state = make_test_state(&dir);
        state.spec.panel_port = 0;
        state.spec.mcp_port = 0;
        state.shutdown_timeout = Duration::from_millis(50);
        #[cfg(windows)]
        {
            let sys_root = env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
            state.spec.program = PathBuf::from(sys_root).join("System32").join("ping.exe");
            state.spec.args = vec!["-n".to_string(), "10".to_string(), "127.0.0.1".to_string()];
        }
        #[cfg(unix)]
        {
            state.spec.program = PathBuf::from("/bin/sleep");
            state.spec.args = vec!["10".to_string()];
        }

        let https_prefix = concat!("ht", "tps://");
        let remote = PersistedDesktopProfile {
            initialized: true,
            mode: DesktopMode::Remote,
            remote_url: format!("{https_prefix}hub.example.com"),
            remote_token: "tok-remote".to_string(),
            remote_username: "alice".to_string(),
            remote_role: "user".to_string(),
            attach_local_node: false,
        };
        state.apply_connection_profile(remote).unwrap();

        let node_json = dir.join("node.json");
        fs::write(
            &node_json,
            r#"{"nodeId":"n1","nodeToken":"secret","hubUrl":"https://hub.example.com"}"#,
        )
        .unwrap();
        let gen_before = state.current_profile_generation();

        state.logout_connection().unwrap();

        assert!(!node_json.exists(), "登出必须清理 node.json 中的节点凭据");
        assert!(state.current_profile_generation() > gen_before);
        if local_engine_available() {
            assert_eq!(state.current_profile().mode, DesktopMode::Local);
            let server_running = state
                .server
                .lock()
                .ok()
                .and_then(|mut g| g.as_mut().map(|s| s.is_running()))
                .unwrap_or(false);
            assert!(server_running, "登出切回 Local 引导态后应重新拉起本地主控");
        }

        state.shutdown_server(false);
        let _ = fs::remove_dir_all(&dir);
    }
}
