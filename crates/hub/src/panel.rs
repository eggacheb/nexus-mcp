//! 本机面板 HTTP 服务（严格绑定 `127.0.0.1:{panelPort}`）。
//!
//! 嵌入单文件前端 `web/dist/index.html`，并提供全量 `/api/*` 及多节点 `/api/nodes*` 接口，
//! 实施本机 Host 强校验、Origin/Sec-Fetch-Site 防跨站保护与 `Cache-Control: no-store`。

use std::collections::BTreeMap;
use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use nexus_executor::{CommandPolicySpec, PathGrant};
use serde_json::{Map, Value, json};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::sync::{RwLock, oneshot};

use crate::config::{
    AppConfig, IngressMode, LogLevel, TargetConfig, TunnelMode, UpstreamConfig,
    UpstreamMediaConfig, UpstreamTransport, get_runtime_identity, normalize_public_url,
    save_config_to_path, supported_shells_for_platform, validate_shell, validate_target_id,
    validate_upstream_id,
};
use crate::ingress::IngressGuard;
use crate::log_store::{LogStore, read_last_hotswap, redact_with_secrets, sanitize_single_line};
use crate::media::MediaLinkStore;
use crate::node_hub::{NodeHub, detect_lan_ipv4_urls};
use crate::oauth::OAuthProvider;
use crate::router::{ExecutorRouter, qualify_job_id, split_namespaced_job_id};
use crate::sessions::{SessionRegistry, WebSessionPatch, merge_web_session_meta};
use crate::tool_calls::{MAX_TOOL_CALL_RECORDS, ToolCallStatus, ToolCallStore};
use crate::tunnels::{TunnelCoordinator, probe_public_tunnel};
use crate::upstreams::UpstreamManager;

pub const PANEL_LISTEN_HOST: &str = "127.0.0.1";
const MAX_PANEL_BODY_BYTES: usize = 128 * 1024;
const PANEL_HTML: &str = include_str!("../../../web/dist/index.html");

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 由 `HubServer` 实现的主服务启停、配置重载与优雅退出回调接口。
pub trait PanelServiceControl: Send + Sync + 'static {
    fn is_mcp_running(&self) -> bool;
    fn mcp_port(&self) -> u16;
    fn mcp_local_url(&self) -> String;
    fn start_mcp(&self) -> BoxFuture<'_, Result<(), String>>;
    fn stop_mcp(&self) -> BoxFuture<'_, Result<(), String>>;
    fn reload_runtime_config(&self) -> BoxFuture<'_, Result<u16, String>>;
    fn trigger_shutdown(&self, include_tunnel: bool);
}

#[derive(Clone)]
pub struct PanelDeps {
    pub panel_port: u16,
    pub config: Arc<RwLock<AppConfig>>,
    pub config_path: PathBuf,
    pub config_write_lock: Arc<tokio::sync::Mutex<()>>,
    pub log_dir: PathBuf,
    pub logs: Arc<LogStore>,
    pub sessions: Arc<SessionRegistry>,
    pub tool_calls: Arc<ToolCallStore>,
    pub oauth: Arc<OAuthProvider>,
    pub ingress: Arc<IngressGuard>,
    pub upstreams: Arc<UpstreamManager>,
    pub media_store: Arc<MediaLinkStore>,
    pub node_hub: Arc<NodeHub>,
    pub router: Arc<ExecutorRouter>,
    pub tunnels: Arc<TunnelCoordinator>,
    pub service_ctrl: Arc<dyn PanelServiceControl>,
}

pub struct PanelHandle {
    pub port: u16,
    pub url: String,
    stop_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<tokio::task::JoinHandle<()>>,
}

impl PanelHandle {
    pub async fn close(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            let abort_handle = jh.abort_handle();
            if tokio::time::timeout(Duration::from_millis(150), jh)
                .await
                .is_err()
            {
                abort_handle.abort();
            }
        }
    }
}

pub fn collect_config_secrets(cfg: &AppConfig) -> Vec<String> {
    let mut out = Vec::new();
    if !cfg.token.trim().is_empty() {
        out.push(cfg.token.trim().to_string());
    }
    for up in cfg.upstreams.values() {
        if let Some(ref hdrs) = up.headers {
            for (k, v) in hdrs {
                let trimmed = v.trim();
                if trimmed.len() >= 6 {
                    let k_low = k.to_ascii_lowercase();
                    if k_low.contains("auth")
                        || k_low.contains("token")
                        || k_low.contains("key")
                        || k_low.contains("secret")
                        || k_low.contains("cookie")
                    {
                        out.push(trimmed.to_string());
                        if let Some(rest) = trimmed
                            .strip_prefix("Bearer ")
                            .or_else(|| trimmed.strip_prefix("bearer "))
                        {
                            let rt = rest.trim();
                            if rt.len() >= 6 {
                                out.push(rt.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

fn panel_json(status: StatusCode, payload: &Value) -> Response {
    let body = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn panel_html_response() -> Response {
    let mut resp = Response::new(Body::from(PANEL_HTML));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn host_allowed(headers: &HeaderMap, panel_port: u16) -> Result<(), Response> {
    let raw = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let ok = raw == format!("{PANEL_LISTEN_HOST}:{panel_port}")
        || raw.eq_ignore_ascii_case(&format!("localhost:{panel_port}"))
        || raw == format!("[::1]:{panel_port}");
    if ok {
        Ok(())
    } else {
        let shown = if raw.is_empty() { "(空)" } else { raw };
        Err(panel_json(
            StatusCode::FORBIDDEN,
            &json!({ "error": format!("面板只接受本机 Host，收到 {shown}") }),
        ))
    }
}

fn check_unsafe_origin(headers: &HeaderMap, panel_port: u16) -> Result<(), Response> {
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok())
        && !origin.is_empty()
    {
        let allowed = origin == format!("http://{PANEL_LISTEN_HOST}:{panel_port}")
            || origin.eq_ignore_ascii_case(&format!("http://localhost:{panel_port}"))
            || origin == format!("http://[::1]:{panel_port}");
        if !allowed {
            return Err(panel_json(
                StatusCode::FORBIDDEN,
                &json!({ "error": "拒绝跨站写操作" }),
            ));
        }
    }
    if headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.eq_ignore_ascii_case("cross-site"))
    {
        return Err(panel_json(
            StatusCode::FORBIDDEN,
            &json!({ "error": "拒绝跨站写操作" }),
        ));
    }
    Ok(())
}

fn check_unsafe_write(headers: &HeaderMap, panel_port: u16) -> Result<(), Response> {
    check_unsafe_origin(headers, panel_port)?;
    let ctype = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    if !ctype.eq_ignore_ascii_case("application/json") {
        return Err(panel_json(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            &json!({ "error": "写操作只接受 application/json" }),
        ));
    }
    Ok(())
}

async fn parse_write_json(
    headers: &HeaderMap,
    body: Body,
    panel_port: u16,
) -> Result<Map<String, Value>, Response> {
    check_unsafe_write(headers, panel_port)?;
    let bytes = to_bytes(body, MAX_PANEL_BODY_BYTES).await.map_err(|_| {
        panel_json(
            StatusCode::PAYLOAD_TOO_LARGE,
            &json!({ "error": "请求体超过大小上限" }),
        )
    })?;
    let parsed: Value = serde_json::from_slice(&bytes).map_err(|_| {
        panel_json(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "请求体不是合法 JSON" }),
        )
    })?;
    match parsed {
        Value::Object(map) => Ok(map),
        _ => Err(panel_json(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "请求体必须是 JSON 对象" }),
        )),
    }
}

fn decode_path_segment(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.contains('/') {
        return None;
    }
    let mut bytes = Vec::with_capacity(raw.len());
    let src = raw.as_bytes();
    let mut i = 0;
    while i < src.len() {
        if src[i] == b'%' {
            if i + 2 >= src.len() {
                return None;
            }
            let hex = std::str::from_utf8(&src[i + 1..i + 3]).ok()?;
            let b = u8::from_str_radix(hex, 16).ok()?;
            bytes.push(b);
            i += 3;
        } else {
            bytes.push(src[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(bytes).ok()?;
    if decoded.trim().is_empty() || decoded.contains('/') {
        None
    } else {
        Some(decoded)
    }
}

fn parse_query_params(query: Option<&str>) -> Vec<(String, String)> {
    let Some(q) = query else {
        return Vec::new();
    };
    url::form_urlencoded::parse(q.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn get_query_param<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn path_cmp_key(p: &str) -> String {
    let norm = p.replace('\\', "/");
    let trimmed = if norm.len() > 1 {
        norm.trim_end_matches('/')
    } else {
        norm.as_str()
    };
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_string()
    }
}

async fn pick_folder_for_platform(initial: &str) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        let mut args: Vec<String> = vec![
            "-e".into(),
            "on run argv".into(),
            "-e".into(),
            "if (count of argv) > 0 then".into(),
            "-e".into(),
            "  try".into(),
            "-e".into(),
            "    return POSIX path of (choose folder with prompt \"选择 nexus-mcp 的沙箱根目录\" default location POSIX file (item 1 of argv))".into(),
            "-e".into(),
            "  on error number -128".into(),
            "-e".into(),
            "    error number -128".into(),
            "-e".into(),
            "  on error".into(),
            "-e".into(),
            "    return POSIX path of (choose folder with prompt \"选择 nexus-mcp 的沙箱根目录\")".into(),
            "-e".into(),
            "  end try".into(),
            "-e".into(),
            "else".into(),
            "-e".into(),
            "  return POSIX path of (choose folder with prompt \"选择 nexus-mcp 的沙箱根目录\")".into(),
            "-e".into(),
            "end if".into(),
            "-e".into(),
            "end run".into(),
            "--".into(),
        ];
        if initial.starts_with('/') {
            args.push(initial.to_string());
        }
        let out = tokio::time::timeout(
            Duration::from_secs(180),
            Command::new("osascript")
                .args(&args)
                .stdin(Stdio::null())
                .output(),
        )
        .await
        .map_err(|_| "目录选择框等待超时".to_string())?
        .map_err(|e| e.to_string())?;
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return Ok(if s.len() > 1 {
                s.trim_end_matches('/').to_string()
            } else {
                s
            });
        }
        let err_txt = String::from_utf8_lossy(&out.stderr);
        if err_txt.contains("-128") || err_txt.to_ascii_lowercase().contains("user cancel") {
            return Ok(String::new());
        }
        return Err(err_txt.trim().to_string());
    }

    #[cfg(windows)]
    {
        let win_initial = initial.replace('/', "\\");
        let script = [
            "[Console]::OutputEncoding = [Text.Encoding]::UTF8",
            "Add-Type -AssemblyName System.Windows.Forms",
            "Add-Type -TypeDefinition @'",
            "using System;",
            "using System.Runtime.InteropServices;",
            "using System.Windows.Forms;",
            "public static class NexusWin32 {",
            "  [DllImport(\"user32.dll\")]",
            "  public static extern IntPtr GetForegroundWindow();",
            "}",
            "public class NexusOwner : IWin32Window {",
            "  private readonly IntPtr handle;",
            "  public NexusOwner(IntPtr h) { handle = h; }",
            "  public IntPtr Handle { get { return handle; } }",
            "}",
            "'@ -ReferencedAssemblies System.Windows.Forms",
            "$dialog = New-Object System.Windows.Forms.FolderBrowserDialog",
            "$dialog.Description = \"选择 nexus-mcp 的沙箱根目录\"",
            "if ($env:NEXUS_BROWSE_INITIAL) { $dialog.SelectedPath = $env:NEXUS_BROWSE_INITIAL }",
            "$dialog.ShowNewFolderButton = $true",
            "$owner = [NexusWin32]::GetForegroundWindow()",
            "if ($owner -ne [IntPtr]::Zero) {",
            "  $result = $dialog.ShowDialog([NexusOwner]::new($owner))",
            "} else {",
            "  $result = $dialog.ShowDialog()",
            "}",
            "if ($result -eq [System.Windows.Forms.DialogResult]::OK) { Write-Output $dialog.SelectedPath }",
        ]
        .join("\n");

        let args = [
            "-NoProfile",
            "-STA",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &script,
        ];
        for prog in ["pwsh.exe", "powershell.exe"] {
            let mut cmd = Command::new(prog);
            cmd.args(args)
                .env("NEXUS_BROWSE_INITIAL", &win_initial)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .creation_flags(CREATE_NO_WINDOW);
            match cmd.spawn() {
                Ok(child) => {
                    let out = tokio::time::timeout(Duration::from_secs(180), child.wait_with_output())
                        .await
                        .map_err(|_| "系统文件夹选择框等待超时".to_string())?
                        .map_err(|e| e.to_string())?;
                    if out.status.success() {
                        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_string());
                    }
                    let err_txt = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    return Err(if err_txt.is_empty() {
                        format!("{prog} 退出码 {:?}", out.status.code())
                    } else {
                        err_txt
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("未找到 pwsh.exe 或 powershell.exe".to_string())
    }

    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = initial;
        Err("当前无头环境不支持原生弹窗选目录，已自动切换为远程目录树浏览".to_string())
    }
}

impl PanelDeps {
    async fn effective_hub_base_url(&self) -> String {
        let strip_mcp = |u: &str| -> String {
            u.trim()
                .trim_end_matches('/')
                .trim_end_matches("/mcp")
                .trim_end_matches('/')
                .to_string()
        };
        let cfg = self.config.read().await;
        if let Some(ref pub_u) = cfg.public_url
            && !pub_u.trim().is_empty()
        {
            let cleaned = strip_mcp(pub_u);
            if !cleaned.is_empty() {
                return cleaned;
            }
        }
        drop(cfg);
        if self.tunnels.active_mode().await != crate::config::TunnelMode::None {
            let tun_url = self.tunnels.active_public_url().await;
            if !tun_url.trim().is_empty() {
                let cleaned = strip_mcp(&tun_url);
                if !cleaned.is_empty() {
                    return cleaned;
                }
            }
        }
        let mcp_port = self.service_ctrl.mcp_port();
        let lan = detect_lan_ipv4_urls(mcp_port);
        lan.into_iter()
            .next()
            .unwrap_or_else(|| format!("http://127.0.0.1:{mcp_port}"))
    }

    async fn status_payload(&self) -> Value {
        let running = self.service_ctrl.is_mcp_running();
        let mcp_port = self.service_ctrl.mcp_port();
        let mcp_url = self.service_ctrl.mcp_local_url();
        let identity = get_runtime_identity();
        let pairing = self.oauth.pairing_status();

        let executor = match self.router.ping_local().await {
            Ok(ms) => json!({
                "state": "up",
                "ok": true,
                "label": "在线",
                "detail": "进程内 0ms 直调正常",
                "ms": ms,
            }),
            Err(err) => json!({
                "state": "down",
                "ok": false,
                "label": "异常",
                "detail": err,
            }),
        };
        let tunnel = self.tunnels.status(mcp_port).await;

        let cfg = self.config.read().await;
        let last_hotswap = read_last_hotswap(&self.log_dir, &cfg.token);
        let node_count = 1 + cfg.nodes.len();
        let online_node_count = 1 + self.node_hub.online_count();
        let pending_knock_count = self.node_hub.pending_knock_count();

        json!({
            "service": {
                "state": if running { "running" } else { "stopped" },
                "label": if running { "运行中" } else { "已停止" },
                "port": mcp_port,
                "url": mcp_url,
                "sessions": self.sessions.active_count(),
            },
            "executor": executor,
            "tunnel": tunnel,
            "root": cfg.root,
            "panelPort": self.panel_port,
            "version": identity.version,
            "buildId": identity.build_id,
            "startedAt": identity.started_at,
            "pid": identity.pid,
            "lastHotswap": last_hotswap,
            "security": {
                "ingressMode": cfg.ingress_mode.as_str(),
                "ingressBlockedCount": self.ingress.blocked_count(),
                "locked": pairing.locked,
                "openUntil": pairing.open_until,
                "authorizedClients": pairing.authorized_clients,
            },
            "publicUrl": cfg.public_url.clone().unwrap_or_default(),
            "targetCount": cfg.targets.len(),
            "nodeCount": node_count,
            "onlineNodeCount": online_node_count,
            "pendingKnockCount": pending_knock_count,
        })
    }

    async fn credentials_payload(&self) -> Value {
        let mode = self.tunnels.active_mode().await;
        let ephemeral = self.tunnels.is_ephemeral().await;
        let tun_pub = self.tunnels.active_public_url().await;
        let mcp_port = self.service_ctrl.mcp_port();
        let local_mcp_url = self.service_ctrl.mcp_local_url();

        let cfg = self.config.read().await;
        let active_base = cfg
            .public_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or(tun_pub);

        let public_mcp_url = if active_base.is_empty() {
            String::new()
        } else if active_base.ends_with("/mcp") {
            active_base.clone()
        } else {
            format!("{}/mcp", active_base.trim_end_matches('/'))
        };

        let oauth_base = if active_base.is_empty() {
            format!("http://127.0.0.1:{mcp_port}")
        } else {
            active_base.trim_end_matches("/mcp").trim_end_matches('/').to_string()
        };

        json!({
            "url": local_mcp_url,
            "publicUrl": public_mcp_url,
            "token": cfg.token,
            "tunnelMode": mode.as_str(),
            "ephemeral": ephemeral,
            "oauth": {
                "url": oauth_base,
                "available": !cfg.token.is_empty(),
            },
        })
    }

    async fn settings_payload(&self) -> Value {
        let cfg = self.config.read().await;
        let policy_str = serde_json::to_string(&cfg.command_policy).unwrap_or_else(|_| "{}".into());
        json!({
            "shell": cfg.shell,
            "supportedShells": supported_shells_for_platform(),
            "maxOutputBytes": cfg.max_output_bytes,
            "defaultTimeoutMs": cfg.default_timeout_ms,
            "logLevel": cfg.log_level.as_str(),
            "ingressMode": cfg.ingress_mode.as_str(),
            "tunnelUrl": cfg.tunnel_url.clone().unwrap_or_default(),
            "commandPolicy": policy_str,
        })
    }

    async fn targets_list_vec(&self) -> Vec<TargetConfig> {
        let cfg = self.config.read().await;
        cfg.targets.values().cloned().collect()
    }
}

pub async fn start_panel_server(mut deps: PanelDeps) -> Result<PanelHandle, String> {
    let bind_addr = format!("{PANEL_LISTEN_HOST}:{}", deps.panel_port);
    let listener = TcpListener::bind(&bind_addr).await.map_err(|e| {
        format!(
            "面板端口 {} 绑定失败: {e}。改 config.json 的 panelPort 或关掉占用它的程序。",
            deps.panel_port
        )
    })?;
    let actual_port = listener
        .local_addr()
        .map(|a: SocketAddr| a.port())
        .unwrap_or(deps.panel_port);
    deps.panel_port = actual_port;
    let panel_url = format!("http://{PANEL_LISTEN_HOST}:{actual_port}");
    deps.logs.info("panel.ready", &[("url", json!(panel_url))]);

    let app = Router::new()
        .fallback(handle_panel_request)
        .with_state(Arc::new(deps));

    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let join_handle = tokio::spawn(async move {
        let server = axum::serve(listener, app).with_graceful_shutdown(async move {
            let _ = stop_rx.await;
        });
        let _ = server.await;
    });

    Ok(PanelHandle {
        port: actual_port,
        url: panel_url,
        stop_tx: Some(stop_tx),
        join_handle: Some(join_handle),
    })
}

fn is_spa_html_route(pathname: &str) -> bool {
    if pathname == "/" || pathname == "/index.html" {
        return true;
    }
    if pathname == "/api" || pathname.starts_with("/api/") {
        return false;
    }
    matches!(
        pathname,
        "/jobs"
            | "/dashboard"
            | "/settings"
            | "/new"
            | "/workspaces"
            | "/workspace"
            | "/sessions"
            | "/session"
    ) || pathname.starts_with("/settings/")
        || pathname.starts_with("/new/")
        || pathname.starts_with("/workspaces/")
        || pathname.starts_with("/workspace/")
        || pathname.starts_with("/sessions/")
        || pathname.starts_with("/session/")
}

async fn handle_panel_request(
    State(deps): State<Arc<PanelDeps>>,
    req: Request,
) -> Response {
    let (parts, body) = req.into_parts();
    let method = parts.method;
    let headers = parts.headers;
    let pathname = parts.uri.path().to_string();
    let query = parts.uri.query().map(String::from);

    if let Err(resp) = host_allowed(&headers, deps.panel_port) {
        return resp;
    }

    // 1. 单文件前端页面（含 SPA 前端路由直达与 F5 刷新支持）
    if method == Method::GET && is_spa_html_route(&pathname) {
        return panel_html_response();
    }

    // 2. 核心状态、凭据与热切换记录
    if method == Method::GET && pathname == "/api/status" {
        return panel_json(StatusCode::OK, &deps.status_payload().await);
    }
    if method == Method::GET && pathname == "/api/credentials" {
        return panel_json(StatusCode::OK, &deps.credentials_payload().await);
    }
    if method == Method::GET && pathname == "/api/hotswap" {
        let cfg = deps.config.read().await;
        let last = read_last_hotswap(&deps.log_dir, &cfg.token);
        return panel_json(StatusCode::OK, &json!({ "lastHotswap": last }));
    }

    // 3. 日志与结构化工具调用流
    if method == Method::GET && pathname == "/api/logs" {
        let params = parse_query_params(query.as_deref());
        let mut level: Option<LogLevel> = None;
        if let Some(lv_raw) = get_query_param(&params, "level").map(str::trim).filter(|s| !s.is_empty()) {
            let Some(parsed) = LogLevel::parse_str(lv_raw) else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("不支持的 level 参数：{lv_raw}") }),
                );
            };
            level = Some(parsed);
        }
        let mut limit: Option<usize> = None;
        if let Some(lim_raw) = get_query_param(&params, "limit").map(str::trim).filter(|s| !s.is_empty()) {
            let Ok(parsed) = lim_raw.parse::<usize>() else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("limit 必须是正整数，收到：{lim_raw}") }),
                );
            };
            if parsed < 1 {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("limit 必须是正整数，收到：{lim_raw}") }),
                );
            }
            limit = Some(parsed);
        }
        let q = get_query_param(&params, "q");
        let secrets = {
            let cfg = deps.config.read().await;
            collect_config_secrets(&cfg)
        };
        let lines: Vec<String> = deps
            .logs
            .query(level, limit, q)
            .into_iter()
            .map(|l| redact_with_secrets(&l, &secrets))
            .collect();
        return panel_json(StatusCode::OK, &json!({ "lines": lines }));
    }

    if method == Method::GET && pathname == "/api/tool-calls" {
        let params = parse_query_params(query.as_deref());
        let mut status: Option<ToolCallStatus> = None;
        if let Some(st_raw) = get_query_param(&params, "status").map(str::trim).filter(|s| !s.is_empty()) {
            let Some(parsed) = ToolCallStatus::parse_str(st_raw) else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("不支持的 status 参数：{st_raw}") }),
                );
            };
            status = Some(parsed);
        }
        let mut limit: Option<usize> = None;
        if let Some(lim_raw) = get_query_param(&params, "limit").map(str::trim).filter(|s| !s.is_empty()) {
            let Ok(parsed) = lim_raw.parse::<usize>() else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("limit 必须是正整数，收到：{lim_raw}") }),
                );
            };
            if parsed < 1 {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("limit 必须是正整数，收到：{lim_raw}") }),
                );
            }
            limit = Some(parsed.min(MAX_TOOL_CALL_RECORDS));
        }
        let sid = get_query_param(&params, "sid").map(str::trim).filter(|s| !s.is_empty());
        let sids_vec: Vec<String> = params
            .iter()
            .filter(|(k, _)| k == "sids")
            .flat_map(|(_, v)| v.split(','))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        let sids_opt = if sids_vec.is_empty() {
            None
        } else {
            Some(sids_vec.as_slice())
        };
        let q = get_query_param(&params, "q");
        let secrets = {
            let cfg = deps.config.read().await;
            collect_config_secrets(&cfg)
        };
        let calls = deps
            .tool_calls
            .query(sid, sids_opt, status, q, limit, &secrets);
        return panel_json(StatusCode::OK, &json!({ "calls": calls }));
    }

    // 4. 目录选择与默认根目录切换
    if method == Method::POST && pathname == "/api/browse" {
        let body_map = match parse_write_json(&headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let default_root = deps.config.read().await.root.clone();
        let start = body_map
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && Path::new(s).is_absolute())
            .map(String::from)
            .unwrap_or(default_root);
        return match pick_folder_for_platform(&start).await {
            Ok(picked) => panel_json(StatusCode::OK, &json!({ "path": picked })),
            Err(e) => panel_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({ "error": format!("打开目录选择框失败：{e}") }),
            ),
        };
    }

    if method == Method::POST && pathname == "/api/root" {
        let body_map = match parse_write_json(&headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let input = body_map
            .get("root")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if input.is_empty() {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "root 不能为空" }));
        }
        let p = Path::new(input);
        if !p.is_absolute() {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": format!("root 需要绝对路径，收到的是 {input}") }),
            );
        }
        if !p.is_dir() {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": format!("目录不存在: {}", p.display()) }),
            );
        }
        let canonical = p.to_string_lossy().into_owned();
        {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            cfg.root = canonical.clone();
            if let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
        }
        deps.logs.info("panel.root", &[("root", json!(canonical))]);
        return panel_json(StatusCode::OK, &deps.status_payload().await);
    }

    // 5. 运行参数（/api/settings）
    if method == Method::GET && pathname == "/api/settings" {
        return panel_json(StatusCode::OK, &deps.settings_payload().await);
    }

    if method == Method::POST && pathname == "/api/settings" {
        let body_map = match parse_write_json(&headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };

        let mut next_shell: Option<String> = None;
        let mut next_max_out: Option<u64> = None;
        let mut next_timeout: Option<u64> = None;
        let mut next_log_level: Option<LogLevel> = None;
        let mut next_ingress: Option<IngressMode> = None;
        let mut next_tunnel_url: Option<Option<String>> = None;
        let mut next_cmd_policy: Option<CommandPolicySpec> = None;

        if let Some(v) = body_map.get("shell") {
            let Some(s) = v.as_str() else {
                return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "shell 必须是字符串" }));
            };
            if let Err(e) = validate_shell(s) {
                return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e }));
            }
            next_shell = Some(s.trim().to_string());
        }
        if let Some(v) = body_map.get("maxOutputBytes") {
            let Some(n) = v.as_u64().filter(|&n| n >= 1) else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "maxOutputBytes 必须是正整数" }),
                );
            };
            next_max_out = Some(n);
        }
        if let Some(v) = body_map.get("defaultTimeoutMs") {
            let Some(n) = v.as_u64().filter(|&n| n >= 1) else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "defaultTimeoutMs 必须是正整数" }),
                );
            };
            next_timeout = Some(n);
        }
        if let Some(v) = body_map.get("logLevel") {
            let Some(s) = v.as_str().and_then(LogLevel::parse_str) else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "logLevel 只支持 debug / info / warn / error" }),
                );
            };
            next_log_level = Some(s);
        }
        if let Some(v) = body_map.get("ingressMode") {
            let Some(s) = v.as_str() else {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "ingressMode 必须是字符串" }),
                );
            };
            match IngressMode::parse_str(s) {
                Ok(m) => next_ingress = Some(m),
                Err(e) => return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
            }
        }
        if let Some(v) = body_map.get("tunnelUrl") {
            match v {
                Value::Null => next_tunnel_url = Some(None),
                Value::String(s) => {
                    let t = s.trim();
                    if t.is_empty() {
                        next_tunnel_url = Some(None);
                    } else if t.chars().any(char::is_whitespace) {
                        return panel_json(
                            StatusCode::BAD_REQUEST,
                            &json!({ "error": "tunnelUrl 不能包含空白字符" }),
                        );
                    } else {
                        next_tunnel_url = Some(Some(t.to_string()));
                    }
                }
                _ => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": "tunnelUrl 必须是字符串" }),
                    );
                }
            }
        }
        if let Some(v) = body_map.get("commandPolicy") {
            let parsed_pol: Result<CommandPolicySpec, String> = match v {
                Value::String(s) => {
                    let t = s.trim();
                    if t.is_empty() {
                        Ok(CommandPolicySpec::default())
                    } else {
                        serde_json::from_str(t)
                            .map_err(|e| format!("commandPolicy JSON 解析失败: {e}"))
                    }
                }
                other => serde_json::from_value(other.clone())
                    .map_err(|e| format!("commandPolicy 格式非法: {e}")),
            };
            match parsed_pol {
                Ok(p) => next_cmd_policy = Some(p),
                Err(e) => return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
            }
        }

        {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            if let Some(s) = next_shell {
                cfg.shell = s;
            }
            if let Some(n) = next_max_out {
                cfg.max_output_bytes = n;
            }
            if let Some(n) = next_timeout {
                cfg.default_timeout_ms = n;
            }
            if let Some(lv) = next_log_level {
                cfg.log_level = lv;
            }
            if let Some(im) = next_ingress {
                cfg.ingress_mode = im;
            }
            if let Some(tu) = next_tunnel_url {
                cfg.tunnel_url = tu;
            }
            if let Some(cp) = next_cmd_policy {
                cfg.command_policy = cp;
            }
            if let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            let secrets = collect_config_secrets(&cfg);
            deps.logs.update_config(cfg.log_level, secrets);
            deps.logs.info(
                "panel.settings",
                &[
                    ("shell", json!(cfg.shell)),
                    ("logLevel", json!(cfg.log_level.as_str())),
                    ("ingressMode", json!(cfg.ingress_mode.as_str())),
                ],
            );
        }

        let mut status = deps.status_payload().await;
        if let Some(obj) = status.as_object_mut() {
            obj.insert("settings".into(), deps.settings_payload().await);
        }
        return panel_json(StatusCode::OK, &status);
    }

    // 6. 服务控制（/api/service）
    if method == Method::POST && pathname == "/api/service" {
        let body_map = match parse_write_json(&headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let action = body_map.get("action").and_then(Value::as_str).unwrap_or("");
        let op_res = match action {
            "stop" => {
                let r = deps.service_ctrl.stop_mcp().await;
                if r.is_ok() {
                    deps.logs.info("panel.service", &[("action", json!("stop"))]);
                }
                r
            }
            "start" => {
                let r = deps.service_ctrl.start_mcp().await;
                if r.is_ok() {
                    deps.logs.info("panel.service", &[("action", json!("start"))]);
                }
                r
            }
            "restart" => {
                let _ = deps.service_ctrl.stop_mcp().await;
                let r = deps.service_ctrl.start_mcp().await;
                if r.is_ok() {
                    deps.logs.info("panel.service", &[("action", json!("restart"))]);
                }
                r
            }
            "reload" => match deps.service_ctrl.reload_runtime_config().await {
                Ok(loaded_panel_port) => {
                    let cfg = deps.config.read().await;
                    deps.logs.info(
                        "panel.service",
                        &[
                            ("action", json!("reload")),
                            ("root", json!(cfg.root)),
                            ("logLevel", json!(cfg.log_level.as_str())),
                        ],
                    );
                    drop(cfg);
                    if loaded_panel_port != deps.panel_port {
                        deps.logs.warn(
                            "panel.reload_port_pending",
                            &[("panelPort", json!(loaded_panel_port))],
                        );
                    }
                    Ok(())
                }
                Err(e) => Err(e),
            },
            _ => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("未知操作: {action}") }),
                );
            }
        };

        if let Err(err) = op_res {
            let secrets = {
                let cfg = deps.config.read().await;
                collect_config_secrets(&cfg)
            };
            let safe = sanitize_single_line(&err, 240, &secrets);
            deps.logs
                .error("panel.service_error", &[("action", json!(action)), ("err", json!(safe))]);
            return panel_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({ "error": format!("操作失败: {safe}") }),
            );
        }
        return panel_json(StatusCode::OK, &deps.status_payload().await);
    }

    // 7. 内置隧道控制（/api/tunnel）
    if method == Method::POST && pathname == "/api/tunnel" {
        let body_map = match parse_write_json(&headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let action = body_map.get("action").and_then(Value::as_str).unwrap_or("");
        let mcp_port = deps.service_ctrl.mcp_port();

        match action {
            "mode" => {
                let Some(mode_raw) = body_map.get("mode").and_then(Value::as_str) else {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": "缺少合法的 mode 参数（none / quick / tailscale / named）" }),
                    );
                };
                let next_mode = match TunnelMode::parse_str(mode_raw) {
                    Ok(m) => m,
                    Err(e) => return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
                };
                let _lock = deps.config_write_lock.lock().await;
                match deps.tunnels.switch_mode(next_mode, mcp_port).await {
                    Ok((from, to)) => {
                        deps.logs.info(
                            "panel.tunnel",
                            &[
                                ("action", json!("mode")),
                                ("from", json!(from.as_str())),
                                ("to", json!(to.as_str())),
                            ],
                        );
                    }
                    Err(e) => {
                        let code = if e.bad_request {
                            StatusCode::BAD_REQUEST
                        } else {
                            StatusCode::INTERNAL_SERVER_ERROR
                        };
                        return panel_json(code, &json!({ "error": e.message }));
                    }
                }
            }
            "detect-tailscale" => {
                let ts = deps.tunnels.detect_tailscale(mcp_port).await;
                return panel_json(
                    StatusCode::OK,
                    &json!({
                        "tailscale": ts,
                        "status": deps.status_payload().await,
                    }),
                );
            }
            "start" => {
                let _lock = deps.config_write_lock.lock().await;
                match deps.tunnels.start(mcp_port).await {
                    Ok(res) => {
                        let m = deps.tunnels.active_mode().await;
                        deps.logs.info(
                            "panel.tunnel",
                            &[
                                ("action", json!("start")),
                                ("mode", json!(m.as_str())),
                                ("started", json!(res.started)),
                                ("pid", json!(res.pid)),
                                ("reason", json!(res.reason)),
                            ],
                        );
                    }
                    Err(e) => {
                        let code = if e.bad_request {
                            StatusCode::BAD_REQUEST
                        } else {
                            StatusCode::INTERNAL_SERVER_ERROR
                        };
                        return panel_json(code, &json!({ "error": e.message }));
                    }
                }
            }
            "stop" => match deps.tunnels.stop().await {
                Ok(()) => {
                    let m = deps.tunnels.active_mode().await;
                    deps.logs.info(
                        "panel.tunnel",
                        &[("action", json!("stop")), ("mode", json!(m.as_str()))],
                    );
                }
                Err(e) => {
                    let code = if e.bad_request {
                        StatusCode::BAD_REQUEST
                    } else {
                        StatusCode::INTERNAL_SERVER_ERROR
                    };
                    return panel_json(code, &json!({ "error": e.message }));
                }
            },
            "probe" => {
                let tun_pub = deps.tunnels.active_public_url().await;
                let cfg_pub = {
                    let cfg = deps.config.read().await;
                    cfg.public_url
                        .clone()
                        .or_else(|| cfg.tunnel_url.clone())
                };
                let target = if !tun_pub.trim().is_empty() {
                    Some(tun_pub)
                } else {
                    cfg_pub
                };
                let probe =
                    probe_public_tunnel(target.as_deref(), deps.ingress.probe_token()).await;
                if probe.ok {
                    deps.logs.info(
                        "tunnel.probe",
                        &[
                            ("ok", json!(true)),
                            ("status", json!(probe.status)),
                            ("ms", json!(probe.ms)),
                        ],
                    );
                } else {
                    deps.logs.warn(
                        "tunnel.probe",
                        &[
                            ("ok", json!(false)),
                            ("ms", json!(probe.ms)),
                            ("err", json!(probe.error)),
                        ],
                    );
                }
                return panel_json(StatusCode::OK, &json!({ "probe": probe }));
            }
            _ => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("未知操作: {action}") }),
                );
            }
        }
        return panel_json(StatusCode::OK, &deps.status_payload().await);
    }

    // 8. OAuth 配对窗口与客户端管理
    if method == Method::POST && pathname == "/api/pairing/open" {
        if let Err(r) = check_unsafe_write(&headers, deps.panel_port) {
            return r;
        }
        let pairing = deps.oauth.open_pairing_window(None);
        deps.logs.info(
            "panel.pairing",
            &[("action", json!("open")), ("openUntil", json!(pairing.open_until))],
        );
        let mut st = deps.status_payload().await;
        if let Some(obj) = st.as_object_mut()
            && let Ok(Value::Object(p_obj)) = serde_json::to_value(&pairing)
        {
            for (k, v) in p_obj {
                obj.insert(k, v);
            }
        }
        return panel_json(StatusCode::OK, &st);
    }

    if method == Method::POST && pathname == "/api/pairing/lock" {
        if let Err(r) = check_unsafe_write(&headers, deps.panel_port) {
            return r;
        }
        let pairing = deps.oauth.lock_pairing();
        deps.logs
            .info("panel.pairing", &[("action", json!("lock"))]);
        let mut st = deps.status_payload().await;
        if let Some(obj) = st.as_object_mut()
            && let Ok(Value::Object(p_obj)) = serde_json::to_value(&pairing)
        {
            for (k, v) in p_obj {
                obj.insert(k, v);
            }
        }
        return panel_json(StatusCode::OK, &st);
    }

    if method == Method::POST && pathname == "/api/oauth/revoke-all" {
        if let Err(r) = check_unsafe_write(&headers, deps.panel_port) {
            return r;
        }
        let revoked = deps.oauth.revoke_all();
        let revoked_sessions = deps.sessions.revoke_all();
        let secrets = {
            let cfg = deps.config.read().await;
            collect_config_secrets(&cfg)
        };
        deps.tool_calls
            .abort_all("授权已全部吊销", &secrets);
        deps.media_store.clear();
        deps.logs.warn(
            "panel.oauth_revoke_all",
            &[
                ("revokedClients", json!(revoked.revoked_clients)),
                ("revokedTokens", json!(revoked.revoked_tokens)),
                ("revokedSessions", json!(revoked_sessions)),
            ],
        );
        let mut st = deps.status_payload().await;
        if let Some(obj) = st.as_object_mut() {
            obj.insert(
                "revoked".into(),
                json!({
                    "revokedClients": revoked.revoked_clients,
                    "revokedTokens": revoked.revoked_tokens,
                    "revokedCodes": revoked.revoked_codes,
                    "revokedSessions": revoked_sessions,
                }),
            );
        }
        return panel_json(StatusCode::OK, &st);
    }

    if method == Method::GET && pathname == "/api/oauth/clients" {
        return panel_json(
            StatusCode::OK,
            &json!({ "clients": deps.oauth.list_authorized_clients() }),
        );
    }

    if method == Method::DELETE && let Some(rest) = pathname.strip_prefix("/api/oauth/clients/") {
        if let Err(r) = check_unsafe_origin(&headers, deps.panel_port) {
            return r;
        }
        let Some(client_id) = decode_path_segment(rest) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的客户端 ID" }));
        };
        if !deps.oauth.revoke_client(&client_id) {
            return panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("客户端不存在: {client_id}") }),
            );
        }
        deps.logs
            .warn("panel.oauth_client_revoked", &[("client_id", json!(client_id))]);
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "clientId": client_id,
                "revoked": true,
                "clients": deps.oauth.list_authorized_clients(),
            }),
        );
    }

    if method == Method::POST && pathname == "/api/oauth/prune" {
        if let Err(r) = check_unsafe_origin(&headers, deps.panel_port) {
            return r;
        }
        let pruned = deps.oauth.prune_inactive_clients();
        deps.logs
            .info("panel.oauth_clients_pruned", &[("pruned", json!(pruned))]);
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "pruned": pruned,
                "clients": deps.oauth.list_authorized_clients(),
            }),
        );
    }

    // 9. 自定义外部公网入口（/api/public-url）
    if method == Method::GET && pathname == "/api/public-url" {
        let cfg = deps.config.read().await;
        return panel_json(
            StatusCode::OK,
            &json!({ "publicUrl": cfg.public_url.clone().unwrap_or_default() }),
        );
    }

    if method == Method::POST && pathname == "/api/public-url" {
        let body_map = match parse_write_json(&headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let raw_opt: Option<&str> = match body_map.get("publicUrl") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "publicUrl 必须是字符串" }),
                );
            }
        };
        let normalized = match normalize_public_url(raw_opt) {
            Ok(v) => v,
            Err(e) => return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        };
        let out_str = normalized.clone().unwrap_or_default();
        {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            cfg.public_url = normalized.clone();
            if let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
        }
        deps.logs.info(
            "panel.public_url",
            &[("configured", json!(normalized.is_some()))],
        );
        return panel_json(StatusCode::OK, &json!({ "ok": true, "publicUrl": out_str }));
    }

    // 10. 工作目标（Targets）与临时外部授权目录（Allowed Paths）
    if method == Method::GET && pathname == "/api/targets" {
        let cfg = deps.config.read().await;
        let targets: Vec<TargetConfig> = cfg.targets.values().cloned().collect();
        return panel_json(
            StatusCode::OK,
            &json!({
                "targets": targets,
                "allowedPaths": cfg.allowed_paths,
                "defaultRoot": cfg.root,
                "requireTargetBinding": cfg.require_target_binding.unwrap_or(false),
            }),
        );
    }

    if method == Method::POST && pathname == "/api/targets" {
        let body_map = match parse_write_json(&headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let id = body_map
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if let Err(e) = validate_target_id(id) {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e }));
        }
        let raw_path = body_map
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if raw_path.is_empty() {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "工作目标目录 path 不能为空" }),
            );
        }
        let node_id = match body_map.get("nodeId") {
            None | Some(Value::Null) => "local".to_string(),
            Some(Value::String(s)) => {
                let t = s.trim();
                if t.is_empty() {
                    "local".to_string()
                } else {
                    t.to_string()
                }
            }
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "nodeId 必须是字符串" }),
                );
            }
        };
        let label = match body_map.get("label") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                let t = s.trim();
                if t.is_empty() {
                    None
                } else {
                    Some(t.to_string())
                }
            }
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "label 必须是字符串或 null" }),
                );
            }
        };

        let resolved_path = if node_id == "local" {
            let p = Path::new(raw_path);
            if !p.is_absolute() {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("本机工作目标需要绝对路径，收到: {raw_path}") }),
                );
            }
            if !p.is_dir() {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("本机目录不存在或不是文件夹: {raw_path}") }),
                );
            }
            raw_path.replace('\\', "/")
        } else {
            // 远端设备节点路径：主控校验 nodeId 已注册即可，不强制本机磁盘存在（兼容跨 Windows / macOS / Linux）
            let exists = deps.config.read().await.nodes.contains_key(&node_id);
            if !exists {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("未注册的设备节点 ID: {node_id}（请先在「设备节点」页接入该设备）") }),
                );
            }
            raw_path.replace('\\', "/")
        };

        let target = TargetConfig {
            id: id.to_string(),
            node_id,
            path: resolved_path,
            label,
        };

        let (targets, default_root, req_bind) = {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            cfg.targets.insert(target.id.clone(), target.clone());
            if let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            (
                cfg.targets.values().cloned().collect::<Vec<_>>(),
                cfg.root.clone(),
                cfg.require_target_binding.unwrap_or(false),
            )
        };
        deps.sessions.notify_tools_list_changed();
        return panel_json(
            StatusCode::OK,
            &json!({
                "target": target,
                "targets": targets,
                "defaultRoot": default_root,
                "requireTargetBinding": req_bind,
            }),
        );
    }

    if method == Method::POST && pathname == "/api/targets/policy" {
        let body_map = match parse_write_json(&headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(req_bind) = body_map.get("requireTargetBinding").and_then(Value::as_bool) else {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "requireTargetBinding 必须是布尔值" }),
            );
        };
        let (targets, default_root) = {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            cfg.require_target_binding = Some(req_bind);
            if let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            (
                cfg.targets.values().cloned().collect::<Vec<_>>(),
                cfg.root.clone(),
            )
        };
        deps.logs
            .info("panel.targets_policy", &[("requireTargetBinding", json!(req_bind))]);
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "requireTargetBinding": req_bind,
                "defaultRoot": default_root,
                "targets": targets,
            }),
        );
    }

    if method == Method::DELETE && let Some(rest) = pathname.strip_prefix("/api/targets/") {
        if let Err(r) = check_unsafe_origin(&headers, deps.panel_port) {
            return r;
        }
        let Some(id) = decode_path_segment(rest) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的目标 ID" }));
        };
        let (removed, targets, default_root, req_bind) = {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            let existed = cfg.targets.remove(&id).is_some();
            if existed && let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            (
                existed,
                cfg.targets.values().cloned().collect::<Vec<_>>(),
                cfg.root.clone(),
                cfg.require_target_binding.unwrap_or(false),
            )
        };
        if !removed {
            return panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("目标不存在: {id}") }),
            );
        }
        for s in deps.sessions.list_sessions() {
            if s.target_id.as_deref() == Some(id.as_str()) {
                let _ = deps.sessions.set_session_target(&s.session_id, None);
            }
        }
        deps.sessions.notify_tools_list_changed();
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "removed": true,
                "id": id,
                "targets": targets,
                "defaultRoot": default_root,
                "requireTargetBinding": req_bind,
            }),
        );
    }

    if method == Method::GET && pathname == "/api/allowed-paths" {
        let cfg = deps.config.read().await;
        return panel_json(StatusCode::OK, &json!({ "allowedPaths": cfg.allowed_paths }));
    }

    if method == Method::POST && pathname == "/api/allowed-paths" {
        let body_map = match parse_write_json(&headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let raw_path = body_map
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if raw_path.is_empty() {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "授权目录 path 不能为空" }),
            );
        }
        let p = Path::new(raw_path);
        if !p.is_absolute() {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": format!("外部授权目录必须是绝对路径: {raw_path}") }),
            );
        }
        if !p.is_dir() {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": format!("目录不存在或不是文件夹: {raw_path}") }),
            );
        }
        let readonly = body_map
            .get("readonly")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let label = body_map
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let norm_path = raw_path.replace('\\', "/");
        let target_key = path_cmp_key(&norm_path);

        let allowed_paths = {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            cfg.allowed_paths
                .retain(|item| path_cmp_key(&item.path) != target_key);
            cfg.allowed_paths.push(PathGrant {
                path: norm_path,
                readonly,
                label,
            });
            if let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            cfg.allowed_paths.clone()
        };
        deps.logs
            .info("panel.allowed_path_add", &[("readonly", json!(readonly))]);
        return panel_json(
            StatusCode::OK,
            &json!({ "ok": true, "allowedPaths": allowed_paths }),
        );
    }

    if method == Method::POST && pathname == "/api/allowed-paths/remove" {
        let body_map = match parse_write_json(&headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let raw_path = body_map
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if raw_path.is_empty() {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "请提供要移除的目录 path" }),
            );
        }
        let target_key = path_cmp_key(raw_path);
        let (removed, allowed_paths) = {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            let before = cfg.allowed_paths.len();
            cfg.allowed_paths
                .retain(|item| path_cmp_key(&item.path) != target_key);
            let changed = cfg.allowed_paths.len() != before;
            if changed && let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            (changed, cfg.allowed_paths.clone())
        };
        if !removed {
            return panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("未找到授权目录: {raw_path}") }),
            );
        }
        deps.logs.info("panel.allowed_path_remove", &[]);
        return panel_json(
            StatusCode::OK,
            &json!({ "ok": true, "allowedPaths": allowed_paths }),
        );
    }

    // 11. 会话管理（/api/sessions）
    if method == Method::GET && pathname == "/api/sessions" {
        return panel_json(
            StatusCode::OK,
            &json!({ "sessions": deps.sessions.list_sessions() }),
        );
    }

    if method == Method::POST && pathname == "/api/sessions/prune" {
        if let Err(r) = check_unsafe_origin(&headers, deps.panel_port) {
            return r;
        }
        let pruned = deps.sessions.prune_inactive();
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "pruned": pruned,
                "sessions": deps.sessions.list_sessions(),
            }),
        );
    }

    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/sessions/")
        && let Some(raw_sid) = rest.strip_suffix("/target")
    {
        let Some(session_id) = decode_path_segment(raw_sid) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的会话 ID" }));
        };
        let body_map = match parse_write_json(&headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let target_id: Option<String> = match body_map.get("targetId") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                let t = s.trim();
                if t.is_empty() {
                    None
                } else {
                    Some(t.to_string())
                }
            }
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "targetId 必须是字符串或 null" }),
                );
            }
        };
        if let Some(ref tid) = target_id
            && !deps.config.read().await.targets.contains_key(tid)
        {
            return panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("目标不存在: {tid}") }),
            );
        }
        if !deps
            .sessions
            .set_session_target(&session_id, target_id.clone())
        {
            return panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("会话不存在: {session_id}") }),
            );
        }
        let sid_short: String = session_id.chars().take(8).collect();
        deps.logs.info(
            "panel.session_target",
            &[
                ("sid", json!(sid_short)),
                ("targetId", json!(target_id.as_deref().unwrap_or("default"))),
            ],
        );
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "sessionId": session_id,
                "targetId": target_id,
                "sessions": deps.sessions.list_sessions(),
            }),
        );
    }

    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/sessions/")
        && let Some(raw_sid) = rest.strip_suffix("/meta")
    {
        let Some(session_id) = decode_path_segment(raw_sid) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的会话 ID" }));
        };
        let body_map = match parse_write_json(&headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };

        let parse_opt_field = |key: &str| -> Result<Option<Option<String>>, Response> {
            match body_map.get(key) {
                None => Ok(None),
                Some(Value::Null) => Ok(Some(None)),
                Some(Value::String(s)) => Ok(Some(Some(s.clone()))),
                Some(_) => Err(panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("{key} 必须是字符串或 null") }),
                )),
            }
        };

        let web_url = match parse_opt_field("webUrl") {
            Ok(v) => v,
            Err(r) => return r,
        };
        let web_chat_id = match parse_opt_field("webChatId") {
            Ok(v) => v,
            Err(r) => return r,
        };
        let web_provider = match parse_opt_field("webProvider") {
            Ok(v) => v,
            Err(r) => return r,
        };
        let web_title = match parse_opt_field("webTitle") {
            Ok(v) => v,
            Err(r) => return r,
        };
        let agent_role = match parse_opt_field("agentRole") {
            Ok(v) => v,
            Err(r) => return r,
        };
        let parent_session_id = match parse_opt_field("parentSessionId") {
            Ok(v) => v,
            Err(r) => return r,
        };
        let is_subagent = match body_map.get("isSubagent") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::Bool(b)) => Some(Some(*b)),
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "isSubagent 必须是布尔值或 null" }),
                );
            }
        };

        let clear = match body_map.get("clear") {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "clear 必须是布尔值" }),
                );
            }
        };

        if clear {
            match deps.sessions.set_session_meta(&session_id, None) {
                Ok(true) => {
                    let meta = deps.sessions.get_session_meta(&session_id).unwrap_or_default();
                    let sid_short: String = session_id.chars().take(8).collect();
                    deps.logs.info(
                        "panel.session_meta",
                        &[("sid", json!(sid_short)), ("action", json!("clear"))],
                    );
                    return panel_json(
                        StatusCode::OK,
                        &json!({
                            "ok": true,
                            "sessionId": session_id,
                            "meta": meta,
                            "sessions": deps.sessions.list_sessions(),
                        }),
                    );
                }
                Ok(false) => {
                    return panel_json(
                        StatusCode::NOT_FOUND,
                        &json!({ "error": format!("会话不存在: {session_id}") }),
                    );
                }
                Err(e) => return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
            }
        }

        let patch = WebSessionPatch {
            web_url,
            web_chat_id,
            web_provider,
            web_title,
            agent_role,
            is_subagent,
            parent_session_id,
        };
        // 先验证输入合法性，防止不存在会话时跳过格式检查
        if let Err(e) = merge_web_session_meta(&Default::default(), Some(&patch)) {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e }));
        }
        match deps.sessions.set_session_meta(&session_id, Some(&patch)) {
            Ok(true) => {
                let meta = deps.sessions.get_session_meta(&session_id).unwrap_or_default();
                let sid_short: String = session_id.chars().take(8).collect();
                deps.logs.info(
                    "panel.session_meta",
                    &[
                        ("sid", json!(sid_short)),
                        ("provider", json!(meta.web_provider.as_deref().unwrap_or("none"))),
                    ],
                );
                return panel_json(
                    StatusCode::OK,
                    &json!({
                        "ok": true,
                        "sessionId": session_id,
                        "meta": meta,
                        "sessions": deps.sessions.list_sessions(),
                    }),
                );
            }
            Ok(false) => {
                return panel_json(
                    StatusCode::NOT_FOUND,
                    &json!({ "error": format!("会话不存在: {session_id}") }),
                );
            }
            Err(e) => return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        }
    }

    if method == Method::DELETE && let Some(rest) = pathname.strip_prefix("/api/sessions/") {
        if let Err(r) = check_unsafe_origin(&headers, deps.panel_port) {
            return r;
        }
        let Some(session_id) = decode_path_segment(rest) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的会话 ID" }));
        };
        if !deps.sessions.terminate_session(&session_id) {
            return panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("会话不存在: {session_id}") }),
            );
        }
        let secrets = {
            let cfg = deps.config.read().await;
            collect_config_secrets(&cfg)
        };
        deps.tool_calls
            .abort_session(&session_id, "会话已由面板终止", &secrets);
        let sid_short: String = session_id.chars().take(8).collect();
        deps.logs
            .info("panel.session_terminated", &[("sid", json!(sid_short))]);
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "sessionId": session_id,
                "terminated": true,
                "sessions": deps.sessions.list_sessions(),
            }),
        );
    }

    // 12. 上游 MCP 聚合管理（/api/upstreams*）
    if pathname == "/api/upstreams" || pathname.starts_with("/api/upstreams/") {
        return handle_upstreams_route(&deps, method, &pathname, &headers, body).await;
    }

    // 13. 多节点设备管理与远程目录树浏览（/api/nodes*）
    if pathname == "/api/nodes" || pathname.starts_with("/api/nodes/") {
        return handle_nodes_route(&deps, method, &pathname, &headers, body).await;
    }

    // 13b. 跨节点后台进程概览、实时增量输出与进程树终止（/api/jobs*）
    if pathname == "/api/jobs" || pathname.starts_with("/api/jobs/") {
        return handle_jobs_route(&deps, method, &pathname, query.as_deref(), &headers, body).await;
    }

    // 14. 进程优雅关停（/api/shutdown — 立即 200 返回以支持托盘 <800ms 热切换）
    if method == Method::POST && pathname == "/api/shutdown" {
        let body_map = match parse_write_json(&headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let include_tunnel = match body_map.get("includeTunnel") {
            None => true,
            Some(Value::Bool(b)) => *b,
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "includeTunnel 必须是布尔值" }),
                );
            }
        };
        deps.logs
            .info("panel.shutdown", &[("includeTunnel", json!(include_tunnel))]);
        deps.service_ctrl.trigger_shutdown(include_tunnel);
        return panel_json(
            StatusCode::OK,
            &json!({ "ok": true, "includeTunnel": include_tunnel }),
        );
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个接口: {pathname}") }),
    )
}

async fn handle_upstreams_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    if method == Method::GET && pathname == "/api/upstreams" {
        let cfg = deps.config.read().await;
        let snap = deps.upstreams.snapshot(&cfg);
        return panel_json(
            StatusCode::OK,
            &serde_json::to_value(snap).unwrap_or_else(|_| json!({})),
        );
    }

    if method == Method::POST && (pathname == "/api/upstreams/create" || pathname == "/api/upstreams/update") {
        let is_create = pathname.ends_with("/create");
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let id = body_map
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if let Err(e) = validate_upstream_id(id) {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e }));
        }

        let cfg_clone = {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            if is_create && cfg.upstreams.contains_key(id) {
                return panel_json(
                    StatusCode::CONFLICT,
                    &json!({ "error": format!("上游 MCP ID \"{id}\" 已存在") }),
                );
            }
            if !is_create && !cfg.upstreams.contains_key(id) {
                return panel_json(
                    StatusCode::NOT_FOUND,
                    &json!({ "error": format!("上游 MCP \"{id}\" 不存在") }),
                );
            }

            let existing = cfg.upstreams.get(id).cloned();
            let url_str = match body_map.get("url") {
                Some(Value::String(u)) => {
                    let t = u.trim();
                    if t.is_empty() {
                        return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "url 不能为空" }));
                    }
                    match url::Url::parse(t) {
                        Ok(p) if p.scheme() == "http" || p.scheme() == "https" => t.to_string(),
                        _ => {
                            return panel_json(
                                StatusCode::BAD_REQUEST,
                                &json!({ "error": "上游 MCP url 必须是合法的 http:// 或 https:// 地址" }),
                            );
                        }
                    }
                }
                None if !is_create => existing.as_ref().map(|e| e.url.clone()).unwrap_or_default(),
                _ => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": "必须提供合法的 url 字符串" }),
                    );
                }
            };

            let enabled = body_map
                .get("enabled")
                .and_then(Value::as_bool)
                .or_else(|| existing.as_ref().map(|e| e.enabled))
                .unwrap_or(true);

            let transport = match body_map.get("transport") {
                None => existing
                    .as_ref()
                    .map(|e| e.transport)
                    .unwrap_or(UpstreamTransport::StreamableHttp),
                Some(Value::String(s)) if s.trim() == "streamable-http" => {
                    UpstreamTransport::StreamableHttp
                }
                Some(Value::String(s)) if s.trim() == "sse" => UpstreamTransport::Sse,
                _ => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": "transport 只支持 streamable-http 或 sse" }),
                    );
                }
            };

            let mut merged_headers: BTreeMap<String, String> = existing
                .as_ref()
                .and_then(|e| e.headers.clone())
                .unwrap_or_default();
            if let Some(hdr_val) = body_map.get("headers") {
                match hdr_val {
                    Value::Null => merged_headers.clear(),
                    Value::Object(obj) => {
                        for (hk, hv) in obj {
                            let k_trim = hk.trim();
                            if k_trim.is_empty() {
                                continue;
                            }
                            match hv {
                                Value::Null => {
                                    merged_headers.remove(k_trim);
                                }
                                Value::String(sv) => {
                                    if sv.trim().is_empty() {
                                        merged_headers.remove(k_trim);
                                    } else {
                                        merged_headers.insert(k_trim.to_string(), sv.clone());
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {
                        return panel_json(
                            StatusCode::BAD_REQUEST,
                            &json!({ "error": "headers 必须是对象或 null" }),
                        );
                    }
                }
            }

            let timeout_ms = match body_map.get("timeoutMs") {
                None => existing.as_ref().and_then(|e| e.timeout_ms),
                Some(Value::Null) => None,
                Some(v) => match v.as_u64() {
                    Some(n) if n >= 500 => Some(n),
                    _ => {
                        return panel_json(
                            StatusCode::BAD_REQUEST,
                            &json!({ "error": "timeoutMs 必须是 >= 500 的正整数或 null" }),
                        );
                    }
                },
            };

            let parse_opt_str = |key: &str, prev: Option<String>| -> Result<Option<String>, Response> {
                match body_map.get(key) {
                    None => Ok(prev),
                    Some(Value::Null) => Ok(None),
                    Some(Value::String(s)) => {
                        let t = s.trim();
                        Ok(if t.is_empty() { None } else { Some(t.to_string()) })
                    }
                    _ => Err(panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": format!("{key} 必须是字符串或 null") }),
                    )),
                }
            };

            let prefix = match parse_opt_str("prefix", existing.as_ref().and_then(|e| e.prefix.clone())) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let description_hint = match parse_opt_str(
                "descriptionHint",
                existing.as_ref().and_then(|e| e.description_hint.clone()),
            ) {
                Ok(v) => v,
                Err(r) => return r,
            };

            let parse_str_list = |key: &str, prev: Option<Vec<String>>| -> Result<Option<Vec<String>>, Response> {
                match body_map.get(key) {
                    None => Ok(prev),
                    Some(Value::Null) => Ok(None),
                    Some(Value::Array(arr)) => {
                        let mut list = Vec::new();
                        for item in arr {
                            let Some(s) = item.as_str() else {
                                return Err(panel_json(
                                    StatusCode::BAD_REQUEST,
                                    &json!({ "error": format!("{key} 数组元素必须是字符串") }),
                                ));
                            };
                            let t = s.trim();
                            if !t.is_empty() {
                                list.push(t.to_string());
                            }
                        }
                        Ok(if list.is_empty() { None } else { Some(list) })
                    }
                    _ => Err(panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": format!("{key} 必须是字符串数组或 null") }),
                    )),
                }
            };

            let allow = match parse_str_list("allow", existing.as_ref().and_then(|e| e.allow.clone())) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let deny = match parse_str_list("deny", existing.as_ref().and_then(|e| e.deny.clone())) {
                Ok(v) => v,
                Err(r) => return r,
            };

            let next_up = UpstreamConfig {
                url: url_str,
                enabled,
                transport,
                headers: if merged_headers.is_empty() {
                    None
                } else {
                    Some(merged_headers)
                },
                timeout_ms,
                prefix,
                description_hint,
                allow,
                deny,
            };
            cfg.upstreams.insert(id.to_string(), next_up);
            if let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            let secrets = collect_config_secrets(&cfg);
            deps.logs.update_config(cfg.log_level, secrets);
            cfg.clone()
        };

        if deps.upstreams.refresh_tools(&cfg_clone, Some(id)).await {
            deps.sessions.notify_tools_list_changed();
        }
        let snap = deps.upstreams.snapshot(&cfg_clone);
        return panel_json(
            StatusCode::OK,
            &serde_json::to_value(snap).unwrap_or_else(|_| json!({})),
        );
    }

    if method == Method::POST && pathname == "/api/upstreams/delete" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let id = body_map
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if id.is_empty() {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "id 不能为空" }));
        }
        let cfg_clone = {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            if cfg.upstreams.remove(id).is_none() {
                return panel_json(
                    StatusCode::NOT_FOUND,
                    &json!({ "error": format!("上游 MCP \"{id}\" 不存在") }),
                );
            }
            if let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            cfg.clone()
        };
        if deps.upstreams.refresh_tools(&cfg_clone, None).await {
            deps.sessions.notify_tools_list_changed();
        }
        let snap = deps.upstreams.snapshot(&cfg_clone);
        return panel_json(
            StatusCode::OK,
            &serde_json::to_value(snap).unwrap_or_else(|_| json!({})),
        );
    }

    if method == Method::POST && pathname == "/api/upstreams/toggle" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let id = body_map
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let Some(enabled) = body_map.get("enabled").and_then(Value::as_bool) else {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "enabled 必须是布尔值" }),
            );
        };
        let cfg_clone = {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            let Some(up) = cfg.upstreams.get_mut(id) else {
                return panel_json(
                    StatusCode::NOT_FOUND,
                    &json!({ "error": format!("上游 MCP \"{id}\" 不存在") }),
                );
            };
            up.enabled = enabled;
            if let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            cfg.clone()
        };
        if deps.upstreams.refresh_tools(&cfg_clone, Some(id)).await {
            deps.sessions.notify_tools_list_changed();
        }
        let snap = deps.upstreams.snapshot(&cfg_clone);
        return panel_json(
            StatusCode::OK,
            &serde_json::to_value(snap).unwrap_or_else(|_| json!({})),
        );
    }

    if method == Method::POST && pathname == "/api/upstreams/refresh" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let only_id = match body_map.get("id") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                let t = s.trim();
                if t.is_empty() {
                    None
                } else {
                    Some(t.to_string())
                }
            }
            Some(_) => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "id 必须是字符串" }),
                );
            }
        };
        let cfg_clone = deps.config.read().await.clone();
        if let Some(ref oid) = only_id
            && !cfg_clone.upstreams.contains_key(oid)
        {
            return panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("上游 MCP \"{oid}\" 不存在") }),
            );
        }
        if deps
            .upstreams
            .refresh_tools(&cfg_clone, only_id.as_deref())
            .await
        {
            deps.sessions.notify_tools_list_changed();
        }
        let snap = deps.upstreams.snapshot(&cfg_clone);
        return panel_json(
            StatusCode::OK,
            &serde_json::to_value(snap).unwrap_or_else(|_| json!({})),
        );
    }

    if method == Method::POST && pathname == "/api/upstreams/media-limits" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(max_image_mb) = body_map.get("maxImageMb").and_then(Value::as_u64) else {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "maxImageMb 必须是正整数（1-40）" }),
            );
        };
        let Some(max_total_mb) = body_map.get("maxTotalMb").and_then(Value::as_u64) else {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "maxTotalMb 必须是正整数（1-512）" }),
            );
        };
        if !(1..=40).contains(&max_image_mb) || !(1..=512).contains(&max_total_mb) || max_total_mb < max_image_mb {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "媒体缓存上限超出范围（maxImageMb 1..40，maxTotalMb >= maxImageMb 且 <= 512）" }),
            );
        }
        let max_text_kb = match body_map.get("maxTextKb") {
            None | Some(Value::Null) => Some(64),
            Some(v) => match v.as_u64() {
                Some(kb) if (4..=1024).contains(&kb) => Some(kb),
                _ => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": "maxTextKb 必须在 4..1024 之间" }),
                    );
                }
            },
        };
        let next_media = UpstreamMediaConfig {
            max_image_mb,
            max_total_mb,
            max_text_kb,
        };
        deps.media_store.update_limits(
            next_media.resolved_max_image_bytes(),
            next_media.resolved_max_total_bytes(),
        );
        let cfg_clone = {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            cfg.upstream_media = Some(next_media);
            if let Err(e) = save_config_to_path(&deps.config_path, &cfg) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            cfg.clone()
        };
        let snap = deps.upstreams.snapshot(&cfg_clone);
        return panel_json(
            StatusCode::OK,
            &serde_json::to_value(snap).unwrap_or_else(|_| json!({})),
        );
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个接口: {pathname}") }),
    )
}

async fn handle_nodes_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    // 1) GET /api/nodes -> { nodes, knocks, hubUrl, lanUrls }
    if method == Method::GET && pathname == "/api/nodes" {
        let (nodes, knocks) = deps.node_hub.list_nodes_and_knocks().await;
        let hub_url = deps.effective_hub_base_url().await;
        let lan_urls = detect_lan_ipv4_urls(deps.service_ctrl.mcp_port());
        return panel_json(
            StatusCode::OK,
            &json!({
                "nodes": nodes,
                "knocks": knocks,
                "hubUrl": hub_url,
                "lanUrls": lan_urls,
            }),
        );
    }

    // 2) POST /api/nodes/pair-code -> PairCodeView
    if method == Method::POST && pathname == "/api/nodes/pair-code" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let preset_label = body_map
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let hub_url = body_map
            .get("hubUrl")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or(deps.effective_hub_base_url().await);
        let pair_view = deps.node_hub.issue_pair_code(&hub_url, preset_label);
        return panel_json(
            StatusCode::OK,
            &serde_json::to_value(pair_view).unwrap_or_else(|_| json!({})),
        );
    }

    // 3) POST /api/nodes/knocks/:id/approve
    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/nodes/knocks/")
        && let Some(raw_id) = rest.strip_suffix("/approve")
    {
        let _body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(knock_id) = decode_path_segment(raw_id) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的敲门请求 ID" }));
        };
        let hub_url = deps.effective_hub_base_url().await;
        return match deps.node_hub.approve_knock(&knock_id, &hub_url).await {
            Ok(node) => panel_json(
                StatusCode::OK,
                &json!({
                    "ok": true,
                    "node": {
                        "id": node.id,
                        "label": node.label,
                        "restricted": node.restricted,
                        "grants": node.grants,
                    }
                }),
            ),
            Err(e) => panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        };
    }

    // 4) POST /api/nodes/knocks/:id/reject
    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/nodes/knocks/")
        && let Some(raw_id) = rest.strip_suffix("/reject")
    {
        let _body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(knock_id) = decode_path_segment(raw_id) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的敲门请求 ID" }));
        };
        return match deps.node_hub.reject_knock(&knock_id) {
            Ok(()) => panel_json(StatusCode::OK, &json!({ "ok": true })),
            Err(e) => panel_json(StatusCode::NOT_FOUND, &json!({ "error": e })),
        };
    }

    // 5) POST /api/nodes/:id/update
    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/nodes/")
        && let Some(raw_id) = rest.strip_suffix("/update")
    {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(node_id) = decode_path_segment(raw_id) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的节点 ID" }));
        };
        let label = body_map
            .get("label")
            .and_then(Value::as_str)
            .map(String::from);
        let restricted = body_map.get("restricted").and_then(Value::as_bool);
        let grants: Option<Vec<PathGrant>> = match body_map.get("grants") {
            None => None,
            Some(v) => match serde_json::from_value::<Vec<PathGrant>>(v.clone()) {
                Ok(mut list) => {
                    for g in &mut list {
                        let mut p = g.path.trim().replace('\\', "/");
                        if p.len() == 2 && p.as_bytes()[0].is_ascii_alphabetic() && p.ends_with(':') {
                            p.push('/');
                        }
                        let b = p.as_bytes();
                        let is_abs = p.starts_with('/')
                            || p.starts_with("//")
                            || (b.len() >= 3
                                && b[0].is_ascii_alphabetic()
                                && b[1] == b':'
                                && b[2] == b'/');
                        if !is_abs {
                            return panel_json(
                                StatusCode::BAD_REQUEST,
                                &json!({
                                    "error": format!(
                                        "节点白名单路径必须是绝对路径（如 D:/Projects 或 /Users/name/work），收到 {:?}",
                                        g.path
                                    )
                                }),
                            );
                        }
                        g.path = p;
                    }
                    Some(list)
                }
                Err(e) => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": format!("grants 格式非法: {e}") }),
                    );
                }
            },
        };
        return match deps
            .node_hub
            .update_node_settings(&node_id, label, restricted, grants)
            .await
        {
            Ok(updated) => panel_json(
                StatusCode::OK,
                &json!({
                    "ok": true,
                    "node": {
                        "id": updated.id,
                        "label": updated.label,
                        "restricted": updated.restricted,
                        "grants": updated.grants,
                    }
                }),
            ),
            Err(e) => panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        };
    }

    // 6) POST /api/nodes/:id/browse -> 远程或本机目录树浏览
    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/nodes/")
        && let Some(raw_id) = rest.strip_suffix("/browse")
    {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(node_id) = decode_path_segment(raw_id) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的节点 ID" }));
        };
        let path_opt = body_map
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let bypass_grants = body_map
            .get("bypassGrants")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        return match deps.router.browse_dir(&node_id, path_opt, bypass_grants).await {
            Ok(resp) => panel_json(StatusCode::OK, &resp),
            Err(e) => panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        };
    }

    // 7) DELETE /api/nodes/:id
    if method == Method::DELETE && let Some(rest) = pathname.strip_prefix("/api/nodes/") {
        if let Err(r) = check_unsafe_origin(headers, deps.panel_port) {
            return r;
        }
        let Some(node_id) = decode_path_segment(rest) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的节点 ID" }));
        };
        return match deps.node_hub.remove_node(&node_id).await {
            Ok(true) => {
                // 同步清理引用了已删除节点的目标？不主动静默删用户项目，只通知列表刷新
                let _ = deps.targets_list_vec().await;
                panel_json(
                    StatusCode::OK,
                    &json!({ "ok": true, "removed": true, "id": node_id }),
                )
            }
            Ok(false) => panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("设备节点不存在: {node_id}") }),
            ),
            Err(e) => panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        };
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个多节点接口: {pathname}") }),
    )
}

async fn handle_jobs_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    let params = parse_query_params(query);

    // 1) GET /api/jobs -> 并发汇聚本机与全部在线远端节点的运行中及近期已完成后台进程
    if method == Method::GET && pathname == "/api/jobs" {
        let include_archives = matches!(
            get_query_param(&params, "includeArchives").map(str::trim),
            Some("1" | "true" | "yes")
        );
        let (targets_map, secrets) = {
            let cfg = deps.config.read().await;
            (cfg.targets.clone(), collect_config_secrets(&cfg))
        };
        let (remote_nodes, _) = deps.node_hub.list_nodes_and_knocks().await;
        let mut nodes_to_query: Vec<(String, String)> =
            vec![("local".to_string(), "本机主控".to_string())];
        for n in remote_nodes {
            if n.online {
                let label = if n.label.trim().is_empty() {
                    n.id.clone()
                } else {
                    n.label
                };
                nodes_to_query.push((n.id, label));
            }
        }

        let router = Arc::clone(&deps.router);
        let tasks = nodes_to_query.into_iter().map(|(node_id, node_label)| {
            let r = Arc::clone(&router);
            async move {
                let res = r
                    .exec(
                        &node_id,
                        json!({ "op": "job_output" }),
                        Duration::from_secs(4),
                    )
                    .await;
                (node_id, node_label, res)
            }
        });

        let results = futures_util::future::join_all(tasks).await;
        let mut merged: Vec<(bool, u64, String, Value)> = Vec::new();

        for (node_id, node_label, res) in results {
            let Ok(resp) = res else {
                continue;
            };
            if resp.get("ok").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            let Some(jobs_arr) = resp.get("jobs").and_then(Value::as_array) else {
                continue;
            };
            for item in jobs_arr {
                let origin = item
                    .get("origin")
                    .and_then(Value::as_str)
                    .unwrap_or("job_start");
                if !include_archives && origin == "output_archive" {
                    continue;
                }
                let raw_jid = item.get("job_id").and_then(Value::as_str).unwrap_or("");
                if raw_jid.is_empty() {
                    continue;
                }
                let qualified_jid = qualify_job_id(&node_id, raw_jid);
                let status = item
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("exited");
                let is_running = status == "running";
                let pid = item.get("pid").and_then(Value::as_u64);
                let exit_code = item.get("exit_code").and_then(Value::as_i64);
                let terminated_reason = item
                    .get("terminated_reason")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let elapsed_ms = item.get("elapsed_ms").and_then(Value::as_u64).unwrap_or(0);
                let started_at_ms = item.get("started_at_ms").and_then(Value::as_u64).unwrap_or(0);
                let total_bytes = item.get("total_bytes").and_then(Value::as_u64).unwrap_or(0);
                let raw_cmd = item
                    .get("command_summary")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let command_summary = redact_with_secrets(raw_cmd, &secrets);
                let cwd = item
                    .get("cwd")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.replace('\\', "/"));
                let scope = item
                    .get("scope")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let session_id = item
                    .get("session_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let (target_id, target_label) = match scope.and_then(|sc| targets_map.get(sc)) {
                    Some(t) => (Some(t.id.clone()), t.label.clone()),
                    None => (None, None),
                };

                merged.push((
                    is_running,
                    started_at_ms,
                    qualified_jid.clone(),
                    json!({
                        "jobId": qualified_jid,
                        "nodeId": node_id,
                        "nodeLabel": node_label,
                        "pid": pid,
                        "origin": origin,
                        "status": status,
                        "exitCode": exit_code,
                        "terminatedReason": terminated_reason,
                        "startedAtMs": started_at_ms,
                        "elapsedMs": elapsed_ms,
                        "totalBytes": total_bytes,
                        "commandSummary": command_summary,
                        "cwd": cwd,
                        "scope": scope,
                        "targetId": target_id,
                        "targetLabel": target_label,
                        "sessionId": session_id,
                    }),
                ));
            }
        }

        // 运行中排最前，其次按启动时间戳倒序（最新在前）
        merged.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| b.2.cmp(&a.2))
        });
        let running_count = merged.iter().filter(|(r, _, _, _)| *r).count();
        let jobs_out: Vec<Value> = merged.into_iter().map(|(_, _, _, v)| v).collect();

        return panel_json(
            StatusCode::OK,
            &json!({
                "runningCount": running_count,
                "jobs": jobs_out,
            }),
        );
    }

    // 2) GET /api/jobs/:id/output?offset=0&maxBytes=65536 -> 控制车道零阻塞增量日志拉取
    if method == Method::GET
        && let Some(rest) = pathname.strip_prefix("/api/jobs/")
        && let Some(raw_id) = rest.strip_suffix("/output")
    {
        let Some(job_id) = decode_path_segment(raw_id) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的任务 ID" }));
        };
        let (routed_node, inner_job_id) = split_namespaced_job_id(&job_id, "local");
        if inner_job_id.is_empty() {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "任务 ID 格式无效" }));
        }
        let offset = match get_query_param(&params, "offset")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None => 0u64,
            Some(raw) => match raw.parse::<u64>() {
                Ok(n) => n,
                Err(_) => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": format!("offset 必须是非负整数，收到：{raw}") }),
                    );
                }
            },
        };
        let max_bytes = match get_query_param(&params, "maxBytes")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None => 65_536u64,
            Some(raw) => match raw.parse::<u64>() {
                Ok(n) => n.clamp(1_024, 262_144),
                Err(_) => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": format!("maxBytes 必须是正整数，收到：{raw}") }),
                    );
                }
            },
        };

        let secrets = {
            let cfg = deps.config.read().await;
            collect_config_secrets(&cfg)
        };

        let resp = match deps
            .router
            .exec(
                routed_node,
                json!({
                    "op": "job_output",
                    "job_id": inner_job_id,
                    "offset": offset,
                    "wait_ms": 0,
                    "max_output_bytes": max_bytes,
                }),
                Duration::from_secs(6),
            )
            .await
        {
            Ok(v) => v,
            Err(e) => {
                let safe = sanitize_single_line(&e, 240, &secrets);
                return panel_json(StatusCode::BAD_GATEWAY, &json!({ "error": safe }));
            }
        };

        if resp.get("ok").and_then(Value::as_bool) != Some(true) {
            let err_raw = resp
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("读取后台任务输出失败");
            let safe = sanitize_single_line(err_raw, 240, &secrets);
            let code = if err_raw.contains("不存在") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            return panel_json(code, &json!({ "error": safe }));
        }

        let qualified_jid = qualify_job_id(
            routed_node,
            resp.get("job_id")
                .and_then(Value::as_str)
                .unwrap_or(inner_job_id),
        );
        let raw_output = resp.get("output").and_then(Value::as_str).unwrap_or("");
        let safe_output = redact_with_secrets(raw_output, &secrets);
        let raw_cmd = resp
            .get("command_summary")
            .and_then(Value::as_str)
            .unwrap_or("");
        let safe_cmd = redact_with_secrets(raw_cmd, &secrets);

        return panel_json(
            StatusCode::OK,
            &json!({
                "jobId": qualified_jid,
                "nodeId": routed_node,
                "pid": resp.get("pid").and_then(Value::as_u64),
                "origin": resp.get("origin").and_then(Value::as_str).unwrap_or("job_start"),
                "commandSummary": safe_cmd,
                "cwd": resp.get("cwd").and_then(Value::as_str).map(|s| s.replace('\\', "/")),
                "scope": resp.get("scope").and_then(Value::as_str),
                "sessionId": resp.get("session_id").and_then(Value::as_str),
                "status": resp.get("status").and_then(Value::as_str).unwrap_or("exited"),
                "exitCode": resp.get("exit_code").and_then(Value::as_i64),
                "terminatedReason": resp.get("terminated_reason").and_then(Value::as_str),
                "startedAtMs": resp.get("started_at_ms").and_then(Value::as_u64).unwrap_or(0),
                "elapsedMs": resp.get("elapsed_ms").and_then(Value::as_u64).unwrap_or(0),
                "output": safe_output,
                "nextOffset": resp.get("next_offset").and_then(Value::as_u64).unwrap_or(offset),
                "totalBytes": resp.get("total_bytes").and_then(Value::as_u64).unwrap_or(0),
                "omittedBytes": resp.get("omitted_bytes").and_then(Value::as_u64).unwrap_or(0),
                "spillCapped": resp.get("spill_capped").and_then(Value::as_bool).unwrap_or(false),
            }),
        );
    }

    // 3) POST /api/jobs/:id/kill -> 终止单个后台进程及其整棵派生进程树
    if method == Method::POST
        && let Some(rest) = pathname.strip_prefix("/api/jobs/")
        && let Some(raw_id) = rest.strip_suffix("/kill")
    {
        let _body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(job_id) = decode_path_segment(raw_id) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "无效的任务 ID" }));
        };
        let (routed_node, inner_job_id) = split_namespaced_job_id(&job_id, "local");
        if inner_job_id.is_empty() {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": "任务 ID 格式无效" }));
        }

        let secrets = {
            let cfg = deps.config.read().await;
            collect_config_secrets(&cfg)
        };

        let resp = match deps
            .router
            .exec(
                routed_node,
                json!({
                    "op": "job_kill",
                    "job_id": inner_job_id,
                }),
                Duration::from_secs(10),
            )
            .await
        {
            Ok(v) => v,
            Err(e) => {
                let safe = sanitize_single_line(&e, 240, &secrets);
                return panel_json(StatusCode::BAD_GATEWAY, &json!({ "error": safe }));
            }
        };

        if resp.get("ok").and_then(Value::as_bool) != Some(true) {
            let err_raw = resp
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("终止后台任务失败");
            let safe = sanitize_single_line(err_raw, 240, &secrets);
            let code = if err_raw.contains("不存在") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            return panel_json(code, &json!({ "error": safe }));
        }

        let killed = resp.get("killed").and_then(Value::as_bool).unwrap_or(false);
        let qualified_jid = qualify_job_id(routed_node, inner_job_id);
        deps.logs.info(
            "panel.job_kill",
            &[
                ("jobId", json!(qualified_jid)),
                ("node", json!(routed_node)),
                ("killed", json!(killed)),
            ],
        );
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "jobId": qualified_jid,
                "nodeId": routed_node,
                "killed": killed,
                "status": resp.get("status").and_then(Value::as_str).unwrap_or("exited"),
                "exitCode": resp.get("exit_code").and_then(Value::as_i64),
                "terminatedReason": resp.get("terminated_reason").and_then(Value::as_str),
            }),
        );
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个后台进程接口: {pathname}") }),
    )
}
