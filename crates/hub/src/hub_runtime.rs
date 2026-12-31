use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::{RwLock, oneshot, watch};

use crate::approvals::ApprovalBroker;
use crate::config::{
    VERSION, load_config_from_path, load_config_from_path_without_env,
    resolve_data_dir_from_config, resolve_log_dir, save_config_to_path,
};
use crate::history_db::{HistoryDb, PruneReport};
use crate::http_dispatch::{MainHttpState, handle_main_port_request};
use crate::ingress::{GoogleCidrMatcher, IngressGuard, TrustedProxyMatcher};
use crate::log_maintenance::{LogSweepReport, sweep_disk_logs_in_dir};
use crate::log_store::LogStore;
use crate::media::MediaLinkStore;
use crate::node_dist::spawn_lan_discovery_responder;
use crate::node_hub::NodeHub;
use crate::oauth::{OAuthProvider, now_ms};
use crate::panel::{
    BoxFuture, PanelDeps, PanelHandle, PanelServiceControl, collect_config_secrets,
    generate_local_panel_token, start_panel_server_with_listener, write_panel_token_file,
};
use crate::router::ExecutorRouter;
use crate::sessions::SessionRegistry;
use crate::tenants::TenantManager;
use crate::tool_calls::ToolCallStore;
use crate::tunnels::TunnelCoordinator;
use crate::upstreams::UpstreamManager;

const HTTP_LOCAL_PREFIX: &str = concat!("http:", "//127.0.0.1:");
const INITIAL_SWEEP_DELAY_SECS: u64 = 20;
const IDLE_TICK_SECS: u64 = 60;
const LIFECYCLE_PATROL_TICKS: u64 = 15;
const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 86_400_000;
const DAY_SECS: u64 = 86_400;

#[derive(Debug, Clone)]
pub struct HubStartOptions {
    pub config_path: PathBuf,
    pub enable_panel: bool,
    pub open_panel: bool,
    pub enable_lan_discovery: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleSweepOutcome {
    pub auto_archived_sessions: usize,
    pub auto_archived_ids: Vec<String>,
    pub sqlite: PruneReport,
    pub disk: LogSweepReport,
}

struct RunningListener {
    stop_tx: oneshot::Sender<()>,
    join_handle: tokio::task::JoinHandle<()>,
}

struct ServiceController {
    http_state: MainHttpState,
    config_path: PathBuf,
    log_dir: PathBuf,
    config_write_lock: Arc<tokio::sync::Mutex<()>>,
    sweep_lock: tokio::sync::Mutex<()>,
    force_disable_local: bool,
    force_disable_node_dist: bool,
    running: AtomicBool,
    mcp_port: Arc<AtomicU16>,
    listener_slot: tokio::sync::Mutex<Option<RunningListener>>,
    shutdown_tx: Mutex<Option<watch::Sender<Option<bool>>>>,
}

impl ServiceController {
    async fn bind_and_spawn_mcp(&self) -> Result<u16, String> {
        self.bind_and_spawn_mcp_with_listener(None).await
    }

    async fn bind_and_spawn_mcp_with_listener(
        &self,
        prebound: Option<TcpListener>,
    ) -> Result<u16, String> {
        let mut guard = self.listener_slot.lock().await;
        if guard.is_some() {
            return Ok(self.mcp_port.load(Ordering::Relaxed));
        }

        let (desired_port, has_token) = {
            let cfg = self.http_state.config.read().await;
            (cfg.port, !cfg.token.trim().is_empty())
        };

        let explicit_host = match std::env::var("NEXUS_MCP_HOST") {
            Ok(raw) if !raw.trim().is_empty() => {
                let ip = raw.trim().parse::<IpAddr>().map_err(|_| {
                    format!("环境变量 NEXUS_MCP_HOST 非法（必须是合法 IPv4/IPv6 地址）: {raw:?}")
                })?;
                Some(ip)
            }
            _ => None,
        };

        let listener = if let Some(l) = prebound {
            l
        } else if let Some(ip) = explicit_host {
            let addr = SocketAddr::new(ip, desired_port);
            TcpListener::bind(addr)
                .await
                .map_err(|e| format!("MCP 地址 {addr} 绑定失败: {e}"))?
        } else if has_token {
            match TcpListener::bind(format!("0.0.0.0:{desired_port}")).await {
                Ok(l) => l,
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    TcpListener::bind(format!("127.0.0.1:{desired_port}"))
                        .await
                        .map_err(|e2| format!("MCP 端口 {desired_port} 绑定失败: {e2}"))?
                }
                Err(e) => return Err(format!("MCP 端口 {desired_port} 绑定失败: {e}")),
            }
        } else {
            TcpListener::bind(format!("127.0.0.1:{desired_port}"))
                .await
                .map_err(|e| format!("MCP 端口 {desired_port} 绑定失败: {e}"))?
        };

        let actual_port = listener
            .local_addr()
            .map(|a| a.port())
            .unwrap_or(desired_port);
        self.mcp_port.store(actual_port, Ordering::Relaxed);

        let app = Router::new()
            .fallback(handle_main_port_request)
            .with_state(self.http_state.clone());

        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let join_handle = tokio::spawn(async move {
            let svc = app.into_make_service_with_connect_info::<SocketAddr>();
            let server = axum::serve(listener, svc).with_graceful_shutdown(async move {
                let _ = stop_rx.await;
            });
            let _ = server.await;
        });

        *guard = Some(RunningListener {
            stop_tx,
            join_handle,
        });
        self.running.store(true, Ordering::Relaxed);
        self.http_state
            .logs
            .info("mcp.listen", &[("port", json!(actual_port))]);
        Ok(actual_port)
    }

    async fn stop_mcp_inner(&self) -> Result<(), String> {
        let existing = {
            let mut guard = self.listener_slot.lock().await;
            guard.take()
        };
        self.running.store(false, Ordering::Relaxed);
        if let Some(run) = existing {
            let _ = run.stop_tx.send(());
            let abort_handle = run.join_handle.abort_handle();
            if tokio::time::timeout(Duration::from_millis(500), run.join_handle)
                .await
                .is_err()
            {
                abort_handle.abort();
            }
        }
        Ok(())
    }

    async fn stop_mcp_fast(&self) {
        let existing = {
            let mut guard = self.listener_slot.lock().await;
            guard.take()
        };
        self.running.store(false, Ordering::Relaxed);
        if let Some(run) = existing {
            let _ = run.stop_tx.send(());
            let abort_handle = run.join_handle.abort_handle();
            if tokio::time::timeout(Duration::from_millis(150), run.join_handle)
                .await
                .is_err()
            {
                abort_handle.abort();
            }
        }
    }

    async fn execute_lifecycle_sweep(
        &self,
        retention_days_override: Option<u32>,
    ) -> LifecycleSweepOutcome {
        let _sweep_guard = self.sweep_lock.lock().await;
        let (cfg_history_days, history_days, log_days, idle_hours) = {
            let cfg = self.http_state.config.read().await;
            let cfg_hist = cfg.effective_history_retention_days();
            (
                cfg_hist,
                retention_days_override.unwrap_or(cfg_hist),
                cfg.effective_log_retention_days(),
                cfg.effective_auto_archive_idle_hours(),
            )
        };

        self.http_state.sessions.sweep_idle();

        let mut protected = self.http_state.sessions.live_session_ids();
        protected.extend(nexus_executor::running_job_session_ids());

        let db = Arc::clone(&self.http_state.history_db);
        let sessions = Arc::clone(&self.http_state.sessions);
        let tool_calls = Arc::clone(&self.http_state.tool_calls);
        let router = Arc::clone(&self.http_state.router);
        let log_dir = self.log_dir.clone();

        let outcome = tokio::task::spawn_blocking(move || {
            db.flush_sync(Duration::from_millis(80));
            let now = now_ms();

            let auto_archived_ids = if idle_hours > 0 {
                let idle_cutoff = now.saturating_sub((idle_hours as u64).saturating_mul(HOUR_MS));
                let ids = db.auto_archive_idle_now(idle_cutoff, now, &protected);
                if !ids.is_empty() {
                    sessions.evict_archived_from_memory(&ids);
                }
                ids
            } else {
                Vec::new()
            };

            let history_cutoff = (history_days > 0)
                .then(|| now.saturating_sub((history_days as u64).saturating_mul(DAY_MS)));
            let log_cutoff = now.saturating_sub((log_days as u64).saturating_mul(DAY_MS));
            let sqlite = db.prune_expired_now(history_cutoff, log_cutoff, &protected);
            sessions.sync_retention_cutoff(cfg_history_days);
            if let Some(cutoff) = history_cutoff {
                tool_calls.prune_completed_before(cutoff);
            }

            let mut disk = sweep_disk_logs_in_dir(&log_dir, log_days);
            let (del_spills, spill_bytes) = router
                .output_store()
                .sweep_expired_spill_files(Duration::from_secs((log_days as u64).saturating_mul(DAY_SECS)));
            disk.deleted_spill_files = disk.deleted_spill_files.saturating_add(del_spills);
            disk.reclaimed_bytes = disk.reclaimed_bytes.saturating_add(spill_bytes);

            LifecycleSweepOutcome {
                auto_archived_sessions: auto_archived_ids.len(),
                auto_archived_ids,
                sqlite,
                disk,
            }
        })
        .await
        .unwrap_or_default();

        if let Some(ref tenants) = self.http_state.tenants {
            tenants.sweep_lifecycle_all().await;
        }
        outcome
    }
}

impl PanelServiceControl for ServiceController {
    fn is_mcp_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    fn mcp_port(&self) -> u16 {
        self.mcp_port.load(Ordering::Relaxed)
    }

    fn mcp_local_url(&self) -> String {
        format!("{HTTP_LOCAL_PREFIX}{}/mcp", self.mcp_port())
    }

    fn start_mcp(&self) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let _ = self.bind_and_spawn_mcp().await?;
            Ok(())
        })
    }

    fn stop_mcp(&self) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { self.stop_mcp_inner().await })
    }

    fn reload_runtime_config(&self) -> BoxFuture<'_, Result<u16, String>> {
        Box::pin(async move {
            let _lock = self.config_write_lock.lock().await;
            let mut loaded = load_config_from_path(&self.config_path)?;
            if self.force_disable_local || !self.http_state.router.is_local_enabled() {
                loaded.disable_local_executor = Some(true);
                loaded.require_target_binding = Some(true);
            }
            if self.force_disable_node_dist || self.http_state.disable_node_dist {
                loaded.disable_node_dist = Some(true);
            }
            let loaded_panel_port = loaded.panel_port;
            let old_port = self.mcp_port();
            let new_port = loaded.port;
            let secrets = collect_config_secrets(&loaded);
            self.http_state
                .logs
                .update_config(loaded.log_level, secrets);
            if let Some(ref rat) = loaded.remote_admin_token
                && !rat.trim().is_empty()
            {
                self.http_state.logs.add_pinned_secret(rat.clone());
            }
            if let Err(reason) = loaded.validated_remote_admin_token() {
                self.http_state
                    .logs
                    .error("config.remote_admin_token_invalid", &[("reason", json!(reason))]);
            }
            let hist_days = loaded.effective_history_retention_days();
            self.http_state.sessions.set_retention_days(hist_days);
            self.http_state.sessions.sync_retention_cutoff(hist_days);
            let media_cfg = loaded.resolved_upstream_media();
            self.http_state.media_store.update_limits(
                media_cfg.resolved_max_image_bytes(),
                media_cfg.resolved_max_total_bytes(),
            );
            let builtin_schema_changed = {
                let mut cfg = self.http_state.config.write().await;
                let changed = cfg.targets.is_empty() != loaded.targets.is_empty()
                    || cfg.tool_annotation_mode != loaded.tool_annotation_mode;
                *cfg = loaded.clone();
                changed
            };
            if new_port != 0 && new_port != old_port && self.is_mcp_running() {
                self.stop_mcp_inner().await?;
                self.mcp_port.store(new_port, Ordering::Relaxed);
                self.bind_and_spawn_mcp().await?;
            }
            let upstreams_changed = self.http_state.upstreams.refresh_tools(&loaded, None).await;
            if upstreams_changed || builtin_schema_changed {
                self.http_state.sessions.notify_tools_list_changed();
            }
            Ok(loaded_panel_port)
        })
    }

    fn run_lifecycle_sweep_now(
        &self,
        retention_days_override: Option<u32>,
    ) -> BoxFuture<'_, LifecycleSweepOutcome> {
        Box::pin(async move { self.execute_lifecycle_sweep(retention_days_override).await })
    }

    fn trigger_shutdown(&self, include_tunnel: bool) {
        if let Ok(guard) = self.shutdown_tx.lock()
            && let Some(ref tx) = *guard
        {
            let _ = tx.send(Some(include_tunnel));
        }
    }
}

pub struct HubServer {
    controller: Arc<ServiceController>,
    panel: Option<PanelHandle>,
    panel_token: String,
    tunnels: Arc<TunnelCoordinator>,
    sessions: Arc<SessionRegistry>,
    history_db: Arc<HistoryDb>,
    sweeper_task: tokio::task::JoinHandle<()>,
    discovery_stop_tx: watch::Sender<bool>,
    lan_discovery_active: bool,
    shutdown_rx: watch::Receiver<Option<bool>>,
    executor_lease: nexus_executor::ExecutorInstanceLease,
}

pub type HubRuntime = HubServer;

impl HubServer {
    pub async fn start(options: HubStartOptions) -> Result<Self, String> {
        Self::start_inner(options, None, None, false, false).await
    }

    pub async fn start_with_local_override(
        options: HubStartOptions,
        disable_local_override: bool,
    ) -> Result<Self, String> {
        Self::start_inner(options, None, None, disable_local_override, false).await
    }

    pub async fn start_with_overrides(
        options: HubStartOptions,
        disable_local_override: bool,
        disable_node_dist_override: bool,
    ) -> Result<Self, String> {
        Self::start_inner(
            options,
            None,
            None,
            disable_local_override,
            disable_node_dist_override,
        )
        .await
    }

    #[cfg(test)]
    pub(crate) async fn bind_test_port_pair(
        has_token: bool,
    ) -> (TcpListener, u16, TcpListener, u16) {
        let mcp_addr = if has_token { "0.0.0.0:0" } else { "127.0.0.1:0" };
        let mcp_listener = match TcpListener::bind(mcp_addr).await {
            Ok(l) => l,
            Err(e) if has_token && e.kind() == std::io::ErrorKind::PermissionDenied => {
                TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("测试绑定 127.0.0.1:0 失败")
            }
            Err(e) => panic!("测试绑定 {mcp_addr} 失败: {e}"),
        };
        let mcp_port = mcp_listener.local_addr().unwrap().port();
        let mut held = Vec::new();
        loop {
            let panel_listener = TcpListener::bind("127.0.0.1:0")
                .await
                .expect("测试绑定面板 127.0.0.1:0 失败");
            let panel_port = panel_listener.local_addr().unwrap().port();
            if panel_port != mcp_port {
                return (mcp_listener, mcp_port, panel_listener, panel_port);
            }
            held.push(panel_listener);
        }
    }

    #[cfg(test)]
    pub(crate) async fn start_with_listeners(
        options: HubStartOptions,
        mcp_listener: TcpListener,
        panel_listener: Option<TcpListener>,
    ) -> Result<Self, String> {
        Self::start_inner(options, Some(mcp_listener), panel_listener, false, false).await
    }

    async fn start_inner(
        options: HubStartOptions,
        prebound_mcp: Option<TcpListener>,
        prebound_panel: Option<TcpListener>,
        disable_local_override: bool,
        disable_node_dist_override: bool,
    ) -> Result<Self, String> {
        let prev_file_hash = load_config_from_path_without_env(&options.config_path)
            .ok()
            .and_then(|c| c.admin_password_hash);
        let mut initial_cfg = load_config_from_path(&options.config_path)?;
        let disable_local =
            initial_cfg.effective_disable_local_executor() || disable_local_override;
        if disable_local {
            initial_cfg.disable_local_executor = Some(true);
            initial_cfg.require_target_binding = Some(true);
        }
        let disable_node_dist =
            initial_cfg.effective_disable_node_dist() || disable_node_dist_override;
        if disable_node_dist {
            initial_cfg.disable_node_dist = Some(true);
        }
        // 统一账号密码模式：只要配置了管理员密码，若未指定用户名则默认 "admin"；
        // 且自动签发/轮换底层会话密钥 remoteAdminToken，部署纯服务端无需再手动配额外管理密钥。
        if initial_cfg.admin_password_hash.is_some() {
            if initial_cfg.admin_username.is_none() {
                initial_cfg.admin_username = Some("admin".to_string());
            }
            let password_changed_on_boot = prev_file_hash.is_some()
                && prev_file_hash != initial_cfg.admin_password_hash;
            let need_session_token = matches!(
                initial_cfg.validated_remote_admin_token(),
                Ok(None) | Err(_)
            );
            let explicit_env_token = std::env::var("NEXUS_REMOTE_ADMIN_TOKEN")
                .ok()
                .is_some_and(|s| !s.trim().is_empty());
            if need_session_token || (password_changed_on_boot && !explicit_env_token) {
                initial_cfg.remote_admin_token =
                    Some(crate::oauth::random_token_b64url("nxr_"));
                let _ = save_config_to_path(&options.config_path, &initial_cfg);
            } else if prev_file_hash != initial_cfg.admin_password_hash {
                let _ = save_config_to_path(&options.config_path, &initial_cfg);
            }
        }
        let data_dir = resolve_data_dir_from_config(&options.config_path);
        let log_dir = resolve_log_dir(&options.config_path);
        nexus_executor::init_output_dir(Some(log_dir.join("outputs")));

        let (history_db, seed) = HistoryDb::open_with_policies(
            &data_dir,
            initial_cfg.effective_history_retention_days(),
            initial_cfg.effective_log_retention_days(),
        )?;
        nexus_executor::seed_job_sequence(seed.max_local_job_seq);

        let local_panel_token = generate_local_panel_token();
        let mut secrets = collect_config_secrets(&initial_cfg);
        secrets.push(local_panel_token.clone());
        history_db.set_secrets(secrets.clone());
        let logs = Arc::new(LogStore::new(
            initial_cfg.log_level,
            Some(log_dir.clone()),
            secrets,
        ));
        logs.add_pinned_secret(local_panel_token.clone());
        if let Some(ref rat) = initial_cfg.remote_admin_token
            && !rat.trim().is_empty()
        {
            logs.add_pinned_secret(rat.clone());
        }
        if let Ok(env_pw) = std::env::var("NEXUS_ADMIN_PASSWORD")
            && !env_pw.is_empty()
        {
            logs.add_pinned_secret(env_pw);
        }
        logs.attach_history_db(Arc::clone(&history_db), &seed.recent_logs);
        if let Err(reason) = initial_cfg.validated_remote_admin_token() {
            logs.error("config.remote_admin_token_invalid", &[("reason", json!(reason))]);
        }

        let cidr_cache = data_dir.join("google-cidr-cache.json");
        let google_cidr = GoogleCidrMatcher::new(cidr_cache, None);
        google_cidr.spawn_background_refresh();
        let trusted_proxies = Arc::new(TrustedProxyMatcher::new(&initial_cfg.trusted_proxies)?);
        let ingress = Arc::new(IngressGuard::with_trusted_proxies(
            Arc::clone(&google_cidr),
            Arc::clone(&trusted_proxies),
        ));

        let oauth = Arc::new(OAuthProvider::new(data_dir.join("oauth-store.json")));
        if let Some(warn) = oauth.recovery_warning() {
            logs.error("oauth.store_corrupt_recovered", &[("warning", json!(warn))]);
        }
        let sessions = Arc::new(SessionRegistry::with_history(
            Arc::clone(&history_db),
            &seed.sessions,
            initial_cfg.effective_history_retention_days(),
        ));
        let tool_calls = Arc::new(ToolCallStore::new());
        tool_calls.attach_history_db(
            Arc::clone(&history_db),
            seed.max_tool_call_seq,
            &seed.recent_tool_calls,
        );
        let approvals = ApprovalBroker::new();
        let media_cfg = initial_cfg.resolved_upstream_media();
        let media_store = Arc::new(MediaLinkStore::new(
            media_cfg.resolved_max_image_bytes(),
            media_cfg.resolved_max_total_bytes(),
        ));
        let upstreams = UpstreamManager::new(Arc::clone(&logs));

        let initial_port = initial_cfg.port;
        let initial_panel_port = initial_cfg.panel_port;
        let has_token = !initial_cfg.token.trim().is_empty();
        let cfg_snapshot = initial_cfg.clone();
        let config = Arc::new(RwLock::new(initial_cfg));
        let config_write_lock = Arc::new(tokio::sync::Mutex::new(()));

        let node_hub = NodeHub::new(
            Arc::clone(&config),
            options.config_path.clone(),
            Arc::clone(&config_write_lock),
            Arc::clone(&logs),
        );
        let router = ExecutorRouter::new_with_local_enabled(Arc::clone(&node_hub), !disable_local);

        let ingress_for_tunnel = Arc::clone(&ingress);
        let tunnels = TunnelCoordinator::new(
            Arc::clone(&config),
            options.config_path.clone(),
            log_dir.clone(),
            Arc::clone(&logs),
            Arc::new(move |urls| {
                ingress_for_tunnel.set_dynamic_public_urls(urls);
            }),
        );
        tunnels.set_probe_token(ingress.probe_token().to_string());

        let mcp_port = Arc::new(AtomicU16::new(initial_port));
        let panel_port = Arc::new(AtomicU16::new(initial_panel_port));
        let tenant_manager = TenantManager::load(
            data_dir.clone(),
            Arc::clone(&config),
            Arc::clone(&tunnels),
            Arc::clone(&logs),
            Arc::clone(&google_cidr),
            Arc::clone(&trusted_proxies),
            disable_node_dist,
            Arc::clone(&mcp_port),
            Arc::clone(&panel_port),
        )
        .await?;
        let service_ctrl_slot: Arc<OnceLock<Weak<dyn PanelServiceControl>>> =
            Arc::new(OnceLock::new());
        let http_state = MainHttpState {
            config: Arc::clone(&config),
            config_path: options.config_path.clone(),
            config_write_lock: Arc::clone(&config_write_lock),
            shared_node_dist_dir: data_dir.clone(),
            disable_node_dist,
            log_dir: log_dir.clone(),
            logs: Arc::clone(&logs),
            history_db: Arc::clone(&history_db),
            approvals: Arc::clone(&approvals),
            ingress: Arc::clone(&ingress),
            oauth: Arc::clone(&oauth),
            sessions: Arc::clone(&sessions),
            tool_calls: Arc::clone(&tool_calls),
            media_store: Arc::clone(&media_store),
            upstreams: Arc::clone(&upstreams),
            node_hub: Arc::clone(&node_hub),
            router: Arc::clone(&router),
            tunnels: Arc::clone(&tunnels),
            mcp_port: Arc::clone(&mcp_port),
            panel_port: Arc::clone(&panel_port),
            service_ctrl: Arc::clone(&service_ctrl_slot),
            tenant_slug: None,
            tenants: Some(Arc::clone(&tenant_manager)),
            root_config: None,
            root_tunnels: None,
        };

        let (shutdown_tx, shutdown_rx) = watch::channel::<Option<bool>>(None);
        let controller = Arc::new(ServiceController {
            http_state,
            config_path: options.config_path.clone(),
            log_dir: log_dir.clone(),
            config_write_lock: Arc::clone(&config_write_lock),
            sweep_lock: tokio::sync::Mutex::new(()),
            force_disable_local: disable_local,
            force_disable_node_dist: disable_node_dist,
            running: AtomicBool::new(false),
            mcp_port: Arc::clone(&mcp_port),
            listener_slot: tokio::sync::Mutex::new(None),
            shutdown_tx: Mutex::new(Some(shutdown_tx)),
        });
        let weak_ctrl: Weak<dyn PanelServiceControl> =
            Arc::downgrade(&(Arc::clone(&controller) as Arc<dyn PanelServiceControl>));
        let _ = service_ctrl_slot.set(weak_ctrl);

        let bound_mcp_port = controller
            .bind_and_spawn_mcp_with_listener(prebound_mcp)
            .await?;
        if bound_mcp_port != initial_port {
            config.write().await.port = bound_mcp_port;
        }

        let (discovery_stop_tx, discovery_stop_rx) = watch::channel(false);
        let lan_discovery_active =
            has_token && options.enable_lan_discovery && cfg_snapshot.effective_lan_discovery();
        if lan_discovery_active {
            spawn_lan_discovery_responder(Arc::clone(&mcp_port), discovery_stop_rx);
        }

        let panel = if options.enable_panel {
            let panel_res = start_panel_server_with_listener(
                PanelDeps {
                    panel_port: initial_panel_port,
                    local_panel_token: local_panel_token.clone(),
                    config: Arc::clone(&config),
                    config_path: options.config_path.clone(),
                    config_write_lock: Arc::clone(&config_write_lock),
                    log_dir: log_dir.clone(),
                    logs: Arc::clone(&logs),
                    history_db: Arc::clone(&history_db),
                    approvals: Arc::clone(&approvals),
                    sessions: Arc::clone(&sessions),
                    tool_calls: Arc::clone(&tool_calls),
                    oauth: Arc::clone(&oauth),
                    ingress: Arc::clone(&ingress),
                    upstreams: Arc::clone(&upstreams),
                    media_store: Arc::clone(&media_store),
                    node_hub: Arc::clone(&node_hub),
                    router: Arc::clone(&router),
                    tunnels: Arc::clone(&tunnels),
                    service_ctrl: Arc::clone(&controller) as Arc<dyn PanelServiceControl>,
                    disable_node_dist,
                    tenant_slug: None,
                    tenants: Some(Arc::clone(&tenant_manager)),
                    root_public_base: None,
                },
                prebound_panel,
            )
            .await;
            let mut p_handle = match panel_res {
                Ok(h) => h,
                Err(e) => {
                    let _ = discovery_stop_tx.send(true);
                    let _ = controller.stop_mcp().await;
                    return Err(e);
                }
            };
            let token_path = match write_panel_token_file(&data_dir, &local_panel_token) {
                Ok(p) => p,
                Err(e) => {
                    let _ = discovery_stop_tx.send(true);
                    let _ = controller.stop_mcp().await;
                    p_handle.close().await;
                    return Err(e);
                }
            };
            p_handle.set_token_file(token_path, local_panel_token.clone());
            panel_port.store(p_handle.port, Ordering::Relaxed);
            if options.open_panel {
                logs.info(
                    "panel.web_ui_removed",
                    &[("hint", json!("本地管理接口不提供浏览器网页，请使用 Nexus MCP 桌面客户端"))],
                );
            }
            Some(p_handle)
        } else {
            None
        };

        let up_bg = Arc::clone(&upstreams);
        let sess_bg = Arc::clone(&sessions);
        tokio::spawn(async move {
            if up_bg.refresh_tools(&cfg_snapshot, None).await {
                sess_bg.notify_tools_list_changed();
            }
        });

        // 双层后台生命周期治理循环：启动 20 秒首次巡检 + 每分钟空闲连接回收 + 每 15 分钟全自动归档与历史/磁盘清扫
        let ctrl_sweep = Arc::clone(&controller);
        let sweeper_task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(INITIAL_SWEEP_DELAY_SECS)).await;
            let _ = ctrl_sweep.execute_lifecycle_sweep(None).await;

            let mut ticks: u64 = 0;
            loop {
                tokio::time::sleep(Duration::from_secs(IDLE_TICK_SECS)).await;
                ticks = ticks.wrapping_add(1);
                ctrl_sweep.http_state.sessions.sweep_idle();
                if let Some(ref tenants) = ctrl_sweep.http_state.tenants {
                    tenants.sweep_idle_all().await;
                }
                if ticks.is_multiple_of(LIFECYCLE_PATROL_TICKS) {
                    let _ = ctrl_sweep.execute_lifecycle_sweep(None).await;
                }
            }
        });

        tunnels.auto_start_if_configured(bound_mcp_port).await;

        logs.info(
            "service.ready",
            &[
                ("version", json!(VERSION)),
                ("mcpPort", json!(bound_mcp_port)),
                ("localExecutorDisabled", json!(disable_local)),
                ("nodeDistDisabled", json!(disable_node_dist)),
                (
                    "panel",
                    json!(panel.as_ref().map(|p| p.url.as_str()).unwrap_or("disabled")),
                ),
            ],
        );

        Ok(Self {
            controller,
            panel,
            panel_token: local_panel_token,
            tunnels,
            sessions,
            history_db,
            sweeper_task,
            discovery_stop_tx,
            lan_discovery_active,
            shutdown_rx,
            executor_lease: nexus_executor::ExecutorInstanceLease::acquire(),
        })
    }

    pub fn lan_discovery_enabled(&self) -> bool {
        self.lan_discovery_active
    }

    pub async fn run_lifecycle_sweep_now(&self) -> LifecycleSweepOutcome {
        self.controller.execute_lifecycle_sweep(None).await
    }

    pub fn mcp_port(&self) -> u16 {
        self.controller.mcp_port()
    }

    pub fn panel_port(&self) -> Option<u16> {
        self.panel.as_ref().map(|p| p.port)
    }

    pub fn panel_url(&self) -> Option<&str> {
        self.panel.as_ref().map(|p| p.url.as_str())
    }

    pub fn panel_token(&self) -> &str {
        &self.panel_token
    }

    pub async fn wait_for_shutdown(mut self) {
        let mut rx = self.shutdown_rx.clone();
        let include_tunnel = tokio::select! {
            _ = tokio::signal::ctrl_c() => false,
            _ = async {
                loop {
                    if rx.borrow().is_some() {
                        break;
                    }
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
            } => rx.borrow().unwrap_or(false),
        };
        self.shutdown(include_tunnel).await;
    }

    pub async fn shutdown(&mut self, include_tunnel: bool) {
        let _ = self.discovery_stop_tx.send(true);
        self.sweeper_task.abort();
        if let Some(ref tenants) = self.controller.http_state.tenants {
            tenants.shutdown_all().await;
        }
        self.controller.http_state.node_hub.disconnect_all();
        self.sessions.flush_and_release_active();
        let owned_scopes = {
            let cfg = self.controller.http_state.config.read().await;
            let mut scopes = Vec::with_capacity(cfg.targets.len() + 1);
            scopes.push(cfg.root.clone());
            scopes.extend(cfg.targets.keys().cloned());
            scopes
        };
        self.executor_lease.release_with_scopes(&owned_scopes);

        let tun_fut = self.tunnels.shutdown_fast(include_tunnel);
        let mcp_fut = self.controller.stop_mcp_fast();
        let panel_opt = self.panel.as_mut();
        let panel_fut = async move {
            if let Some(panel) = panel_opt {
                panel.close().await;
            }
        };
        tokio::join!(tun_fut, mcp_fut, panel_fut);
        self.history_db.shutdown_flush(Duration::from_millis(600));
    }
}

impl Drop for HubServer {
    fn drop(&mut self) {
        let _ = self.discovery_stop_tx.send(true);
        self.sweeper_task.abort();
        let drop_scopes = self
            .controller
            .http_state
            .config
            .try_read()
            .map(|cfg| {
                let mut scopes = Vec::with_capacity(cfg.targets.len() + 1);
                scopes.push(cfg.root.clone());
                scopes.extend(cfg.targets.keys().cloned());
                scopes
            })
            .unwrap_or_default();
        self.executor_lease.release_with_scopes(&drop_scopes);
        if let Ok(mut guard) = self.controller.listener_slot.try_lock()
            && let Some(run) = guard.take()
        {
            self.controller.running.store(false, Ordering::Relaxed);
            let _ = run.stop_tx.send(());
            run.join_handle.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::save_config_to_path;

    #[tokio::test]
    async fn lan_discovery_defaults_to_true_and_can_be_disabled_via_config() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "nexus-hub-lan-disc-test-{}-{}",
            std::process::id(),
            nonce
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("config.json");

        let (mcp_listener, free_port, _panel_listener, panel_port) =
            HubServer::bind_test_port_pair(true).await;

        // 1. 缺省配置：lanDiscovery 默认开启（true）
        std::fs::write(
            &cfg_path,
            serde_json::to_string_pretty(&json!({
                "root": dir.to_string_lossy().replace('\\', "/"),
                "port": free_port,
                "panelPort": panel_port,
                "token": "lan-discovery-test-token-123456"
            }))
            .unwrap(),
        )
        .unwrap();
        let default_cfg = load_config_from_path(&cfg_path).unwrap();
        assert_eq!(default_cfg.lan_discovery, None);
        assert!(default_cfg.effective_lan_discovery());

        // 2. 非法类型应拒绝
        std::fs::write(
            &cfg_path,
            serde_json::to_string_pretty(&json!({
                "root": dir.to_string_lossy().replace('\\', "/"),
                "lanDiscovery": "false"
            }))
            .unwrap(),
        )
        .unwrap();
        let bad = load_config_from_path(&cfg_path);
        assert!(bad.is_err());

        // 3. 显式 lanDiscovery: false 保存后可往返加载，且即使 options.enable_lan_discovery=true 也会关闭 UDP 发现
        let mut disabled_cfg = default_cfg;
        disabled_cfg.lan_discovery = Some(false);
        save_config_to_path(&cfg_path, &disabled_cfg).unwrap();
        let reloaded = load_config_from_path(&cfg_path).unwrap();
        assert_eq!(reloaded.lan_discovery, Some(false));
        assert!(!reloaded.effective_lan_discovery());

        let mut hub = HubServer::start_with_listeners(
            HubStartOptions {
                config_path: cfg_path.clone(),
                enable_panel: false,
                open_panel: false,
                enable_lan_discovery: true,
            },
            mcp_listener,
            None,
        )
        .await
        .expect("hub should start with lanDiscovery=false");
        assert!(
            !hub.lan_discovery_enabled(),
            "lanDiscovery=false must disable UDP discovery even when CLI/options allow it"
        );
        hub.shutdown(false).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn mcp_bind_addr_in_use_does_not_fallback_to_loopback() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "nexus-hub-addr-in-use-{}-{}",
            std::process::id(),
            nonce
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("config.json");

        // 占用 0.0.0.0 的随机端口并保持存活，模拟同端口已被另一主控实例占用
        let _occupied = TcpListener::bind("0.0.0.0:0").await.unwrap();
        let occupied_port = _occupied.local_addr().unwrap().port();
        let (_panel_hold, panel_port) = loop {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let p = l.local_addr().unwrap().port();
            if p != occupied_port {
                break (l, p);
            }
        };

        std::fs::write(
            &cfg_path,
            serde_json::to_string_pretty(&json!({
                "root": dir.to_string_lossy().replace('\\', "/"),
                "port": occupied_port,
                "panelPort": panel_port,
                "token": "addr-in-use-regression-token-123456"
            }))
            .unwrap(),
        )
        .unwrap();

        let res = HubServer::start(HubStartOptions {
            config_path: cfg_path,
            enable_panel: false,
            open_panel: false,
            enable_lan_discovery: false,
        })
        .await;

        match res {
            Ok(mut hub) => {
                hub.shutdown(false).await;
                let _ = std::fs::remove_dir_all(&dir);
                panic!(
                    "端口 {occupied_port} 已被 0.0.0.0 占用，带 MCP 令牌的主控不得静默回退到 127.0.0.1 共存"
                );
            }
            Err(err) => {
                assert!(
                    err.contains("绑定失败"),
                    "应返回明确的端口绑定失败错误，实际: {err}"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
