//! `nexus-hub` 纯 Rust 主控核心库：
//! 统一承载 MCP Streamable HTTP / Stdio 协议、OAuth 2.1 + Google CIDR 隐身门禁、
//! 进程内 0ms 本地执行器、反向 WebSocket 多节点调度中心、零落盘 HTTP 流式数据管道、
//! 客户端自托管分发与 UDP 局域网自动发现、内置公网隧道编排与内嵌单文件 WebUI 面板。

pub mod config;
pub mod ingress;
pub mod log_store;
pub mod mcp;
pub mod media;
pub mod node_dist;
pub mod node_hub;
pub mod oauth;
pub mod panel;
pub mod router;
pub mod sessions;
pub mod tool_calls;
pub mod tools;
pub mod tunnels;
pub mod upstreams;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, FromRequestParts, Request, State, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use nexus_executor::wire::{KnockPollRequest, KnockStartRequest, PairRedeemRequest};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::sync::{RwLock, oneshot, watch};
use tokio_util::io::ReaderStream;

use crate::config::{
    AppConfig, VERSION, config_file_path, get_runtime_identity, load_config_from_path,
    resolve_data_dir_from_config, resolve_log_dir,
};
use crate::ingress::{
    GoogleCidrMatcher, IngressGuard, extract_client_ip, handle_icon_request, is_public_request,
};
use crate::log_store::LogStore;
use crate::mcp::{
    McpDispatchDeps, handle_authenticated_mcp, run_stdio_mcp, try_unauthenticated_delete,
};
use crate::media::{MediaLinkStore, MediaRecord, parse_media_token};
use crate::node_dist::{handle_node_dist_request, spawn_lan_discovery_responder};
use crate::node_hub::{NodeHub, wrap_upload_body_with_ack};
use crate::oauth::{OAuthProvider, stealth_404_response};
use crate::panel::{
    BoxFuture, PanelDeps, PanelHandle, PanelServiceControl, collect_config_secrets,
    start_panel_server,
};
use crate::router::ExecutorRouter;
use crate::sessions::SessionRegistry;
use crate::tool_calls::ToolCallStore;
use crate::tunnels::TunnelCoordinator;
use crate::upstreams::UpstreamManager;

const MAX_OAUTH_BODY_BYTES: usize = 64 * 1024;
const MAX_MCP_BODY_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct HubStartOptions {
    pub config_path: PathBuf,
    pub enable_panel: bool,
    pub open_panel: bool,
}

#[derive(Clone)]
struct MainHttpState {
    config: Arc<RwLock<AppConfig>>,
    data_dir: PathBuf,
    logs: Arc<LogStore>,
    ingress: Arc<IngressGuard>,
    oauth: Arc<OAuthProvider>,
    sessions: Arc<SessionRegistry>,
    tool_calls: Arc<ToolCallStore>,
    media_store: Arc<MediaLinkStore>,
    upstreams: Arc<UpstreamManager>,
    node_hub: Arc<NodeHub>,
    router: Arc<ExecutorRouter>,
    tunnels: Arc<TunnelCoordinator>,
    mcp_port: Arc<AtomicU16>,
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

        // 有鉴权 token 时监听 0.0.0.0 以原生支持“本地主控 + 局域网客户端”与容器部署；无 token 调试模式严格锁死 127.0.0.1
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
        format!("http://127.0.0.1:{}/mcp", self.mcp_port())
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

        let secrets = collect_config_secrets(&initial_cfg);
        let logs = Arc::new(LogStore::new(
            initial_cfg.log_level,
            Some(log_dir.clone()),
            secrets,
        ));

        let cidr_cache = data_dir.join("google-cidr-cache.json");
        let google_cidr = GoogleCidrMatcher::new(cidr_cache, None);
        google_cidr.spawn_background_refresh();
        let ingress = Arc::new(IngressGuard::new(google_cidr));

        let oauth = Arc::new(OAuthProvider::new(data_dir.join("oauth-store.json")));
        let sessions = Arc::new(SessionRegistry::new(data_dir.join("sessions-store.json")));
        let tool_calls = Arc::new(ToolCallStore::new());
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

        // 启动局域网 UDP :8789 自动发现应答器（仅在有鉴权 token 时启用）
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
        let sweeper_task = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                sess_sweep.sweep_idle();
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
        // 优先落盘会话并清理本机后台子进程树，避免被外部托盘/安装包超时强制终止时丢失状态或残留孤儿进程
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

fn json_simple(status: StatusCode, val: &Value) -> Response {
    let bytes = serde_json::to_vec(val).unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = Response::new(Body::from(bytes));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn resolve_request_public_base_url(
    headers: &HeaderMap,
    cfg: &AppConfig,
    tun_pub: &str,
    mcp_port: u16,
) -> String {
    if let Some(ref pub_u) = cfg.public_url
        && !pub_u.trim().is_empty()
    {
        return pub_u
            .trim()
            .trim_end_matches("/mcp")
            .trim_end_matches('/')
            .to_string();
    }
    if !tun_pub.trim().is_empty() {
        return tun_pub
            .trim()
            .trim_end_matches("/mcp")
            .trim_end_matches('/')
            .to_string();
    }
    if let Some(ref tu) = cfg.tunnel_url
        && !tu.trim().is_empty()
    {
        return tu
            .trim()
            .trim_end_matches("/mcp")
            .trim_end_matches('/')
            .to_string();
    }
    if let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok())
        && !host.trim().is_empty()
    {
        let proto = headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.split(',').next().unwrap_or("http").trim())
            .filter(|&s| s == "https" || s == "http")
            .unwrap_or("http");
        return format!("{proto}://{}", host.trim());
    }
    format!("http://127.0.0.1:{mcp_port}")
}

async fn handle_main_port_request(
    State(state): State<MainHttpState>,
    ConnectInfo(remote_addr): ConnectInfo<SocketAddr>,
    req: Request,
) -> Response {
    let pathname = req.uri().path().to_string();
    let method = req.method().clone();

    // ========================================================================
    // A. 多节点控制面、零落盘流式数据面与客户端自托管分发（/node/*）
    // ========================================================================
    if method == Method::GET
        && (pathname == "/node/install.ps1" || pathname == "/node/install.sh" || pathname == "/node/bin")
    {
        let query = req.uri().query().map(String::from);
        let headers = req.headers().clone();
        let cfg_snapshot = state.config.read().await.clone();
        let tun_pub = state.tunnels.active_public_url().await;
        let mcp_port = state.mcp_port.load(Ordering::Relaxed);
        let hub_base = resolve_request_public_base_url(&headers, &cfg_snapshot, &tun_pub, mcp_port);
        return handle_node_dist_request(
            &pathname,
            query.as_deref(),
            Some(remote_addr),
            &headers,
            &hub_base,
            &state.data_dir,
            &state.node_hub,
        )
        .await;
    }

    if method == Method::POST
        && let Some(ticket) = pathname.strip_prefix("/node/stream/")
        && !ticket.is_empty()
        && !ticket.contains('/')
    {
        return state.node_hub.handle_stream_upload(ticket, req).await;
    }

    if method == Method::GET
        && let Some(ticket) = pathname.strip_prefix("/node/stream/")
        && !ticket.is_empty()
        && !ticket.contains('/')
    {
        return state
            .node_hub
            .handle_stream_download(ticket, req.headers())
            .await;
    }

    if method == Method::GET && pathname == "/node/ws" {
        let (mut parts, _body) = req.into_parts();
        return match WebSocketUpgrade::from_request_parts(&mut parts, &state).await {
            Ok(ws) => {
                state
                    .node_hub
                    .handle_ws_upgrade(ws, Some(remote_addr), parts.headers)
                    .await
            }
            Err(_) => json_simple(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "需要合法的 WebSocket Upgrade 请求" }),
            ),
        };
    }

    if method == Method::POST && pathname == "/node/pair" {
        let (parts, body) = req.into_parts();
        let Ok(bytes) = to_bytes(body, MAX_OAUTH_BODY_BYTES).await else {
            return json_simple(
                StatusCode::PAYLOAD_TOO_LARGE,
                &json!({ "error": "配对请求体过大" }),
            );
        };
        let Ok(pair_req) = serde_json::from_slice::<PairRedeemRequest>(&bytes) else {
            return json_simple(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "配对请求 JSON 格式无效" }),
            );
        };
        return state
            .node_hub
            .handle_pair_redeem(Some(remote_addr), &parts.headers, pair_req)
            .await;
    }

    if method == Method::POST && pathname == "/node/knock" {
        let (parts, body) = req.into_parts();
        let Ok(bytes) = to_bytes(body, MAX_OAUTH_BODY_BYTES).await else {
            return json_simple(
                StatusCode::PAYLOAD_TOO_LARGE,
                &json!({ "error": "敲门请求体过大" }),
            );
        };
        let Ok(knock_req) = serde_json::from_slice::<KnockStartRequest>(&bytes) else {
            return json_simple(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "敲门请求 JSON 格式无效" }),
            );
        };
        return state
            .node_hub
            .handle_knock_start(Some(remote_addr), &parts.headers, knock_req);
    }

    if method == Method::POST && pathname == "/node/knock/poll" {
        let (parts, body) = req.into_parts();
        let Ok(bytes) = to_bytes(body, MAX_OAUTH_BODY_BYTES).await else {
            return json_simple(
                StatusCode::PAYLOAD_TOO_LARGE,
                &json!({ "error": "轮询请求体过大" }),
            );
        };
        let Ok(poll_req) = serde_json::from_slice::<KnockPollRequest>(&bytes) else {
            return json_simple(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "轮询请求 JSON 格式无效" }),
            );
        };
        return state
            .node_hub
            .handle_knock_poll(Some(remote_addr), &parts.headers, poll_req);
    }

    // ========================================================================
    // B. 阶段 ①：公网隐身门禁（Google CIDR + User-Agent + Probe 穿透）
    // ========================================================================
    let (parts, body) = req.into_parts();
    let headers = parts.headers;
    let query = parts.uri.query().map(String::from);
    let cfg_snapshot = state.config.read().await.clone();

    if let Some(gate_resp) = state.ingress.enforce_ingress_gate(
        Some(remote_addr),
        &headers,
        &pathname,
        cfg_snapshot.ingress_mode,
        &state.logs,
    ) {
        return gate_resp;
    }

    // ========================================================================
    // C. 本机 /health 与连接器品牌图标
    // ========================================================================
    if method == Method::GET && pathname == "/health" {
        let id = get_runtime_identity();
        return json_simple(
            StatusCode::OK,
            &json!({
                "ok": true,
                "version": id.version,
                "buildId": id.build_id,
                "startedAt": id.started_at,
                "pid": id.pid,
                "sessions": state.sessions.active_count(),
                "onlineNodes": 1 + state.node_hub.online_count(),
            }),
        );
    }

    if let Some(icon_resp) = handle_icon_request(&method, &pathname) {
        return icon_resp;
    }

    let tun_pub = state.tunnels.active_public_url().await;
    let mcp_port = state.mcp_port.load(Ordering::Relaxed);
    let public_base_url =
        resolve_request_public_base_url(&headers, &cfg_snapshot, &tun_pub, mcp_port);

    // ========================================================================
    // D. 阶段 ② & ③：OAuth 2.1 动态注册、PKCE 授权与并发宽限期刷新
    // ========================================================================
    if OAuthProvider::is_oauth_path(&pathname) {
        if let Some(lock_resp) = state.ingress.enforce_pairing_lock(
            Some(remote_addr),
            &headers,
            &pathname,
            state.oauth.is_pairing_open(),
            &state.logs,
        ) {
            return lock_resp;
        }
        let Ok(body_bytes) = to_bytes(body, MAX_OAUTH_BODY_BYTES).await else {
            return json_simple(
                StatusCode::PAYLOAD_TOO_LARGE,
                &json!({ "error": "invalid_request", "error_description": "请求体超过上限" }),
            );
        };
        let client_ip = extract_client_ip(Some(remote_addr), &headers)
            .unwrap_or_else(|| "unknown".to_string());
        return state.oauth.handle_request(
            &method,
            &pathname,
            query.as_deref(),
            &headers,
            &body_bytes,
            &client_ip,
            &cfg_snapshot.token,
            &public_base_url,
            &state.logs,
        );
    }

    // ========================================================================
    // E. 阶段 ④：一次性媒体下载链接（/media/:token — 本机与远端零落盘流式代理）
    // ========================================================================
    if let Some(media_tok) = parse_media_token(&pathname) {
        if method != Method::GET {
            return stealth_404_response();
        }
        return serve_ephemeral_media(&state, media_tok).await;
    }

    // ========================================================================
    // F. 阶段 ⑤–⑧：MCP Streamable HTTP 核心端点（/mcp）
    // ========================================================================
    if pathname == "/mcp" {
        let configured_urls = [
            cfg_snapshot.public_url.as_deref(),
            cfg_snapshot.tunnel_url.as_deref(),
            cfg_snapshot.tailscale_url.as_deref(),
        ];
        if let Some(host_err) = state.ingress.enforce_mcp_host_and_origin(
            Some(remote_addr),
            &headers,
            cfg_snapshot.ingress_mode,
            &configured_urls,
            &state.logs,
        ) {
            return host_err;
        }

        let mcp_deps = McpDispatchDeps {
            config: Arc::clone(&state.config),
            sessions: Arc::clone(&state.sessions),
            router: Arc::clone(&state.router),
            upstreams: Arc::clone(&state.upstreams),
            media_store: Arc::clone(&state.media_store),
            tool_calls: Arc::clone(&state.tool_calls),
            logs: Arc::clone(&state.logs),
        };

        if let Some(unauth_del) = try_unauthenticated_delete(&mcp_deps, &method, &headers).await {
            return unauth_del;
        }

        if let Some(auth_err) = state.ingress.enforce_mcp_auth(
            &method,
            Some(remote_addr),
            &headers,
            &cfg_snapshot.token,
            &public_base_url,
            &state.oauth,
            &state.logs,
        ) {
            return auth_err;
        }

        let body_bytes = if method == Method::POST {
            match to_bytes(body, MAX_MCP_BODY_BYTES).await {
                Ok(b) => b,
                Err(_) => {
                    return json_simple(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        &json!({
                            "jsonrpc": "2.0",
                            "error": { "code": -32600, "message": "MCP 请求体超过 4MiB 上限" },
                            "id": Value::Null,
                        }),
                    );
                }
            }
        } else {
            bytes::Bytes::new()
        };

        let active_media_origin = state.tunnels.active_media_url().await;
        return handle_authenticated_mcp(
            &mcp_deps,
            method,
            headers,
            body_bytes,
            public_base_url,
            active_media_origin,
        )
        .await;
    }

    if is_public_request(Some(remote_addr), &headers) {
        stealth_404_response()
    } else {
        json_simple(
            StatusCode::NOT_FOUND,
            &json!({ "error": format!("未找到端点: {pathname}") }),
        )
    }
}

async fn serve_ephemeral_media(state: &MainHttpState, token: &str) -> Response {
    let Some(record) = state.media_store.consume(token) else {
        return stealth_404_response();
    };

    match record {
        MediaRecord::Buffer { data, mime_type } => {
            let len = data.len();
            let mut resp = Response::new(Body::from(data));
            *resp.status_mut() = StatusCode::OK;
            if let Ok(ct) = HeaderValue::from_str(&mime_type) {
                resp.headers_mut().insert(header::CONTENT_TYPE, ct);
            }
            if let Ok(cl) = HeaderValue::from_str(&len.to_string()) {
                resp.headers_mut().insert(header::CONTENT_LENGTH, cl);
            }
            resp.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            resp.headers_mut().insert(
                HeaderName::from_static("x-content-type-options"),
                HeaderValue::from_static("nosniff"),
            );
            resp
        }
        MediaRecord::File {
            node_id,
            root,
            target_path,
            mime_type,
            expected_bytes,
        } => {
            if node_id == "local" {
                const MAX_LOCAL_MEDIA_BYTES: u64 = 40 * 1024 * 1024;
                let verify_res = tokio::task::spawn_blocking(move || {
                    nexus_executor::open_verified_file_for_stream(&root, &target_path, None)
                })
                .await;
                let Ok(Ok(verified)) = verify_res else {
                    return stealth_404_response();
                };
                if verified.sniffed_mime.is_none() || verified.bytes > MAX_LOCAL_MEDIA_BYTES {
                    return stealth_404_response();
                }
                let len = verified.bytes;
                let effective_mime = verified.sniffed_mime.unwrap_or(mime_type.as_str());
                let bounded_file =
                    tokio::fs::File::from_std(verified.file).take(MAX_LOCAL_MEDIA_BYTES);
                let stream = ReaderStream::with_capacity(bounded_file, 64 * 1024);
                let mut resp = Response::new(Body::from_stream(stream));
                *resp.status_mut() = StatusCode::OK;
                if let Ok(ct) = HeaderValue::from_str(effective_mime) {
                    resp.headers_mut().insert(header::CONTENT_TYPE, ct);
                }
                if len > 0
                    && let Ok(cl) = HeaderValue::from_str(&len.to_string())
                {
                    resp.headers_mut().insert(header::CONTENT_LENGTH, cl);
                }
                resp.headers_mut().insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("private, no-store"),
                );
                resp.headers_mut().insert(
                    HeaderName::from_static("x-content-type-options"),
                    HeaderValue::from_static("nosniff"),
                );
                resp
            } else {
                let max_b = expected_bytes
                    .saturating_add(1024 * 1024)
                    .max(64 * 1024 * 1024);
                let Ok((size_bytes, _mime_opt, incoming, _done_rx)) = state
                    .node_hub
                    .request_node_upload_stream(&node_id, root, target_path, Some(max_b))
                    .await
                else {
                    return json_simple(
                        StatusCode::BAD_GATEWAY,
                        &json!({ "error": "远端节点离线或拒绝打开媒体流" }),
                    );
                };
                let content_len = incoming.content_length.or(Some(size_bytes));
                let stream_body = wrap_upload_body_with_ack(incoming);
                let mut resp = Response::new(stream_body);
                *resp.status_mut() = StatusCode::OK;
                if let Ok(ct) = HeaderValue::from_str(&mime_type) {
                    resp.headers_mut().insert(header::CONTENT_TYPE, ct);
                }
                if let Some(cl_num) = content_len
                    && let Ok(cl) = HeaderValue::from_str(&cl_num.to_string())
                {
                    resp.headers_mut().insert(header::CONTENT_LENGTH, cl);
                }
                resp.headers_mut().insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("private, no-store"),
                );
                resp.headers_mut().insert(
                    HeaderName::from_static("x-content-type-options"),
                    HeaderValue::from_static("nosniff"),
                );
                resp
            }
        }
    }
}

/// CLI 启动入口（支持默认全功能模式、`--mode hub` 无头主控模式与 `--stdio` 直连模式）。
pub async fn run_hub_cli(args: &[String]) -> Result<(), String> {
    let mut cfg_path = config_file_path();
    let mut force_stdio = false;
    let mut open_panel = false;
    let mut no_panel = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" if i + 1 < args.len() => {
                cfg_path = PathBuf::from(&args[i + 1]);
                i += 2;
                continue;
            }
            "--mode" if i + 1 < args.len() => {
                let m = args[i + 1].as_str();
                if !m.eq_ignore_ascii_case("hub") && !m.eq_ignore_ascii_case("all") {
                    return Err(format!("未知的 --mode 参数: {m}（支持 hub / node）"));
                }
                i += 2;
                continue;
            }
            "--stdio" => {
                force_stdio = true;
                i += 1;
                continue;
            }
            "--open-panel" => {
                open_panel = true;
                i += 1;
                continue;
            }
            "--no-panel" => {
                no_panel = true;
                i += 1;
                continue;
            }
            other => {
                return Err(format!("未知参数: {other}（使用 --help 查看帮助）"));
            }
        }
    }

    let cfg = load_config_from_path(&cfg_path)?;
    let log_dir = resolve_log_dir(&cfg_path);
    nexus_executor::init_output_dir(Some(log_dir.join("outputs")));

    if force_stdio || cfg.transport == "stdio" {
        let secrets = collect_config_secrets(&cfg);
        let logs = Arc::new(LogStore::new(cfg.log_level, Some(log_dir), secrets));
        let cfg_arc = Arc::new(RwLock::new(cfg.clone()));
        let write_lock = Arc::new(tokio::sync::Mutex::new(()));
        let node_hub = NodeHub::new(cfg_arc, cfg_path, write_lock, Arc::clone(&logs));
        let router = ExecutorRouter::new(node_hub);
        let upstreams = UpstreamManager::new(Arc::clone(&logs));
        logs.info(
            "service.ready",
            &[
                ("transport", json!("stdio")),
                ("version", json!(VERSION)),
                ("root", json!(cfg.root)),
            ],
        );
        return run_stdio_mcp(cfg, router, upstreams, logs).await;
    }

    let server = HubServer::start(HubStartOptions {
        config_path: cfg_path,
        enable_panel: !no_panel,
        open_panel,
    })
    .await?;
    server.wait_for_shutdown().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_node::{NodeAgentOptions, redeem_pair_code, run_node_agent};

    #[tokio::test]
    async fn end_to_end_multi_node_install_dist_pairing_remote_exec_and_stream_transfer() {
        let tmp = std::env::temp_dir().join(format!(
            "nexus-hub-e2e-{}-{}",
            std::process::id(),
            crate::oauth::now_ms()
        ));
        let local_root = tmp.join("local-workspace");
        let remote_root = tmp.join("remote-workspace");
        std::fs::create_dir_all(&local_root).unwrap();
        std::fs::create_dir_all(&remote_root).unwrap();

        let alloc_free_port = || -> u16 {
            std::net::TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port()
        };
        let test_mcp_port = alloc_free_port();
        let test_panel_port = alloc_free_port();

        let cfg_path = tmp.join("config.json");
        let token = "e2e_secret_master_token_1234567890";
        std::fs::write(
            &cfg_path,
            serde_json::to_string_pretty(&json!({
                "root": local_root.to_string_lossy().replace('\\', "/"),
                "port": test_mcp_port,
                "panelPort": test_panel_port,
                "token": token,
                "ingressMode": "google",
            }))
            .unwrap(),
        )
        .unwrap();

        let mut hub = HubServer::start(HubStartOptions {
            config_path: cfg_path.clone(),
            enable_panel: true,
            open_panel: false,
        })
        .await
        .expect("启动纯 Rust HubServer 成功");

        let mcp_port = hub.mcp_port();
        let panel_port = hub.panel_port().expect("面板端口已绑定");
        let client = reqwest::Client::new();

        // 1. 验证面板 /api/status 与托盘状态灯契约
        let st_resp: Value = client
            .get(format!("http://127.0.0.1:{panel_port}/api/status"))
            .header("Host", format!("127.0.0.1:{panel_port}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st_resp["service"]["state"], "running");
        assert_eq!(st_resp["executor"]["state"], "up");

        for spa_path in ["/settings/nodes", "/jobs", "/dashboard", "/sessions/f2ac24fc"] {
            let spa_resp = client
                .get(format!("http://127.0.0.1:{panel_port}{spa_path}"))
                .header("Host", format!("127.0.0.1:{panel_port}"))
                .send()
                .await
                .unwrap();
            assert_eq!(spa_resp.status(), 200, "SPA 路由 {spa_path} 刷新应返回 200 HTML");
        }

        // 2. 面板签发一次性配对码 nxp1_...，验证公网无码访问 /node/install.ps1 回隐身 404，携有效码返回完整脚本与 SHA-256 二进制头
        let pair_resp: Value = client
            .post(format!("http://127.0.0.1:{panel_port}/api/nodes/pair-code"))
            .header("Host", format!("127.0.0.1:{panel_port}"))
            .header("Origin", format!("http://127.0.0.1:{panel_port}"))
            .json(&json!({
                "label": "Office-Workstation",
                "hubUrl": format!("http://127.0.0.1:{mcp_port}"),
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let pair_code = pair_resp["code"].as_str().unwrap();
        assert!(pair_code.starts_with("nxp1_"));
        assert!(pair_resp["installWin"].as_str().unwrap().contains("/node/install.ps1?code="));

        // 模拟经公网反代（携带 CF-Connecting-IP）无配对码访问 /node/install.ps1 -> 必须隐身 404
        let unauth_pub = client
            .get(format!("http://127.0.0.1:{mcp_port}/node/install.ps1"))
            .header("CF-Connecting-IP", "8.8.8.8")
            .send()
            .await
            .unwrap();
        assert_eq!(unauth_pub.status(), 404);

        // 模拟经公网反代携带有效配对码访问 /node/install.ps1 -> 200 OK 且不提前消耗配对码
        let auth_ps1 = client
            .get(format!(
                "http://127.0.0.1:{mcp_port}/node/install.ps1?code={pair_code}"
            ))
            .header("CF-Connecting-IP", "8.8.8.8")
            .send()
            .await
            .unwrap();
        assert_eq!(auth_ps1.status(), 200);
        let ps1_text = auth_ps1.text().await.unwrap();
        assert!(ps1_text.contains("--install"));

        // 3. 兑换配对码并启动真实客户端节点反向连入 WebSocket
        let creds = redeem_pair_code(pair_code, None)
            .await
            .expect("客户端成功兑换配对码");
        let remote_node_id = creds.node_id.clone();

        let (node_stop_tx, node_stop_rx) = watch::channel(false);
        let node_out_dir = tmp.join("node-out");
        let node_handle = tokio::spawn(async move {
            let _ = run_node_agent(
                NodeAgentOptions {
                    credentials: creds,
                    output_dir: Some(node_out_dir),
                },
                node_stop_rx,
            )
            .await;
        });

        let mut online = false;
        for _ in 0..40 {
            let nodes_snap: Value = client
                .get(format!("http://127.0.0.1:{panel_port}/api/nodes"))
                .header("Host", format!("127.0.0.1:{panel_port}"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if nodes_snap["nodes"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|n| n["id"] == remote_node_id && n["online"] == true))
            {
                online = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(online, "远端客户端节点应在 2 秒内上线");

        // 4. 验证远程目录树浏览 /api/nodes/:id/browse
        let remote_root_norm = remote_root.to_string_lossy().replace('\\', "/");
        let browse_res: Value = client
            .post(format!(
                "http://127.0.0.1:{panel_port}/api/nodes/{remote_node_id}/browse"
            ))
            .header("Host", format!("127.0.0.1:{panel_port}"))
            .header("Origin", format!("http://127.0.0.1:{panel_port}"))
            .json(&json!({ "path": remote_root_norm }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(browse_res["ok"], true);

        // 5. 在面板登记本机项目与远端节点项目
        for (tid, nid, p) in [
            (
                "local-box",
                "local",
                local_root.to_string_lossy().replace('\\', "/"),
            ),
            ("remote-box", remote_node_id.as_str(), remote_root_norm.clone()),
        ] {
            let r = client
                .post(format!("http://127.0.0.1:{panel_port}/api/targets"))
                .header("Host", format!("127.0.0.1:{panel_port}"))
                .header("Origin", format!("http://127.0.0.1:{panel_port}"))
                .json(&json!({ "id": tid, "nodeId": nid, "path": p }))
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
        }

        // 6. MCP Streamable HTTP 会话初始化、远端节点写入与跨节点零落盘流式对拷 (file_transfer)
        let init_http = client
            .post(format!("http://127.0.0.1:{mcp_port}/mcp"))
            .header("Host", format!("127.0.0.1:{mcp_port}"))
            .header("Authorization", format!("Bearer {token}"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": { "name": "e2e-rust-client", "version": "1.0" }
                }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(init_http.status(), 200);
        let sid = init_http
            .headers()
            .get("mcp-session-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();

        let payload_text = "Pure-Rust-Multi-Node-Stream-Pipe-OK!\n".repeat(7000);
        let write_rpc: Value = client
            .post(format!("http://127.0.0.1:{mcp_port}/mcp"))
            .header("Host", format!("127.0.0.1:{mcp_port}"))
            .header("Authorization", format!("Bearer {token}"))
            .header("mcp-session-id", &sid)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "write",
                    "arguments": {
                        "target_id": "remote-box",
                        "path": "artifact.txt",
                        "content": payload_text,
                    }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_ne!(write_rpc["result"]["isError"], json!(true));

        let transfer_rpc: Value = client
            .post(format!("http://127.0.0.1:{mcp_port}/mcp"))
            .header("Host", format!("127.0.0.1:{mcp_port}"))
            .header("Authorization", format!("Bearer {token}"))
            .header("mcp-session-id", &sid)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "file_transfer",
                    "arguments": {
                        "src_target_id": "remote-box",
                        "src_path": "artifact.txt",
                        "dst_target_id": "local-box",
                        "dst_path": "copied/artifact.txt"
                    }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_ne!(
            transfer_rpc["result"]["isError"],
            json!(true),
            "file_transfer (remote -> local) 失败: {transfer_rpc}"
        );

        let landed = std::fs::read_to_string(local_root.join("copied").join("artifact.txt"))
            .expect("本机应收到完整流式传输文件");
        assert_eq!(landed.len(), payload_text.len());
        assert_eq!(landed, payload_text);

        // 反向验证 local-box -> remote-box 零落盘下行流式写入与 SHA-256 校验
        let reverse_rpc: Value = client
            .post(format!("http://127.0.0.1:{mcp_port}/mcp"))
            .header("Host", format!("127.0.0.1:{mcp_port}"))
            .header("Authorization", format!("Bearer {token}"))
            .header("mcp-session-id", &sid)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "file_transfer",
                    "arguments": {
                        "src_target_id": "local-box",
                        "src_path": "copied/artifact.txt",
                        "dst_target_id": "remote-box",
                        "dst_path": "roundtrip/back.txt"
                    }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_ne!(
            reverse_rpc["result"]["isError"],
            json!(true),
            "file_transfer (local -> remote) 失败: {reverse_rpc}"
        );
        let back_landed = std::fs::read_to_string(remote_root.join("roundtrip").join("back.txt"))
            .expect("远端节点应收到完整流式回传文件");
        assert_eq!(back_landed, payload_text);

        // 7. 验证子代理并发会话 target_bind 元数据与跨节点后台进程面板接口 (/api/jobs, /output, /kill)
        let sub_init = client
            .post(format!("http://127.0.0.1:{mcp_port}/mcp"))
            .header("Host", format!("127.0.0.1:{mcp_port}"))
            .header("Authorization", format!("Bearer {token}"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": { "name": "e2e-subagent-worker", "version": "1.0" }
                }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(sub_init.status(), 200);
        let sub_sid = sub_init
            .headers()
            .get("mcp-session-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();

        let bind_rpc: Value = client
            .post(format!("http://127.0.0.1:{mcp_port}/mcp"))
            .header("Host", format!("127.0.0.1:{mcp_port}"))
            .header("Authorization", format!("Bearer {token}"))
            .header("mcp-session-id", &sub_sid)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": {
                    "name": "target_bind",
                    "arguments": {
                        "target_id": "remote-box",
                        "is_subagent": true,
                        "agent_role": "Remote Build Subagent",
                        "parent_session_id": sid,
                    }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_ne!(bind_rpc["result"]["isError"], json!(true));

        let sess_list: Value = client
            .get(format!("http://127.0.0.1:{panel_port}/api/sessions"))
            .header("Host", format!("127.0.0.1:{panel_port}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let sub_sess = sess_list["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["sessionId"].as_str() == Some(sub_sid.as_str()))
            .expect("面板 /api/sessions 应包含并发子代理会话");
        assert_eq!(sub_sess["isSubagent"], json!(true));
        assert_eq!(sub_sess["agentRole"], json!("Remote Build Subagent"));
        assert_eq!(sub_sess["parentSessionId"], json!(sid));
        assert!(sub_sess["createdAt"].as_u64().unwrap_or(0) > 1_700_000_000_000);

        let job_rpc: Value = client
            .post(format!("http://127.0.0.1:{mcp_port}/mcp"))
            .header("Host", format!("127.0.0.1:{mcp_port}"))
            .header("Authorization", format!("Bearer {token}"))
            .header("mcp-session-id", &sub_sid)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": {
                    "name": "job_start",
                    "arguments": {
                        "command": "echo remote-bg-live-stream && sleep 15"
                    }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_ne!(
            job_rpc["result"]["isError"],
            json!(true),
            "远端节点 job_start 失败: {job_rpc}"
        );

        let expected_job_prefix = format!("{remote_node_id}:job-");
        let mut found_job_id = String::new();
        let mut streamed_out = String::new();
        for _ in 0..40 {
            let jobs_snap: Value = client
                .get(format!("http://127.0.0.1:{panel_port}/api/jobs"))
                .header("Host", format!("127.0.0.1:{panel_port}"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if let Some(j) = jobs_snap["jobs"].as_array().and_then(|arr| {
                arr.iter().find(|item| {
                    item["jobId"]
                        .as_str()
                        .is_some_and(|id| id.starts_with(&expected_job_prefix))
                })
            }) {
                let jid = j["jobId"].as_str().unwrap().to_string();
                assert_eq!(j["nodeId"], json!(remote_node_id));
                assert_eq!(j["targetId"], json!("remote-box"));
                assert_eq!(j["sessionId"], json!(sub_sid));
                assert_eq!(j["origin"], json!("job_start"));
                assert!(j["pid"].as_u64().unwrap_or(0) > 0);
                assert!(j["startedAtMs"].as_u64().unwrap_or(0) > 1_700_000_000_000);

                let encoded_jid = jid.replace(':', "%3A");
                let out_snap: Value = client
                    .get(format!(
                        "http://127.0.0.1:{panel_port}/api/jobs/{encoded_jid}/output?offset=0"
                    ))
                    .header("Host", format!("127.0.0.1:{panel_port}"))
                    .send()
                    .await
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                let text = out_snap["output"].as_str().unwrap_or("");
                if text.contains("remote-bg-live-stream") {
                    found_job_id = jid;
                    streamed_out = text.to_string();
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        assert!(
            !found_job_id.is_empty() && streamed_out.contains("remote-bg-live-stream"),
            "面板 /api/jobs 与 /output 应实时汇总远端节点后台进程输出"
        );

        let encoded_jid = found_job_id.replace(':', "%3A");
        let kill_snap: Value = client
            .post(format!(
                "http://127.0.0.1:{panel_port}/api/jobs/{encoded_jid}/kill"
            ))
            .header("Host", format!("127.0.0.1:{panel_port}"))
            .header("Origin", format!("http://127.0.0.1:{panel_port}"))
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(kill_snap["ok"], json!(true));
        assert_eq!(kill_snap["killed"], json!(true));
        assert_eq!(kill_snap["terminatedReason"], json!("killed"));

        let _ = node_stop_tx.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(2), node_handle).await;
        hub.shutdown(true).await;
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
