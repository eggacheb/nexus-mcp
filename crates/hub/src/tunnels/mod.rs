//! 公网隧道单通道互斥编排器（`none` / `external` / `quick` / `tailscale` / `named`）与公网可达性探测。
//!
//! 100% 对齐 `crates/tray` 三色状态灯映射（`state: "up" | "down" | "connecting" | "unavailable" | "unconfigured"`）
//! 与 WebUI `AccessPage` 控制契约。

mod cloudflared_bin;
mod named_tunnel;
mod probe;
mod quick_tunnel;
mod relay_tunnel;
mod tailscale;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;
use serde_json::json;
use tokio::sync::RwLock;

use crate::config::{AppConfig, IngressMode, TunnelMode, save_config_to_path};
use crate::log_store::LogStore;

use self::named_tunnel::NamedManager;
use self::quick_tunnel::QuickManager;
use self::relay_tunnel::RelayTunnelManager;
use self::tailscale::TailscaleManager;

pub use self::relay_tunnel::RelayTunnelInfo;

pub use cloudflared_bin::{
    CLOUDFLARED_DARWIN_ARM64_SHA256, CLOUDFLARED_DARWIN_ARM64_URL, CLOUDFLARED_VERSION,
    CLOUDFLARED_WIN_AMD64_SHA256, CLOUDFLARED_WIN_AMD64_URL, default_cloudflared_cache_dir,
};
pub use probe::{
    DEFAULT_METRICS_PORT, MetricsProbe, ProbeResult, probe_cloudflared_metrics,
    probe_public_tunnel,
};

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
pub struct NamedRouteConfigResult {
    pub hostname: String,
    pub local_port: u16,
    pub config_path: String,
    pub dns_routed: bool,
    pub dns_note: String,
    pub restarted: bool,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relay: Option<RelayTunnelInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ingress_hint: Option<String>,
}

// ============================================================================
// Unified TunnelCoordinator
// ============================================================================

pub struct TunnelCoordinator {
    config: Arc<RwLock<AppConfig>>,
    config_path: PathBuf,
    op_lock: tokio::sync::Mutex<()>,
    mode_gen: Arc<AtomicU64>,
    quick: QuickManager,
    named: NamedManager,
    tailscale: TailscaleManager,
    relay: RelayTunnelManager,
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
        let data_dir = config_path
            .parent()
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(|| log_dir.clone());
        Arc::new(Self {
            config: Arc::clone(&config),
            config_path,
            op_lock: tokio::sync::Mutex::new(()),
            mode_gen: Arc::new(AtomicU64::new(0)),
            quick: QuickManager::new(Arc::clone(&logs)),
            named: NamedManager::new(data_dir, log_dir, Arc::clone(&config), Arc::clone(&logs)),
            tailscale: TailscaleManager::new(Arc::clone(&logs)),
            relay: RelayTunnelManager::new(config, Arc::clone(&logs)),
            on_public_urls_change,
            logs,
        })
    }

    pub fn set_probe_token(&self, token: String) {
        self.relay.set_probe_token(token);
    }

    pub fn sync_relay_ingress(&self, mode: IngressMode) {
        self.relay.sync_ingress_mode(mode);
    }

    pub async fn relay_info(&self) -> RelayTunnelInfo {
        let cfg = self.config.read().await;
        self.relay.info(&cfg)
    }

    pub async fn reconnect_relay(self: &Arc<Self>, local_port: u16) {
        let coord = Arc::clone(self);
        let on_change = Arc::new(move || coord.sync_dynamic_urls());
        self.relay.start(local_port, on_change).await;
        self.sync_dynamic_urls();
    }

    pub async fn disconnect_relay(&self) {
        self.relay.stop().await;
        self.sync_dynamic_urls();
    }

    pub async fn active_mode(&self) -> TunnelMode {
        self.config.read().await.effective_tunnel_mode()
    }

    pub async fn named_ingress_hint(&self, target_url: &str, local_port: u16) -> Option<String> {
        let cfg = self.config.read().await;
        if cfg.effective_tunnel_mode() != TunnelMode::Named && cfg.tunnel.is_none() {
            return None;
        }
        let cfg_path = cfg
            .tunnel
            .as_ref()
            .and_then(|t| t.config_path.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| cloudflared_bin::home_dir().join(".cloudflared").join("config.yml"));
        let yml = std::fs::read_to_string(&cfg_path).ok()?;
        probe::check_named_ingress_hint(&yml, target_url, local_port)
    }

    /// 经用户显式确认后：备份并更新 `config.yml` 的 `ingress` 规则、调用 `cloudflared tunnel route dns` 自动配 DNS，并重启命名隧道。
    pub async fn configure_named_route(
        &self,
        target_url: &str,
        local_port: u16,
    ) -> Result<NamedRouteConfigResult, TunnelOpError> {
        let _guard = self.op_lock.lock().await;
        let normalized = crate::config::normalize_public_url(Some(target_url))
            .map_err(TunnelOpError::bad_request)?
            .ok_or_else(|| TunnelOpError::bad_request("请先填写合法的自定义公网 URL"))?;
        let parsed = url::Url::parse(&normalized)
            .map_err(|_| TunnelOpError::bad_request("公网 URL 格式非法"))?;
        let hostname = parsed
            .host_str()
            .map(|h| h.to_ascii_lowercase())
            .ok_or_else(|| TunnelOpError::bad_request("公网 URL 缺少主机名"))?;

        let cfg_snapshot = self.config.read().await.clone();
        let cf_bin = cloudflared_bin::resolve_cloudflared_binary(&cfg_snapshot)
            .ok_or_else(|| TunnelOpError::bad_request("未检测到 cloudflared 可执行文件"))?;
        let cfg_path = cfg_snapshot
            .tunnel
            .as_ref()
            .and_then(|t| t.config_path.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| cloudflared_bin::home_dir().join(".cloudflared").join("config.yml"));
        let meta = std::fs::symlink_metadata(&cfg_path).map_err(|_| {
            TunnelOpError::bad_request(format!(
                "找不到命名隧道配置文件（{}），请先完成 cloudflared tunnel create 初始化",
                cfg_path.display()
            ))
        })?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(TunnelOpError::bad_request(
                "命名隧道配置文件必须是常规文件（不支持符号链接或目录）",
            ));
        }

        let original_yml = std::fs::read_to_string(&cfg_path)
            .map_err(|e| TunnelOpError::runtime(format!("读取 config.yml 失败：{e}")))?;
        let updated_yml = probe::upsert_named_ingress_rule(&original_yml, &hostname, local_port)
            .map_err(TunnelOpError::bad_request)?;

        if updated_yml != original_yml {
            let base_name = cfg_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "config.yml".to_string());
            let backup_path =
                cfg_path.with_file_name(format!("{base_name}.bak.{}", crate::oauth::now_ms()));
            std::fs::copy(&cfg_path, &backup_path)
                .map_err(|e| TunnelOpError::runtime(format!("备份 config.yml 失败：{e}")))?;
            let tmp_path =
                cfg_path.with_file_name(format!("{base_name}.tmp.{}", std::process::id()));
            std::fs::write(&tmp_path, &updated_yml)
                .map_err(|e| TunnelOpError::runtime(format!("写入临时 config.yml 失败：{e}")))?;
            if let Err(e) = std::fs::rename(&tmp_path, &cfg_path) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(TunnelOpError::runtime(format!("替换 config.yml 失败：{e}")));
            }
        }

        // 自动执行 cloudflared tunnel route dns（失败不回滚 config.yml，返回清晰说明）
        let (dns_routed, mut dns_note) = if let Some(tunnel_id) = probe::parse_tunnel_id(&updated_yml) {
            let mut cmd = tokio::process::Command::new(&cf_bin);
            cmd.args(["tunnel", "route", "dns", &tunnel_id, &hostname])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true);
            cloudflared_bin::configure_hidden_command(&mut cmd);
            match tokio::time::timeout(std::time::Duration::from_secs(15), cmd.output()).await {
                Ok(Ok(out)) if out.status.success() => (true, "DNS CNAME 已自动配置".to_string()),
                Ok(Ok(out)) => {
                    let combined = format!(
                        "{} {}",
                        String::from_utf8_lossy(&out.stdout),
                        String::from_utf8_lossy(&out.stderr)
                    );
                    let lower = combined.to_ascii_lowercase();
                    if lower.contains("already exists") || lower.contains("cname") && lower.contains("exist") {
                        (true, "DNS 记录已存在，无需重复创建".to_string())
                    } else {
                        let secrets = self.logs.effective_secrets();
                        let safe = crate::log_store::sanitize_single_line(&combined, 180, &secrets);
                        (
                            false,
                            format!(
                                "config.yml 已更新，但自动配置 DNS 失败（{}；请确认已执行 cloudflared tunnel login 或手动添加 CNAME）",
                                safe
                            ),
                        )
                    }
                }
                Ok(Err(e)) => {
                    let secrets = self.logs.effective_secrets();
                    let safe = crate::log_store::sanitize_single_line(&e.to_string(), 180, &secrets);
                    (
                        false,
                        format!("config.yml 已更新，但调用 cloudflared 失败（{safe}）"),
                    )
                }
                Err(_) => (
                    false,
                    "config.yml 已更新，但自动配置 DNS 超时（请检查网络代理或手动添加 CNAME）"
                        .to_string(),
                ),
            }
        } else {
            (
                false,
                "config.yml 已更新，但未解析到合法的 tunnel ID，请手动添加 DNS CNAME 记录"
                    .to_string(),
            )
        };

        // 重启命名隧道让新 ingress 规则生效；仅当本进程实际拉起托管进程时记为 restarted=true
        let mut restarted = false;
        if cfg_snapshot.effective_tunnel_mode() == TunnelMode::Named
            && cfg_snapshot.tunnel.is_some()
        {
            self.named.stop_managed().await;
            let start_res = self.named.start(&cfg_snapshot).await?;
            restarted = start_res.started == Some(true);
            if !restarted {
                dns_note.push_str("；检测到外部 cloudflared 进程仍在运行，请手动重启该进程使新规则生效");
            }
        }
        self.sync_dynamic_urls();

        Ok(NamedRouteConfigResult {
            hostname,
            local_port,
            config_path: cfg_path.to_string_lossy().into_owned(),
            dns_routed,
            dns_note,
            restarted,
        })
    }

    pub async fn is_ephemeral(&self) -> bool {
        self.active_mode().await == TunnelMode::Quick
    }

    pub async fn active_public_url(&self) -> String {
        let cfg = self.config.read().await;
        match cfg.effective_tunnel_mode() {
            TunnelMode::None => cfg.tunnel_url.as_deref().unwrap_or("").trim().to_string(),
            TunnelMode::Relay => self.relay.current_url(&cfg).unwrap_or_default(),
            TunnelMode::External => cfg.external_public_url().unwrap_or("").to_string(),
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

    /// 供临时媒体链签发使用的活跃公网入口（中继模式保留 `/t/<slug>` 前缀，其他模式自动剥离 `/mcp` 等尾路径；Tailscale 仅在 `funnel_active == true` 时返回）。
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
        if cfg.effective_tunnel_mode() == TunnelMode::Relay {
            return self.relay.current_url(&cfg).map(|u| {
                u.trim()
                    .trim_end_matches('/')
                    .trim_end_matches("/mcp")
                    .trim_end_matches('/')
                    .to_string()
            });
        }
        if let Some(ref pub_url) = cfg.public_url
            && let Some(origin) = normalize_media_origin(pub_url)
        {
            return Some(origin);
        }
        match cfg.effective_tunnel_mode() {
            TunnelMode::None => None,
            TunnelMode::Relay => None,
            TunnelMode::External => cfg.external_public_url().and_then(normalize_media_origin),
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
        if let Some(u) = self.relay.cached_url() {
            urls.push(u);
        }
        if let Some(u) = self.quick.current_url() {
            urls.push(u);
        }
        if let Some(u) = self.tailscale.cached_info().and_then(|t| t.url) {
            urls.push(u);
        }
        (self.on_public_urls_change)(urls);
    }

    /// 切换公网隧道渠道：
    /// 1. 立即递增代际序号并落盘 `tunnel_mode`（永不阻塞于下载/连网/进程扫描，也不因环境未就绪强行打回 `none`）；
    /// 2. 实际关停旧隧道与拉起新隧道在后台串行任务中执行，并受代际序号保护，快速连点切换时自动跳过过期任务并清理孤儿进程。
    pub async fn switch_mode(
        self: &Arc<Self>,
        next_mode: TunnelMode,
        local_port: u16,
    ) -> Result<(TunnelMode, TunnelMode), TunnelOpError> {
        let target_gen = self.mode_gen.fetch_add(1, Ordering::SeqCst) + 1;

        let (active_mode, cfg_snapshot) = {
            let mut cfg = self.config.write().await;
            let prev = cfg.effective_tunnel_mode();
            if next_mode == TunnelMode::Named && cfg.tunnel.is_none() {
                let default_cfg = cloudflared_bin::home_dir()
                    .join(".cloudflared")
                    .join("config.yml");
                if default_cfg.is_file() {
                    cfg.tunnel = Some(crate::config::TunnelConfig {
                        cloudflared_path: None,
                        config_path: None,
                        auto_start: Some(true),
                        auto_restart: Some(true),
                        metrics_port: None,
                    });
                }
            }
            cfg.tunnel_mode = Some(next_mode);
            save_config_to_path(&self.config_path, &cfg)
                .map_err(|e| TunnelOpError::runtime(format!("保存隧道配置失败：{e}")))?;
            (prev, cfg.clone())
        };

        // 立刻置好乐观连接态，使本次 HTTP 200 返回的 status 立即呈现平滑状态而非旧错误
        match next_mode {
            TunnelMode::None | TunnelMode::External => {
                self.quick.clear_starting();
                self.tailscale.mark_activating(false);
                self.named.mark_starting(false);
                self.relay.mark_connecting(false);
            }
            TunnelMode::Relay => {
                self.quick.clear_starting();
                self.tailscale.mark_activating(false);
                self.named.mark_starting(false);
                self.relay.mark_connecting(cfg_snapshot.relay.is_some());
            }
            TunnelMode::Quick => {
                self.tailscale.mark_activating(false);
                self.named.mark_starting(false);
                self.relay.mark_connecting(false);
                self.quick.mark_starting();
            }
            TunnelMode::Tailscale => {
                self.quick.clear_starting();
                self.named.mark_starting(false);
                self.relay.mark_connecting(false);
                self.tailscale.mark_activating(true);
            }
            TunnelMode::Named => {
                self.quick.clear_starting();
                self.tailscale.mark_activating(false);
                self.relay.mark_connecting(false);
                let named_ready = cfg_snapshot.tunnel.is_some()
                    && cloudflared_bin::resolve_cloudflared_binary(&cfg_snapshot).is_some();
                self.named.mark_starting(named_ready);
            }
        }
        self.sync_dynamic_urls();

        let coord = Arc::clone(self);
        tokio::spawn(async move {
            let _guard = coord.op_lock.lock().await;

            // 获取 op_lock 后第一时间检查代际序号：若已有更新的切换请求接管，立即退出，避免误停新目标通道
            if coord.mode_gen.load(Ordering::SeqCst) != target_gen {
                return;
            }

            // 先清理与目标模式不同的旧通道
            if next_mode != TunnelMode::Relay {
                coord.relay.stop().await;
            }
            if next_mode != TunnelMode::Quick && coord.quick.is_running() {
                coord.quick.stop().await;
            }
            if (active_mode == TunnelMode::Tailscale
                || coord.tailscale.cached_info().is_some_and(|t| t.funnel_active))
                && next_mode != TunnelMode::Tailscale
            {
                coord.tailscale.stop().await;
            }
            if next_mode != TunnelMode::Named {
                coord.named.stop_managed().await;
            }
            coord.sync_dynamic_urls();

            // 若停旧期间用户又切了新模式，直接放弃旧激活任务
            if coord.mode_gen.load(Ordering::SeqCst) != target_gen {
                return;
            }

            match next_mode {
                TunnelMode::None | TunnelMode::External => {}
                TunnelMode::Relay => {
                    if cfg_snapshot.relay.is_some() {
                        let coord_cb = Arc::clone(&coord);
                        coord
                            .relay
                            .start(local_port, Arc::new(move || coord_cb.sync_dynamic_urls()))
                            .await;
                        if coord.mode_gen.load(Ordering::SeqCst) != target_gen {
                            coord.relay.stop().await;
                        }
                    } else {
                        coord.relay.mark_connecting(false);
                    }
                }
                TunnelMode::Quick => {
                    if let Err(err) = coord.quick.start(local_port, &cfg_snapshot).await {
                        coord.logs.warn(
                            "panel.tunnel_async_start_failed",
                            &[("mode", json!("quick")), ("err", json!(err.message))],
                        );
                    }
                    if coord.mode_gen.load(Ordering::SeqCst) != target_gen {
                        coord.quick.stop().await;
                    }
                }
                TunnelMode::Tailscale => match coord.tailscale.start(local_port).await {
                    Ok(res) => {
                        if coord.mode_gen.load(Ordering::SeqCst) != target_gen {
                            coord.tailscale.stop().await;
                        } else if let Some(ts_u) = res.tailscale_url {
                            let mut cfg = coord.config.write().await;
                            if cfg.effective_tunnel_mode() == TunnelMode::Tailscale
                                && cfg.tailscale_url.as_deref() != Some(ts_u.as_str())
                            {
                                cfg.tailscale_url = Some(ts_u);
                                if let Err(save_err) =
                                    save_config_to_path(&coord.config_path, &cfg)
                                {
                                    coord.logs.warn(
                                        "tunnel.config_save_failed",
                                        &[("err", json!(save_err))],
                                    );
                                }
                            }
                        }
                    }
                    Err(err) => {
                        coord.logs.warn(
                            "panel.tunnel_async_start_failed",
                            &[("mode", json!("tailscale")), ("err", json!(err.message))],
                        );
                    }
                },
                TunnelMode::Named => {
                    if cfg_snapshot.tunnel.is_some()
                        && cloudflared_bin::resolve_cloudflared_binary(&cfg_snapshot).is_some()
                    {
                        if let Err(err) = coord.named.start(&cfg_snapshot).await {
                            coord.named.set_start_error(err.message.clone());
                            coord.logs.warn(
                                "panel.tunnel_async_start_failed",
                                &[("mode", json!("named")), ("err", json!(err.message))],
                            );
                        }
                        if coord.mode_gen.load(Ordering::SeqCst) != target_gen {
                            coord.named.stop_managed().await;
                        }
                    } else {
                        coord.named.mark_starting(false);
                    }
                }
            }

            coord.sync_dynamic_urls();
        });

        Ok((active_mode, next_mode))
    }

    pub async fn start(self: &Arc<Self>, local_port: u16) -> Result<TunnelStartResult, TunnelOpError> {
        let _guard = self.op_lock.lock().await;
        let cfg_snapshot = self.config.read().await.clone();
        let mode = cfg_snapshot.effective_tunnel_mode();
        let res = match mode {
            TunnelMode::None => {
                return Err(TunnelOpError::bad_request(
                    "当前未启用隧道管理（请先选择一种隧道渠道）",
                ));
            }
            TunnelMode::Relay => {
                if cfg_snapshot.relay.is_none() {
                    return Err(TunnelOpError::bad_request("请先登录云端账号"));
                }
                let coord_cb = Arc::clone(self);
                self.relay
                    .start(local_port, Arc::new(move || coord_cb.sync_dynamic_urls()))
                    .await;
                TunnelStartResult {
                    started: Some(true),
                    pid: None,
                    reason: None,
                    active: Some(true),
                    tailscale_url: None,
                }
            }
            TunnelMode::External => {
                return Err(TunnelOpError::bad_request(
                    "外部反代由本机 SSH 隧道或外部反代托管，无需在面板内启动，可点击「探测」验证连通性",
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
                        if let Err(save_err) = save_config_to_path(&self.config_path, &cfg) {
                            self.logs.warn(
                                "tunnel.config_save_failed",
                                &[("err", json!(save_err))],
                            );
                        }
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
            TunnelMode::External => {
                return Err(TunnelOpError::bad_request(
                    "外部反代由本机 SSH 隧道或外部反代托管，无需在面板内停止",
                ));
            }
            TunnelMode::Relay => self.relay.stop().await,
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
                    relay: Some(self.relay.info(&cfg)),
                    ingress_hint: None,
                }
            }
            TunnelMode::Relay => {
                let r = self.relay.info(&cfg);
                if !r.configured {
                    TunnelStatus {
                        mode: "relay".to_string(),
                        state: "unconfigured".to_string(),
                        label: "待登录".to_string(),
                        detail: Some("登录云端服务账号后自动打通公网入口，历史记录与工作区仍保存在本机".to_string()),
                        ephemeral: Some(false),
                        url: None,
                        public_url: None,
                        process: None,
                        quick: None,
                        tailscale: None,
                        relay: Some(r),
                        ingress_hint: None,
                    }
                } else if r.connected {
                    let space = r.space_url.clone();
                    TunnelStatus {
                        mode: "relay".to_string(),
                        state: "up".to_string(),
                        label: "已连接".to_string(),
                        detail: Some("云端服务在线，数据与记录仍保存在本机".to_string()),
                        ephemeral: Some(false),
                        url: space.clone(),
                        public_url: space,
                        process: None,
                        quick: None,
                        tailscale: None,
                        relay: Some(r),
                        ingress_hint: None,
                    }
                } else if r.auth_failed {
                    TunnelStatus {
                        mode: "relay".to_string(),
                        state: "down".to_string(),
                        label: "登录失效".to_string(),
                        detail: r
                            .error
                            .clone()
                            .or_else(|| Some("云端登录凭据已失效，请重新登录".to_string())),
                        ephemeral: Some(false),
                        url: r.space_url.clone(),
                        public_url: r.space_url.clone(),
                        process: None,
                        quick: None,
                        tailscale: None,
                        relay: Some(r),
                        ingress_hint: None,
                    }
                } else if r.connecting {
                    TunnelStatus {
                        mode: "relay".to_string(),
                        state: "connecting".to_string(),
                        label: "连接中".to_string(),
                        detail: r
                            .error
                            .clone()
                            .or_else(|| Some("正在连接云端服务…".to_string())),
                        ephemeral: Some(false),
                        url: r.space_url.clone(),
                        public_url: r.space_url.clone(),
                        process: None,
                        quick: None,
                        tailscale: None,
                        relay: Some(r),
                        ingress_hint: None,
                    }
                } else {
                    TunnelStatus {
                        mode: "relay".to_string(),
                        state: "down".to_string(),
                        label: "已断开".to_string(),
                        detail: r
                            .error
                            .clone()
                            .or_else(|| Some("云端服务未连接".to_string())),
                        ephemeral: Some(false),
                        url: r.space_url.clone(),
                        public_url: r.space_url.clone(),
                        process: None,
                        quick: None,
                        tailscale: None,
                        relay: Some(r),
                        ingress_hint: None,
                    }
                }
            }
            TunnelMode::External => {
                let ext_url = cfg.external_public_url().map(String::from);
                if let Some(u) = ext_url {
                    TunnelStatus {
                        mode: "external".to_string(),
                        state: "up".to_string(),
                        label: "外部反代".to_string(),
                        detail: Some(
                            "使用外部 SSH 隧道或自建反代入口，支持临时媒体链，可点「探测」验活"
                                .to_string(),
                        ),
                        ephemeral: Some(false),
                        url: Some(u.clone()),
                        public_url: Some(u),
                        process: None,
                        quick: Some(self.quick.info()),
                        tailscale: None,
                        relay: None,
                        ingress_hint: None,
                    }
                } else {
                    TunnelStatus {
                        mode: "external".to_string(),
                        state: "unconfigured".to_string(),
                        label: "待填入口".to_string(),
                        detail: Some(
                            "请在下方「自定义公网 URL」填入 SSH 隧道或外部反代域名（如 https://mcp.yourdomain.com）"
                                .to_string(),
                        ),
                        ephemeral: Some(false),
                        url: None,
                        public_url: None,
                        process: None,
                        quick: Some(self.quick.info()),
                        tailscale: None,
                        relay: None,
                        ingress_hint: None,
                    }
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
                        relay: None,
                        ingress_hint: None,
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
                        relay: None,
                        ingress_hint: None,
                    }
                } else if q.running || self.quick.is_starting() {
                    TunnelStatus {
                        mode: "quick".to_string(),
                        state: "connecting".to_string(),
                        label: if q.running { "连接中" } else { "启动中" }.to_string(),
                        detail: Some("正在向 Cloudflare 申请临时域名…".to_string()),
                        ephemeral: Some(true),
                        url: None,
                        public_url: None,
                        process: None,
                        quick: Some(q),
                        tailscale: None,
                        relay: None,
                        ingress_hint: None,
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
                        relay: None,
                        ingress_hint: None,
                    }
                }
            }
            TunnelMode::Tailscale => self.tailscale.status(local_port, &cfg).await,
            TunnelMode::Named => {
                let mut s = self.named.status(&cfg).await;
                s.quick = Some(self.quick.info());
                if let Some(target_u) = cfg
                    .public_url
                    .as_deref()
                    .or(cfg.tunnel_url.as_deref())
                    .map(str::trim)
                    .filter(|u| !u.is_empty())
                {
                    let cfg_path = cfg
                        .tunnel
                        .as_ref()
                        .and_then(|t| t.config_path.as_deref())
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                        .map(PathBuf::from)
                        .unwrap_or_else(|| {
                            cloudflared_bin::home_dir()
                                .join(".cloudflared")
                                .join("config.yml")
                        });
                    if let Ok(yml) = std::fs::read_to_string(&cfg_path) {
                        s.ingress_hint = probe::check_named_ingress_hint(&yml, target_u, local_port);
                    }
                }
                s
            }
        };
        self.sync_dynamic_urls();
        st
    }

    pub async fn auto_start_if_configured(self: &Arc<Self>, local_port: u16) {
        let _guard = self.op_lock.lock().await;
        let cfg = self.config.read().await.clone();
        if cfg.effective_tunnel_mode() == TunnelMode::Relay && cfg.relay.is_some() {
            let coord_cb = Arc::clone(self);
            self.relay
                .start(local_port, Arc::new(move || coord_cb.sync_dynamic_urls()))
                .await;
            self.sync_dynamic_urls();
            return;
        }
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
    /// - 云端中继（`relay`）与临时隧道（`quick`）依附当前进程生命周期，始终退出回收；
    /// - 命名隧道（`named`）仅在 `include_tunnel == true` 时停止受管子进程（热切换 `include_tunnel == false` 时保留隧道不断线！）；
    /// - Tailscale Funnel 由系统守护进程维护，退出时不主动关闭。
    pub async fn shutdown(&self, include_tunnel: bool) {
        self.mode_gen.fetch_add(1, Ordering::SeqCst);
        let _guard = self.op_lock.lock().await;
        self.relay.stop().await;
        self.quick.stop().await;
        if include_tunnel {
            self.named.stop_managed().await;
        } else {
            self.named.detach_for_hotswap();
        }
    }

    /// 供热切换 / 快速退出使用的非阻塞关停：不等待 `op_lock` 且最多等待 200ms，确保 `/api/shutdown` 在 `<300ms` 内完成。
    pub async fn shutdown_fast(&self, include_tunnel: bool) {
        self.mode_gen.fetch_add(1, Ordering::SeqCst);
        self.relay.stop_fast().await;
        self.quick.stop_fast().await;
        if include_tunnel {
            self.named.stop_managed_fast().await;
        } else {
            self.named.detach_for_hotswap();
        }
    }
}

#[cfg(test)]
mod coordinator_tests {
    use super::*;
    use crate::config::{LogLevel, load_config_from_path};

    #[tokio::test]
    async fn switch_mode_is_nonblocking_and_never_reverts_when_env_missing() {
        let dir = std::env::temp_dir().join(format!(
            "nexus-tunnel-switch-test-{}-{}",
            std::process::id(),
            crate::oauth::now_ms()
        ));
        std::fs::create_dir_all(&dir).expect("create tempdir");
        let cfg_path = dir.join("config.json");
        let raw = serde_json::json!({
            "root": dir.to_string_lossy(),
            "token": "0123456789abcdef0123456789abcdef"
        });
        std::fs::write(&cfg_path, serde_json::to_string_pretty(&raw).unwrap())
            .expect("write config");
        let cfg = Arc::new(RwLock::new(
            load_config_from_path(&cfg_path).expect("load config"),
        ));
        let logs = Arc::new(LogStore::new(LogLevel::Info, None, vec![]));
        let coord = TunnelCoordinator::new(
            Arc::clone(&cfg),
            cfg_path.clone(),
            dir.join("logs"),
            logs,
            Arc::new(|_| {}),
        );

        let started = std::time::Instant::now();
        for target in [
            TunnelMode::External,
            TunnelMode::Tailscale,
            TunnelMode::Named,
            TunnelMode::None,
        ] {
            let (_from, to) = coord
                .switch_mode(target, 18798)
                .await
                .expect("switch_mode 不应因未安装工具而报错阻断切换");
            assert_eq!(to, target);
            assert_eq!(coord.active_mode().await, target);
            let st = coord.status(18798).await;
            assert_eq!(st.mode, target.as_str());
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "连续切换 4 次模式应几乎瞬间完成，实际耗时 {:?}",
            started.elapsed()
        );

        coord.shutdown_fast(true).await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
