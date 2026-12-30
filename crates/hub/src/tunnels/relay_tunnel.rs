//! 桌面端本地引擎出站反向 WSS 纯中继隧道管理器（`RelayTunnelManager`）。
//!
//! - 向云端纯中继 `GET /relay/ws` 建立带 Bearer 鉴权的出站反向 WebSocket 长连接；
//! - 收到云端 `ReqHead` / `CHUNK_REQ` / `ReqEnd` 后，通过无代理本地环回 `http://127.0.0.1:{mcp_port}` 转发给本地 `HubServer`，
//!   并把 `ResHead` / `CHUNK_RES` / `ResEnd` 实时流式回传（支持 MCP Streamable HTTP / SSE / OAuth 2.1 / 媒体文件流）；
//! - 断线指数退避自动重连（`1s -> 2s -> 5s -> 10s`），遇到 `401/403` 鉴权失效立即停重试并提示重新登录。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::{HeaderMap, HeaderName, HeaderValue};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::json;
use tokio::sync::{RwLock, mpsc, watch};
use tokio::task::{AbortHandle, JoinHandle};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::config::{AppConfig, IngressMode, RelayConfig, VERSION};
use crate::ingress::{is_loopback_ip, normalize_ip_addr};
use crate::log_store::LogStore;
use crate::relay::wire::{
    MAX_BINARY_FRAME_BYTES, MAX_CONCURRENT_STREAMS_PER_TUNNEL, RELAY_STREAM_CHANNEL_CAP,
    collect_connection_hop_headers, should_strip_forwarded_req_header,
};
use crate::relay::{
    CHUNK_REQ, CHUNK_RES, MAX_CHUNK_BYTES, RelayControlFrame, decode_chunk_frame,
    encode_chunk_frame, is_relay_forwardable_path, sanitize_forwarded_res_headers,
};
use crate::updater::{
    CLIENT_VERSION_HEADER, MIN_CLIENT_VERSION_HEADER, SERVER_VERSION_HEADER, is_version_below,
    normalize_semver,
};

const RELAY_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const RELAY_WS_READ_TIMEOUT: Duration = Duration::from_secs(75);
const RELAY_BACKOFF_SECS: &[u64] = &[1, 2, 5, 10];
const RELAY_WS_OUT_CAP: usize = 256;
const RELAY_FALLBACK_PUBLIC_IP: &str = "192.0.2.1";

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RelayTunnelInfo {
    pub configured: bool,
    pub connected: bool,
    pub connecting: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub auth_failed: bool,
    pub update_required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_client_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
}

enum RelayOutboundCmd {
    SyncIngress(IngressMode),
}

#[derive(Default)]
struct RelayRuntime {
    connected: bool,
    connecting: bool,
    space_url: Option<String>,
    error: Option<String>,
    auth_failed: bool,
    update_required: bool,
    min_client_version: Option<String>,
    server_version: Option<String>,
    probe_token: Option<String>,
    cmd_tx: Option<mpsc::Sender<RelayOutboundCmd>>,
    stop_tx: Option<watch::Sender<bool>>,
    task: Option<JoinHandle<()>>,
}

pub struct RelayTunnelManager {
    config: Arc<RwLock<AppConfig>>,
    logs: Arc<LogStore>,
    runtime: Arc<Mutex<RelayRuntime>>,
}

impl RelayTunnelManager {
    pub fn new(config: Arc<RwLock<AppConfig>>, logs: Arc<LogStore>) -> Self {
        Self {
            config,
            logs,
            runtime: Arc::new(Mutex::new(RelayRuntime::default())),
        }
    }

    pub fn set_probe_token(&self, token: String) {
        if let Ok(mut rt) = self.runtime.lock() {
            rt.probe_token = Some(token);
        }
    }

    pub fn cached_url(&self) -> Option<String> {
        self.runtime
            .lock()
            .ok()
            .and_then(|rt| rt.space_url.clone())
            .filter(|s| !s.trim().is_empty())
    }

    pub fn current_url(&self, cfg: &AppConfig) -> Option<String> {
        let rt_url = self
            .runtime
            .lock()
            .ok()
            .and_then(|rt| rt.space_url.clone())
            .filter(|s| !s.trim().is_empty());
        rt_url.or_else(|| {
            cfg.relay
                .as_ref()
                .and_then(|r| {
                    r.space_url
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| Some(default_space_url_for_relay(r)))
                })
        })
    }

    pub fn info(&self, cfg: &AppConfig) -> RelayTunnelInfo {
        let Some(ref relay) = cfg.relay else {
            return RelayTunnelInfo::default();
        };
        let rt = self.runtime.lock().ok();
        let (
            connected,
            connecting,
            rt_space,
            error,
            auth_failed,
            update_required,
            min_client_version,
            server_version,
        ) = match rt {
            Some(g) => (
                g.connected,
                g.connecting,
                g.space_url.clone(),
                g.error.clone(),
                g.auth_failed,
                g.update_required,
                g.min_client_version.clone(),
                g.server_version.clone(),
            ),
            None => (false, false, None, None, false, false, None, None),
        };
        let space_url = rt_space
            .filter(|s| !s.trim().is_empty())
            .or_else(|| relay.space_url.clone().filter(|s| !s.trim().is_empty()))
            .or_else(|| Some(default_space_url_for_relay(relay)));

        RelayTunnelInfo {
            configured: true,
            connected,
            connecting,
            server_url: Some(relay.server_url.clone()),
            username: Some(relay.username.clone()),
            role: Some(relay.role.clone()),
            slug: relay.slug.clone(),
            space_url,
            error,
            auth_failed,
            update_required,
            min_client_version,
            server_version,
        }
    }

    pub fn mark_connecting(&self, active: bool) {
        if let Ok(mut rt) = self.runtime.lock() {
            rt.connecting = active;
            if active {
                rt.auth_failed = false;
                rt.update_required = false;
                rt.min_client_version = None;
                rt.server_version = None;
                rt.error = None;
            }
        }
    }

    pub fn sync_ingress_mode(&self, mode: IngressMode) {
        let tx = self.runtime.lock().ok().and_then(|rt| rt.cmd_tx.clone());
        if let Some(tx) = tx {
            let _ = tx.try_send(RelayOutboundCmd::SyncIngress(mode));
        }
    }

    pub async fn start(
        &self,
        local_port: u16,
        on_url_change: Arc<dyn Fn() + Send + Sync>,
    ) {
        self.stop().await;

        let relay_cfg = {
            let cfg = self.config.read().await;
            cfg.relay.clone()
        };
        let Some(relay_cfg) = relay_cfg else {
            if let Ok(mut rt) = self.runtime.lock() {
                rt.connected = false;
                rt.connecting = false;
                rt.space_url = None;
                rt.error = None;
                rt.auth_failed = false;
                rt.update_required = false;
                rt.min_client_version = None;
                rt.server_version = None;
            }
            return;
        };

        let (stop_tx, stop_rx) = watch::channel(false);
        let (cmd_tx, cmd_rx) = mpsc::channel::<RelayOutboundCmd>(16);
        let probe_token = self
            .runtime
            .lock()
            .ok()
            .and_then(|rt| rt.probe_token.clone());

        if let Ok(mut rt) = self.runtime.lock() {
            rt.connected = false;
            rt.connecting = true;
            rt.auth_failed = false;
            rt.update_required = false;
            rt.min_client_version = None;
            rt.server_version = None;
            rt.error = None;
            rt.space_url = relay_cfg
                .space_url
                .clone()
                .or_else(|| Some(default_space_url_for_relay(&relay_cfg)));
            rt.cmd_tx = Some(cmd_tx);
            rt.stop_tx = Some(stop_tx);
        }

        let runtime = Arc::clone(&self.runtime);
        let config = Arc::clone(&self.config);
        let logs = Arc::clone(&self.logs);
        let jh = tokio::spawn(async move {
            run_relay_reconnect_loop(
                relay_cfg,
                local_port,
                probe_token,
                config,
                logs,
                runtime,
                on_url_change,
                cmd_rx,
                stop_rx,
            )
            .await;
        });

        if let Ok(mut rt) = self.runtime.lock() {
            rt.task = Some(jh);
        }
    }

    pub async fn stop(&self) {
        let (stop_tx, task) = {
            let Ok(mut rt) = self.runtime.lock() else {
                return;
            };
            rt.connected = false;
            rt.connecting = false;
            rt.auth_failed = false;
            rt.update_required = false;
            rt.min_client_version = None;
            rt.server_version = None;
            rt.error = None;
            rt.cmd_tx = None;
            (rt.stop_tx.take(), rt.task.take())
        };
        if let Some(tx) = stop_tx {
            let _ = tx.send(true);
        }
        if let Some(jh) = task {
            let abort = jh.abort_handle();
            if tokio::time::timeout(Duration::from_millis(500), jh)
                .await
                .is_err()
            {
                abort.abort();
            }
        }
    }

    pub async fn stop_fast(&self) {
        let (stop_tx, task) = {
            let Ok(mut rt) = self.runtime.lock() else {
                return;
            };
            rt.connected = false;
            rt.connecting = false;
            rt.auth_failed = false;
            rt.update_required = false;
            rt.min_client_version = None;
            rt.server_version = None;
            rt.error = None;
            rt.cmd_tx = None;
            (rt.stop_tx.take(), rt.task.take())
        };
        if let Some(tx) = stop_tx {
            let _ = tx.send(true);
        }
        if let Some(jh) = task {
            let abort = jh.abort_handle();
            if tokio::time::timeout(Duration::from_millis(120), jh)
                .await
                .is_err()
            {
                abort.abort();
            }
        }
    }
}

fn default_space_url_for_relay(relay: &RelayConfig) -> String {
    let base = relay.server_url.trim_end_matches('/');
    match relay.slug.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(slug) => format!("{base}/t/{slug}"),
        None => base.to_string(),
    }
}

fn build_relay_ws_url(server_url: &str) -> Result<String, String> {
    let mut parsed =
        url::Url::parse(server_url.trim()).map_err(|_| "云端服务地址格式非法".to_string())?;
    let ws_scheme = match parsed.scheme() {
        "https" => "wss",
        "http" => "ws",
        other => return Err(format!("不支持的协议: {other}")),
    };
    parsed
        .set_scheme(ws_scheme)
        .map_err(|_| "构建 WebSocket 地址失败".to_string())?;
    parsed.set_path("/relay/ws");
    parsed.set_query(None);
    parsed.set_fragment(None);
    Ok(parsed.to_string())
}

#[allow(clippy::too_many_arguments)]
async fn run_relay_reconnect_loop(
    relay_cfg: RelayConfig,
    local_port: u16,
    probe_token: Option<String>,
    config: Arc<RwLock<AppConfig>>,
    logs: Arc<LogStore>,
    runtime: Arc<Mutex<RelayRuntime>>,
    on_url_change: Arc<dyn Fn() + Send + Sync>,
    mut cmd_rx: mpsc::Receiver<RelayOutboundCmd>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let ws_url = match build_relay_ws_url(&relay_cfg.server_url) {
        Ok(u) => u,
        Err(e) => {
            if let Ok(mut rt) = runtime.lock() {
                rt.connected = false;
                rt.connecting = false;
                rt.error = Some(e);
            }
            return;
        }
    };

    let Ok(local_http) = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .build()
    else {
        if let Ok(mut rt) = runtime.lock() {
            rt.connected = false;
            rt.connecting = false;
            rt.error = Some("初始化本地转发 HTTP 客户端失败".to_string());
        }
        return;
    };

    let forwarded_proto = if relay_cfg
        .server_url
        .trim()
        .to_ascii_lowercase()
        .starts_with("http://")
    {
        "http"
    } else {
        "https"
    };
    let forwarded_host = url::Url::parse(&relay_cfg.server_url)
        .ok()
        .and_then(|u| {
            let h = u.host_str()?.to_string();
            Some(match u.port() {
                Some(p) => format!("{h}:{p}"),
                None => h,
            })
        })
        .unwrap_or_default();

    let mut attempt: usize = 0;

    loop {
        if *stop_rx.borrow() {
            break;
        }

        if let Ok(mut rt) = runtime.lock() {
            rt.connecting = true;
        }

        let mut req = match ws_url.as_str().into_client_request() {
            Ok(r) => r,
            Err(e) => {
                if let Ok(mut rt) = runtime.lock() {
                    rt.connected = false;
                    rt.connecting = false;
                    rt.error = Some(format!("构造云端连接握手失败: {e}"));
                }
                return;
            }
        };
        if let Ok(auth_val) = HeaderValue::from_str(&format!("Bearer {}", relay_cfg.session_token)) {
            req.headers_mut()
                .insert(axum::http::header::AUTHORIZATION, auth_val);
        }
        if let Ok(ver_val) = HeaderValue::from_str(VERSION) {
            req.headers_mut()
                .insert(HeaderName::from_static(CLIENT_VERSION_HEADER), ver_val);
        }

        #[allow(deprecated)]
        let ws_cfg = WebSocketConfig {
            max_frame_size: Some(MAX_BINARY_FRAME_BYTES),
            max_message_size: Some(MAX_BINARY_FRAME_BYTES),
            ..WebSocketConfig::default()
        };
        let connect_fut =
            tokio_tungstenite::connect_async_with_config(req, Some(ws_cfg), false);
        let connect_res = tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    break;
                }
                continue;
            }
            res = tokio::time::timeout(RELAY_CONNECT_TIMEOUT, connect_fut) => res,
        };

        match connect_res {
            Ok(Ok((ws_stream, _resp))) => {
                attempt = 0;
                logs.info(
                    "relay.connected",
                    &[
                        ("server", json!(relay_cfg.server_url)),
                        ("username", json!(relay_cfg.username)),
                    ],
                );
                let _ = run_connected_session(
                    ws_stream,
                    local_port,
                    forwarded_proto,
                    &forwarded_host,
                    probe_token.clone(),
                    &local_http,
                    &config,
                    &logs,
                    &runtime,
                    &on_url_change,
                    &mut cmd_rx,
                    &mut stop_rx,
                )
                .await;
                if let Ok(mut rt) = runtime.lock() {
                    rt.connected = false;
                }
                if *stop_rx.borrow() {
                    break;
                }
                logs.warn("relay.disconnected", &[("server", json!(relay_cfg.server_url))]);
            }
            Ok(Err(tokio_tungstenite::tungstenite::Error::Http(resp)))
                if resp.status().as_u16() == 426 =>
            {
                let min_ver = resp
                    .headers()
                    .get(MIN_CLIENT_VERSION_HEADER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(normalize_semver)
                    .or_else(|| {
                        resp.body()
                            .as_deref()
                            .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
                            .and_then(|v| {
                                v.get("minClientVersion")
                                    .and_then(serde_json::Value::as_str)
                                    .and_then(normalize_semver)
                            })
                    });
                let srv_ver = resp
                    .headers()
                    .get(SERVER_VERSION_HEADER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(normalize_semver)
                    .or_else(|| {
                        resp.body()
                            .as_deref()
                            .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
                            .and_then(|v| {
                                v.get("serverVersion")
                                    .and_then(serde_json::Value::as_str)
                                    .and_then(normalize_semver)
                            })
                    });
                let msg = match min_ver.as_deref() {
                    Some(v) => format!("当前客户端版本过低，服务端要求升级至 v{v} 及以上版本"),
                    None => "当前客户端版本过低，请升级至最新版本后重连".to_string(),
                };
                logs.warn(
                    "relay.upgrade_required",
                    &[
                        ("min_client_version", json!(min_ver)),
                        ("server_version", json!(srv_ver)),
                    ],
                );
                if let Ok(mut rt) = runtime.lock() {
                    rt.connected = false;
                    rt.connecting = false;
                    rt.auth_failed = false;
                    rt.update_required = true;
                    rt.min_client_version = min_ver;
                    rt.server_version = srv_ver;
                    rt.error = Some(msg);
                }
                return;
            }
            Ok(Err(tokio_tungstenite::tungstenite::Error::Http(resp)))
                if matches!(resp.status().as_u16(), 401 | 403 | 404) =>
            {
                let code = resp.status().as_u16();
                let msg = if code == 404 {
                    "云端服务接口未开启或地址不正确（HTTP 404）".to_string()
                } else {
                    "登录已失效或账号已停用，请重新登录云端服务".to_string()
                };
                logs.warn(
                    "relay.auth_rejected",
                    &[("status", json!(code)), ("server", json!(relay_cfg.server_url))],
                );
                if let Ok(mut rt) = runtime.lock() {
                    rt.connected = false;
                    rt.connecting = false;
                    rt.auth_failed = code == 401 || code == 403;
                    rt.update_required = false;
                    rt.min_client_version = None;
                    rt.server_version = None;
                    rt.error = Some(msg);
                }
                return;
            }
            Ok(Err(e)) => {
                let secrets = logs.effective_secrets();
                let safe = crate::log_store::sanitize_single_line(&e.to_string(), 160, &secrets);
                logs.warn("relay.connect_failed", &[("err", json!(safe))]);
                if let Ok(mut rt) = runtime.lock() {
                    rt.connected = false;
                    rt.connecting = true;
                    rt.error = Some(format!("连接云端服务失败：{safe}"));
                }
            }
            Err(_) => {
                logs.warn("relay.connect_timeout", &[("server", json!(relay_cfg.server_url))]);
                if let Ok(mut rt) = runtime.lock() {
                    rt.connected = false;
                    rt.connecting = true;
                    rt.error = Some("连接云端服务超时，正在重试".to_string());
                }
            }
        }

        let delay_secs = RELAY_BACKOFF_SECS[attempt.min(RELAY_BACKOFF_SECS.len() - 1)];
        attempt = attempt.saturating_add(1);
        tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    break;
                }
            }
            _ = tokio::time::sleep(Duration::from_secs(delay_secs)) => {}
        }
    }

    if let Ok(mut rt) = runtime.lock() {
        rt.connected = false;
        rt.connecting = false;
    }
}

struct ActiveLocalForward {
    body_tx: Option<mpsc::Sender<Result<Bytes, std::io::Error>>>,
    abort_handle: AbortHandle,
}

#[allow(clippy::too_many_arguments)]
async fn run_connected_session<S>(
    ws_stream: tokio_tungstenite::WebSocketStream<S>,
    local_port: u16,
    forwarded_proto: &'static str,
    forwarded_host: &str,
    probe_token: Option<String>,
    local_http: &reqwest::Client,
    config: &Arc<RwLock<AppConfig>>,
    logs: &Arc<LogStore>,
    runtime: &Arc<Mutex<RelayRuntime>>,
    on_url_change: &Arc<dyn Fn() + Send + Sync>,
    cmd_rx: &mut mpsc::Receiver<RelayOutboundCmd>,
    stop_rx: &mut watch::Receiver<bool>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut ws_sink, mut ws_reader) = ws_stream.split();
    let (out_tx, mut out_rx) = mpsc::channel::<WsMessage>(RELAY_WS_OUT_CAP);

    let writer_task = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            if ws_sink.send(msg).await.is_err() {
                break;
            }
        }
    });

    let active_reqs: Arc<Mutex<HashMap<u64, ActiveLocalForward>>> =
        Arc::new(Mutex::new(HashMap::new()));

    loop {
        tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    let _ = out_tx.try_send(WsMessage::Close(None));
                    break;
                }
            }
            Some(cmd) = cmd_rx.recv() => {
                match cmd {
                    RelayOutboundCmd::SyncIngress(mode) => {
                        if let Ok(txt) = serde_json::to_string(&RelayControlFrame::IngressSync {
                            ingress_mode: mode.as_str().to_string(),
                            probe_token: probe_token.clone(),
                        }) {
                            let _ = out_tx.try_send(WsMessage::Text(txt));
                        }
                    }
                }
            }
            timed_msg = tokio::time::timeout(RELAY_WS_READ_TIMEOUT, ws_reader.next()) => {
                let Ok(msg) = timed_msg else {
                    break;
                };
                match msg {
                    Some(Ok(WsMessage::Text(txt))) => {
                        let Ok(frame) = serde_json::from_str::<RelayControlFrame>(&txt) else {
                            continue;
                        };
                        match frame {
                            RelayControlFrame::Hello {
                                space_url,
                                server_version,
                                min_client_version,
                                ..
                            } => {
                                if let Ok(mut rt) = runtime.lock() {
                                    let norm_srv =
                                        server_version.as_deref().and_then(normalize_semver);
                                    let norm_min =
                                        min_client_version.as_deref().and_then(normalize_semver);
                                    rt.connected = true;
                                    rt.connecting = false;
                                    rt.auth_failed = false;
                                    rt.error = None;
                                    rt.server_version = norm_srv;
                                    rt.min_client_version = norm_min.clone();
                                    rt.update_required = norm_min
                                        .as_deref()
                                        .is_some_and(|m| is_version_below(VERSION, m));
                                    if !space_url.trim().is_empty() {
                                        rt.space_url = Some(space_url.trim().to_string());
                                    }
                                }
                                let ingress_mode = config.read().await.ingress_mode;
                                if let Ok(sync_txt) = serde_json::to_string(&RelayControlFrame::IngressSync {
                                    ingress_mode: ingress_mode.as_str().to_string(),
                                    probe_token: probe_token.clone(),
                                }) {
                                    let _ = out_tx.send(WsMessage::Text(sync_txt)).await;
                                }
                                (on_url_change)();
                            }
                            RelayControlFrame::ReqHead {
                                stream_id,
                                method,
                                path,
                                query,
                                headers,
                                client_ip,
                                is_public: _,
                                has_body,
                            } => {
                                if !is_relay_forwardable_path(&path) {
                                    if let Ok(head_txt) = serde_json::to_string(&RelayControlFrame::ResHead {
                                        stream_id,
                                        status: 404,
                                        headers: vec![("content-type".into(), "text/plain; charset=utf-8".into())],
                                        has_body: false,
                                    }) {
                                        let _ = out_tx.try_send(WsMessage::Text(head_txt));
                                    }
                                    continue;
                                }
                                let overloaded = active_reqs.lock().is_ok_and(|m| {
                                    m.len() >= MAX_CONCURRENT_STREAMS_PER_TUNNEL
                                        && !m.contains_key(&stream_id)
                                });
                                if overloaded {
                                    if let Ok(head_txt) = serde_json::to_string(&RelayControlFrame::ResHead {
                                        stream_id,
                                        status: 503,
                                        headers: vec![("content-type".into(), "application/json; charset=utf-8".into())],
                                        has_body: false,
                                    }) {
                                        let _ = out_tx.try_send(WsMessage::Text(head_txt));
                                    }
                                    continue;
                                }
                                let (body_tx, body_rx) = if has_body {
                                    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(
                                        RELAY_STREAM_CHANNEL_CAP,
                                    );
                                    (Some(tx), Some(rx))
                                } else {
                                    (None, None)
                                };
                                let client = local_http.clone();
                                let out_tx_task = out_tx.clone();
                                let active_cleanup = Arc::clone(&active_reqs);
                                let logs_task = Arc::clone(logs);
                                let host_owned = forwarded_host.to_string();
                                let jh = tokio::spawn(async move {
                                    execute_local_forward(
                                        client,
                                        local_port,
                                        forwarded_proto,
                                        host_owned,
                                        stream_id,
                                        method,
                                        path,
                                        query,
                                        headers,
                                        client_ip,
                                        body_rx,
                                        out_tx_task,
                                        logs_task,
                                    )
                                    .await;
                                    if let Ok(mut map) = active_cleanup.lock() {
                                        map.remove(&stream_id);
                                    }
                                });
                                if let Ok(mut map) = active_reqs.lock()
                                    && let Some(prev) = map.insert(
                                        stream_id,
                                        ActiveLocalForward {
                                            body_tx,
                                            abort_handle: jh.abort_handle(),
                                        },
                                    )
                                {
                                    prev.abort_handle.abort();
                                }
                            }
                            RelayControlFrame::ReqEnd { stream_id } => {
                                if let Ok(mut map) = active_reqs.lock()
                                    && let Some(entry) = map.get_mut(&stream_id)
                                {
                                    entry.body_tx.take();
                                }
                            }
                            RelayControlFrame::StreamCancel { stream_id, .. } => {
                                let removed = active_reqs.lock().ok().and_then(|mut m| m.remove(&stream_id));
                                if let Some(entry) = removed {
                                    entry.abort_handle.abort();
                                }
                            }
                            RelayControlFrame::Ping { ts } => {
                                if let Ok(pong) = serde_json::to_string(&RelayControlFrame::Pong { ts }) {
                                    let _ = out_tx.try_send(WsMessage::Text(pong));
                                }
                            }
                            _ => {}
                        }
                    }
                    Some(Ok(WsMessage::Binary(bin))) => {
                        if let Some((CHUNK_REQ, stream_id, payload)) = decode_chunk_frame(&bin) {
                            let tx_opt = active_reqs
                                .lock()
                                .ok()
                                .and_then(|m| m.get(&stream_id).and_then(|e| e.body_tx.clone()));
                            if let Some(tx) = tx_opt
                                && tx.try_send(Ok(Bytes::copy_from_slice(payload))).is_err()
                            {
                                let removed = active_reqs
                                    .lock()
                                    .ok()
                                    .and_then(|mut m| m.remove(&stream_id));
                                if let Some(entry) = removed {
                                    entry.abort_handle.abort();
                                }
                                if let Ok(cancel_txt) =
                                    serde_json::to_string(&RelayControlFrame::StreamCancel {
                                        stream_id,
                                        reason: Some("本地转发请求体缓冲已满".to_string()),
                                    })
                                {
                                    let _ = out_tx.try_send(WsMessage::Text(cancel_txt));
                                }
                            }
                        }
                    }
                    Some(Ok(WsMessage::Ping(p))) => {
                        let _ = out_tx.try_send(WsMessage::Pong(p));
                    }
                    Some(Ok(WsMessage::Pong(_))) => {}
                    Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => break,
                    _ => {}
                }
            }
        }
    }

    writer_task.abort();
    if let Ok(mut map) = active_reqs.lock() {
        for (_, entry) in map.drain() {
            entry.abort_handle.abort();
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_local_forward(
    client: reqwest::Client,
    local_port: u16,
    forwarded_proto: &'static str,
    forwarded_host: String,
    stream_id: u64,
    method: String,
    path: String,
    query: Option<String>,
    headers: Vec<(String, String)>,
    client_ip: Option<String>,
    body_rx: Option<mpsc::Receiver<Result<Bytes, std::io::Error>>>,
    out_tx: mpsc::Sender<WsMessage>,
    logs: Arc<LogStore>,
) {
    let url = match query.as_deref().filter(|q| !q.is_empty()) {
        Some(q) => format!("http://127.0.0.1:{local_port}{path}?{q}"),
        None => format!("http://127.0.0.1:{local_port}{path}"),
    };
    let Ok(parsed_url) = url::Url::parse(&url) else {
        send_res_error(&out_tx, stream_id, 404).await;
        return;
    };
    if parsed_url.scheme() != "http"
        || parsed_url.host_str() != Some("127.0.0.1")
        || parsed_url.port() != Some(local_port)
        || !is_relay_forwardable_path(parsed_url.path())
    {
        send_res_error(&out_tx, stream_id, 404).await;
        return;
    }
    let req_method = match reqwest::Method::from_bytes(method.as_bytes()) {
        Ok(m) => m,
        Err(_) => {
            send_res_error(&out_tx, stream_id, 400).await;
            return;
        }
    };

    let dynamic_hop = collect_connection_hop_headers(
        headers.iter().map(|(k, v)| (k.as_str(), v.as_str())),
    );
    let mut req_builder = client.request(req_method, parsed_url.as_str());
    for (k, v) in headers {
        let lower = k.to_ascii_lowercase();
        if should_strip_forwarded_req_header(&lower, &dynamic_hop) {
            continue;
        }
        if let (Ok(hn), Ok(hv)) = (
            reqwest::header::HeaderName::from_bytes(k.as_bytes()),
            reqwest::header::HeaderValue::from_str(&v),
        ) {
            req_builder = req_builder.header(hn, hv);
        }
    }
    // 对所有经云端中继 WSS 隧道进入本地主控的流量无条件注入公网代理标识，
    // 绝不信任对端 is_public 或回环 client_ip，彻底防止降级为本机回环直连。
    if !forwarded_host.trim().is_empty() {
        req_builder = req_builder.header(reqwest::header::HOST, forwarded_host.trim());
    }
    let effective_client_ip = client_ip
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|raw| {
            normalize_ip_addr(raw)
                .filter(|ip| !is_loopback_ip(*ip))
                .map(|ip| ip.to_string())
        })
        .unwrap_or_else(|| RELAY_FALLBACK_PUBLIC_IP.to_string());
    req_builder = req_builder.header("x-forwarded-for", effective_client_ip);
    req_builder = req_builder.header("x-forwarded-proto", forwarded_proto);

    if let Some(rx) = body_rx {
        let body_stream = futures_util::stream::unfold(rx, |mut r| async move {
            r.recv().await.map(|item| (item, r))
        });
        req_builder = req_builder.body(reqwest::Body::wrap_stream(body_stream));
    }

    let resp = match req_builder.send().await {
        Ok(r) => r,
        Err(e) => {
            let secrets = logs.effective_secrets();
            let safe_err = crate::log_store::sanitize_single_line(&e.to_string(), 160, &secrets);
            let safe_path = if path.starts_with("/media/") {
                "/media/[redacted]".to_string()
            } else {
                crate::log_store::sanitize_single_line(&path, 120, &secrets)
            };
            logs.warn(
                "relay.local_forward_error",
                &[("path", json!(safe_path)), ("err", json!(safe_err))],
            );
            send_res_error(&out_tx, stream_id, 502).await;
            return;
        }
    };

    let status = resp.status().as_u16();
    let mut axum_headers = HeaderMap::new();
    for (k, v) in resp.headers() {
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(k.as_str().as_bytes()),
            HeaderValue::from_bytes(v.as_bytes()),
        ) {
            axum_headers.append(hn, hv);
        }
    }
    let clean_headers = sanitize_forwarded_res_headers(&axum_headers);
    let has_body = method != "HEAD" && status >= 200 && !matches!(status, 204 | 304);

    if let Ok(head_txt) = serde_json::to_string(&RelayControlFrame::ResHead {
        stream_id,
        status,
        headers: clean_headers,
        has_body,
    }) && out_tx.send(WsMessage::Text(head_txt)).await.is_err()
    {
        return;
    }

    if !has_body {
        return;
    }

    let mut stream = resp.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        match chunk_res {
            Ok(bytes) => {
                if bytes.is_empty() {
                    continue;
                }
                for slice in bytes.chunks(MAX_CHUNK_BYTES) {
                    let frame = encode_chunk_frame(CHUNK_RES, stream_id, slice);
                    if out_tx.send(WsMessage::Binary(frame)).await.is_err() {
                        return;
                    }
                }
            }
            Err(_) => {
                if let Ok(cancel_txt) = serde_json::to_string(&RelayControlFrame::StreamCancel {
                    stream_id,
                    reason: Some("读取本机响应流失败".to_string()),
                }) {
                    let _ = out_tx.send(WsMessage::Text(cancel_txt)).await;
                }
                return;
            }
        }
    }

    if let Ok(end_txt) = serde_json::to_string(&RelayControlFrame::ResEnd { stream_id }) {
        let _ = out_tx.send(WsMessage::Text(end_txt)).await;
    }
}

async fn send_res_error(out_tx: &mpsc::Sender<WsMessage>, stream_id: u64, status: u16) {
    if let Ok(head_txt) = serde_json::to_string(&RelayControlFrame::ResHead {
        stream_id,
        status,
        headers: vec![("content-type".into(), "application/json; charset=utf-8".into())],
        has_body: false,
    }) {
        let _ = out_tx.send(WsMessage::Text(head_txt)).await;
    }
}
