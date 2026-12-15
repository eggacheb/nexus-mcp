use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::{RwLock, oneshot, watch};

use crate::approvals::ApprovalBroker;
use crate::config::{
    VERSION, load_config_from_path, resolve_data_dir_from_config, resolve_log_dir,
};
use crate::history_db::HistoryDb;
use crate::http_dispatch::{MainHttpState, handle_main_port_request};
use crate::ingress::{GoogleCidrMatcher, IngressGuard};
use crate::log_store::LogStore;
use crate::media::MediaLinkStore;
use crate::node_dist::spawn_lan_discovery_responder;
use crate::node_hub::NodeHub;
use crate::oauth::OAuthProvider;
use crate::panel::{
    BoxFuture, PanelDeps, PanelHandle, PanelServiceControl, collect_config_secrets,
    start_panel_server,
};
use crate::router::ExecutorRouter;
use crate::sessions::SessionRegistry;
use crate::tool_calls::ToolCallStore;
use crate::tunnels::TunnelCoordinator;
use crate::upstreams::UpstreamManager;

const HTTP_LOCAL_PREFIX: &str = concat!("http:", "//127.0.0.1:");

#[derive(Debug, Clone)]
pub struct HubStartOptions {
    pub config_path: PathBuf,
    pub enable_panel: bool,
    pub open_panel: bool,
}

struct RunningListener {
    stop_tx: oneshot::Sender<()>,
    join_handle: tokio::task::JoinHandle<()>,
}

struct ServiceController {
    http_state: MainHttpState,
    config_path: PathBuf,
    config_write_lock: Arc<tokio::sync::Mutex<()>>,
    running: AtomicBool,
    mcp_port: Arc<AtomicU16>,
    listener_slot: tokio::sync::Mutex<Option<RunningListener>>,
    shutdown_tx: Mutex<Option<watch::Sender<Option<bool>>>>,
}

impl ServiceController {
    async fn bind_and_spawn_mcp(&self) -> Result<u16, String> {
        let mut guard = self.listener_slot.lock().await;
        if guard.is_some() {
            return Ok(self.mcp_port.load(Ordering::Relaxed));
        }

        let (desired_port, has_token) = {
            let cfg = self.http_state.config.read().await;
            (cfg.port, !cfg.token.trim().is_empty())
        };

        let listener = if has_token {
            match TcpListener::bind(format!("0.0.0.0:{desired_port}")).await {
                Ok(l) => l,
                Err(_) => TcpListener::bind(format!("127.0.0.1:{desired_port}"))
                    .await
                    .map_err(|e| format!("MCP 端口 {desired_port} 绑定失败: {e}"))?,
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
            let loaded = load_config_from_path(&self.config_path)?;
            let loaded_panel_port = loaded.panel_port;
            let old_port = self.mcp_port();
            let new_port = loaded.port;
            let secrets = collect_config_secrets(&loaded);
            self.http_state
                .logs
                .update_config(loaded.log_level, secrets);
            self.http_state
                .sessions
                .set_retention_days(loaded.history_retention_days);
            let media_cfg = loaded.resolved_upstream_media();
            self.http_state.media_store.update_limits(
                media_cfg.resolved_max_image_bytes(),
                media_cfg.resolved_max_total_bytes(),
            );
            {
                let mut cfg = self.http_state.config.write().await;
                *cfg = loaded.clone();
            }
            if new_port != 0 && new_port != old_port && self.is_mcp_running() {
                self.stop_mcp_inner().await?;
                self.mcp_port.store(new_port, Ordering::Relaxed);
                self.bind_and_spawn_mcp().await?;
            }
            if self.http_state.upstreams.refresh_tools(&loaded, None).await {
                self.http_state.sessions.notify_tools_list_changed();
            }
            Ok(loaded_panel_port)
        })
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
    tunnels: Arc<TunnelCoordinator>,
    sessions: Arc<SessionRegistry>,
    history_db: Arc<HistoryDb>,
    sweeper_task: tokio::task::JoinHandle<()>,
    discovery_stop_tx: watch::Sender<bool>,
    shutdown_rx: watch::Receiver<Option<bool>>,
}

impl HubServer {
    pub async fn start(options: HubStartOptions) -> Result<Self, String> {
        let initial_cfg = load_config_from_path(&options.config_path)?;
        let data_dir = resolve_data_dir_from_config(&options.config_path);
        let log_dir = resolve_log_dir(&options.config_path);
        nexus_executor::init_output_dir(Some(log_dir.join("outputs")));

        let (history_db, seed) = HistoryDb::open(&data_dir, initial_cfg.history_retention_days)?;
        nexus_executor::seed_job_sequence(seed.max_local_job_seq);

        let secrets = collect_config_secrets(&initial_cfg);
        let logs = Arc::new(LogStore::new(
            initial_cfg.log_level,
            Some(log_dir.clone()),
            secrets,
        ));
        logs.attach_history_db(Arc::clone(&history_db), &seed.recent_logs);

        let cidr_cache = data_dir.join("google-cidr-cache.json");
        let google_cidr = GoogleCidrMatcher::new(cidr_cache, None);
        google_cidr.spawn_background_refresh();
        let ingress = Arc::new(IngressGuard::new(google_cidr));

        let oauth = Arc::new(OAuthProvider::new(data_dir.join("oauth-store.json")));
        let sessions = Arc::new(SessionRegistry::with_history(
            Arc::clone(&history_db),
            &seed.sessions,
            initial_cfg.history_retention_days,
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
        let router = ExecutorRouter::new(Arc::clone(&node_hub));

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

        let mcp_port = Arc::new(AtomicU16::new(initial_port));
        let http_state = MainHttpState {
            config: Arc::clone(&config),
            data_dir: data_dir.clone(),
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
        };

        let (shutdown_tx, shutdown_rx) = watch::channel::<Option<bool>>(None);
        let controller = Arc::new(ServiceController {
            http_state,
            config_path: options.config_path.clone(),
            config_write_lock: Arc::clone(&config_write_lock),
            running: AtomicBool::new(false),
            mcp_port: Arc::clone(&mcp_port),
            listener_slot: tokio::sync::Mutex::new(None),
            shutdown_tx: Mutex::new(Some(shutdown_tx)),
        });

        let bound_mcp_port = controller.bind_and_spawn_mcp().await?;
        if bound_mcp_port != initial_port {
            config.write().await.port = bound_mcp_port;
        }

        let (discovery_stop_tx, discovery_stop_rx) = watch::channel(false);
        if has_token {
            spawn_lan_discovery_responder(Arc::clone(&mcp_port), discovery_stop_rx);
        }

        let panel = if options.enable_panel {
            let p_handle = start_panel_server(PanelDeps {
                panel_port: initial_panel_port,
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
            })
            .await?;
            if options.open_panel {
                open_panel_in_browser(&p_handle.url, &logs);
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

        let sess_sweep = Arc::clone(&sessions);
        let db_sweep = Arc::clone(&history_db);
        let cfg_sweep = Arc::clone(&config);
        let sweeper_task = tokio::spawn(async move {
            let mut ticks: u64 = 0;
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                ticks = ticks.wrapping_add(1);
                sess_sweep.sweep_idle();
                if ticks.is_multiple_of(60) {
                    let days = cfg_sweep.read().await.history_retention_days;
                    if days > 0 {
                        db_sweep.enqueue_retention_sweep(days);
                    }
                }
            }
        });

        tunnels.auto_start_if_configured().await;

        logs.info(
            "service.ready",
            &[
                ("version", json!(VERSION)),
                ("mcpPort", json!(bound_mcp_port)),
                (
                    "panel",
                    json!(panel.as_ref().map(|p| p.url.as_str()).unwrap_or("disabled")),
                ),
            ],
        );

        Ok(Self {
            controller,
            panel,
            tunnels,
            sessions,
            history_db,
            sweeper_task,
            discovery_stop_tx,
            shutdown_rx,
        })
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
        self.sessions.flush_and_release_active();
        nexus_executor::kill_all_running_jobs();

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

fn open_panel_in_browser(url: &str, logs: &LogStore) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        if let Err(e) = std::process::Command::new("cmd")
            .args(["/c", "start", "", url])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW)
            .spawn()
        {
            logs.warn("panel.open_browser_failed", &[("err", json!(e.to_string()))]);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Err(e) = std::process::Command::new("/usr/bin/open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            logs.warn("panel.open_browser_failed", &[("err", json!(e.to_string()))]);
        }
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = (url, logs);
    }
}
