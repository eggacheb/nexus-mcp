//! 本机面板 HTTP 服务（严格绑定 `127.0.0.1:{panelPort}`）。
//!
//! 嵌入单文件前端 `web/dist/index.html`，并提供全量 `/api/*`、高危命令授权 `/api/approvals*`、
//! 历史存储 `/api/history/*` 及多节点 `/api/nodes*` 接口，实施本机 Host 强校验、Origin/Sec-Fetch-Site 防跨站保护与防内嵌点击劫持头。

mod approvals_api;
mod browse_api;
mod guards;
mod history_api;
mod history_queries_api;
mod jobs_api;
mod nodes_api;
mod oauth_api;
mod service_tunnel_api;
mod sessions_api;
mod status_settings;
mod targets_api;
mod upstreams_api;

use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{RwLock, oneshot};

use crate::approvals::ApprovalBroker;
use crate::config::{
    AppConfig, TargetConfig, get_runtime_identity, supported_shells_for_platform,
};
use crate::history_db::HistoryDb;
use crate::ingress::IngressGuard;
use crate::log_store::{LogStore, read_last_hotswap};
use crate::media::MediaLinkStore;
use crate::node_hub::{NodeHub, detect_lan_ipv4_urls};
use crate::oauth::OAuthProvider;
use crate::router::ExecutorRouter;
use crate::sessions::SessionRegistry;
use crate::tool_calls::ToolCallStore;
use crate::tunnels::TunnelCoordinator;
use crate::upstreams::UpstreamManager;

use self::guards::{attach_anti_framing_headers, host_allowed, panel_json};

pub const PANEL_LISTEN_HOST: &str = "127.0.0.1";
const HTTP_PREFIX: &str = concat!("http:", "//");
const PANEL_HTML: &str = include_str!("../../../../web/dist/index.html");

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 由 `HubServer` 实现的主服务启停、配置重载、即时生命周期巡检与优雅退出回调接口。
pub trait PanelServiceControl: Send + Sync + 'static {
    fn is_mcp_running(&self) -> bool;
    fn mcp_port(&self) -> u16;
    fn mcp_local_url(&self) -> String;
    fn start_mcp(&self) -> BoxFuture<'_, Result<(), String>>;
    fn stop_mcp(&self) -> BoxFuture<'_, Result<(), String>>;
    fn reload_runtime_config(&self) -> BoxFuture<'_, Result<u16, String>>;
    fn run_lifecycle_sweep_now(
        &self,
        retention_days_override: Option<u32>,
    ) -> BoxFuture<'_, crate::LifecycleSweepOutcome>;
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
    pub history_db: Arc<HistoryDb>,
    pub approvals: Arc<ApprovalBroker>,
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

impl Drop for PanelHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            jh.abort();
        }
    }
}

fn push_secret_variants(out: &mut Vec<String>, raw: &str, min_len: usize) {
    let t = raw.trim();
    if t.len() < min_len {
        return;
    }
    let mut push_unique = |val: String| {
        if !val.is_empty() && !out.iter().any(|s| s == &val) {
            out.push(val);
        }
    };
    push_unique(t.to_string());
    let encoded: String = url::form_urlencoded::byte_serialize(t.as_bytes()).collect();
    if encoded != t {
        if t.contains(' ') {
            push_unique(encoded.replace('+', "%20"));
        }
        push_unique(encoded);
    }
}

pub fn collect_config_secrets(cfg: &AppConfig) -> Vec<String> {
    let mut out = Vec::new();
    push_secret_variants(&mut out, &cfg.token, 1);
    for up in cfg.upstreams.values() {
        if let Ok(parsed) = url::Url::parse(up.url.trim()) {
            if let Some(pw) = parsed.password() {
                push_secret_variants(&mut out, pw, 6);
            } else if !parsed.username().is_empty() {
                push_secret_variants(&mut out, parsed.username(), 6);
            }
            for (qk, qv) in parsed.query_pairs() {
                let ql = qk.to_ascii_lowercase();
                if ["key", "token", "secret", "auth", "pass", "cred"]
                    .iter()
                    .any(|w| ql.contains(w))
                {
                    push_secret_variants(&mut out, &qv, 6);
                }
            }
        }
        if let Some(ref hdrs) = up.headers {
            for (k, v) in hdrs {
                let trimmed = v.trim();
                let k_low = k.to_ascii_lowercase();
                if trimmed.len() >= 6
                    && ["auth", "token", "key", "secret", "cookie", "cred", "pass"]
                        .iter()
                        .any(|w| k_low.contains(w))
                {
                    push_secret_variants(&mut out, trimmed, 6);
                    for pfx in ["bearer ", "basic ", "token ", "apikey ", "api-key "] {
                        if trimmed.len() > pfx.len()
                            && trimmed[..pfx.len()].eq_ignore_ascii_case(pfx)
                        {
                            push_secret_variants(&mut out, &trimmed[pfx.len()..], 6);
                        }
                    }
                }
            }
        }
    }
    out
}

fn panel_html_response(head_only: bool) -> Response {
    let body = if head_only { Body::empty() } else { Body::from(PANEL_HTML) };
    let mut resp = Response::new(body);
    *resp.status_mut() = StatusCode::OK;
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    if let Ok(hv) = HeaderValue::from_str(&PANEL_HTML.len().to_string()) {
        h.insert(header::CONTENT_LENGTH, hv);
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, no-cache, must-revalidate"),
    );
    h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    h.insert(header::EXPIRES, HeaderValue::from_static("0"));
    attach_anti_framing_headers(h);
    resp
}

impl PanelDeps {
    pub(super) async fn effective_hub_base_url(&self) -> String {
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
            .unwrap_or_else(|| format!("{HTTP_PREFIX}{PANEL_LISTEN_HOST}:{mcp_port}"))
    }

    pub(super) async fn status_payload(&self) -> Value {
        let running = self.service_ctrl.is_mcp_running();
        let mcp_port = self.service_ctrl.mcp_port();
        let mcp_url = self.service_ctrl.mcp_local_url();
        let identity = get_runtime_identity();
        let pairing = self.oauth.pairing_status();
        let approval_digest = self.approvals.status_digest();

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
        let secrets = collect_config_secrets(&cfg);
        let mut last_hotswap = read_last_hotswap(&self.log_dir, &cfg.token);
        if let Some(ref mut hs) = last_hotswap
            && let Some(ref d) = hs.detail
        {
            hs.detail = Some(crate::log_store::redact_with_secrets(d, &secrets));
        }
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
            "pendingApprovalsCount": approval_digest.pending_count,
            "pendingApprovalLatestSeq": approval_digest.latest_seq,
            "pendingApprovalSummary": approval_digest
                .latest_summary
                .as_deref()
                .map(|s| crate::log_store::redact_with_secrets(s, &secrets)),
            "pendingApprovalRule": approval_digest.latest_rule,
        })
    }

    pub(super) async fn credentials_payload(&self) -> Value {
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
            format!("{HTTP_PREFIX}{PANEL_LISTEN_HOST}:{mcp_port}")
        } else {
            active_base
                .trim_end_matches("/mcp")
                .trim_end_matches('/')
                .to_string()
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

    pub(super) async fn settings_payload(&self) -> Value {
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
            "historyRetentionDays": cfg.effective_history_retention_days(),
            "logRetentionDays": cfg.effective_log_retention_days(),
            "autoArchiveIdleHours": cfg.effective_auto_archive_idle_hours(),
        })
    }

    pub(super) async fn targets_list_vec(&self) -> Vec<TargetConfig> {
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
    let panel_url = format!("{HTTP_PREFIX}{PANEL_LISTEN_HOST}:{actual_port}");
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

fn is_valid_spa_param_seg(seg: &str) -> bool {
    let Some(dec) = self::guards::decode_path_segment(seg) else {
        return false;
    };
    if seg.len() > 128 || dec == "." || dec == ".." || dec.contains('\\') {
        return false;
    }
    let has_ext = |s: &str| {
        let low = s.to_ascii_lowercase();
        [
            ".json", ".js", ".mjs", ".cjs", ".css", ".map", ".ico", ".png", ".svg", ".jpg",
            ".jpeg", ".webp", ".gif", ".woff", ".woff2", ".ttf", ".txt", ".xml", ".wasm", ".html",
            ".htm",
        ]
        .iter()
        .any(|ext| low.ends_with(ext))
    };
    !has_ext(seg) && !has_ext(&dec)
}

fn is_spa_html_route(pathname: &str) -> bool {
    if pathname == "/" || pathname == "/index.html" {
        return true;
    }
    if pathname == "/api" || pathname.starts_with("/api/") || pathname.contains("//") {
        return false;
    }
    let trimmed = pathname.strip_suffix('/').unwrap_or(pathname);
    let segs: Vec<&str> = trimmed.trim_start_matches('/').split('/').collect();
    match segs.as_slice() {
        ["jobs" | "dashboard" | "settings" | "new" | "workspaces" | "workspace" | "sessions" | "session" | "history"] => true,
        ["settings", "nodes" | "access" | "advanced"] => true,
        ["new" | "workspaces" | "workspace" | "sessions" | "session", id] => is_valid_spa_param_seg(id),
        ["sessions" | "session", sid, "tools" | "jobs" | "logs"] => is_valid_spa_param_seg(sid),
        ["history", "sessions" | "agents" | "tools" | "jobs"] => true,
        ["history", "sessions" | "session", sid] => is_valid_spa_param_seg(sid),
        ["history", "sessions" | "session", sid, "tools" | "jobs" | "logs"] => is_valid_spa_param_seg(sid),
        _ => false,
    }
}

async fn handle_panel_request(State(deps): State<Arc<PanelDeps>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let method = parts.method;
    let headers = parts.headers;
    let pathname = parts.uri.path().to_string();
    let query = parts.uri.query().map(String::from);

    if let Err(resp) = host_allowed(&headers, deps.panel_port) {
        return resp;
    }

    if crate::ingress::is_icon_path(&pathname)
        && let Some(mut icon_resp) = crate::ingress::handle_icon_request(&method, &pathname)
    {
        attach_anti_framing_headers(icon_resp.headers_mut());
        return icon_resp;
    }

    if (method == Method::GET || method == Method::HEAD) && is_spa_html_route(&pathname) {
        return panel_html_response(method == Method::HEAD);
    }

    if matches!(
        pathname.as_str(),
        "/api/status" | "/api/credentials" | "/api/hotswap" | "/api/logs"
            | "/api/tool-calls" | "/api/settings" | "/api/public-url"
    ) {
        return status_settings::handle_status_settings_route(
            &deps, method, &pathname, query.as_deref(), &headers, body,
        )
        .await;
    }

    if pathname == "/api/approvals" || pathname.starts_with("/api/approvals/") {
        return approvals_api::handle_approvals_route(&deps, method, &pathname, &headers, body)
            .await;
    }

    if pathname == "/api/history" || pathname.starts_with("/api/history/") {
        return history_api::handle_history_route(
            &deps, method, &pathname, query.as_deref(), &headers, body,
        )
        .await;
    }

    if matches!(pathname.as_str(), "/api/browse" | "/api/root") {
        return browse_api::handle_browse_route(&deps, method, &pathname, &headers, body).await;
    }

    if matches!(pathname.as_str(), "/api/service" | "/api/tunnel" | "/api/shutdown") {
        return service_tunnel_api::handle_service_tunnel_route(
            &deps, method, &pathname, &headers, body,
        )
        .await;
    }

    if pathname.starts_with("/api/pairing/")
        || pathname == "/api/oauth"
        || pathname.starts_with("/api/oauth/")
    {
        return oauth_api::handle_oauth_route(&deps, method, &pathname, &headers).await;
    }

    if pathname == "/api/targets"
        || pathname.starts_with("/api/targets/")
        || pathname == "/api/allowed-paths"
        || pathname.starts_with("/api/allowed-paths/")
    {
        return targets_api::handle_targets_route(&deps, method, &pathname, &headers, body).await;
    }

    if pathname == "/api/sessions" || pathname.starts_with("/api/sessions/") {
        return sessions_api::handle_sessions_route(
            &deps, method, &pathname, query.as_deref(), &headers, body,
        )
        .await;
    }

    if pathname == "/api/upstreams" || pathname.starts_with("/api/upstreams/") {
        return upstreams_api::handle_upstreams_route(&deps, method, &pathname, &headers, body)
            .await;
    }

    if pathname == "/api/nodes" || pathname.starts_with("/api/nodes/") {
        return nodes_api::handle_nodes_route(&deps, method, &pathname, &headers, body).await;
    }

    if pathname == "/api/jobs" || pathname.starts_with("/api/jobs/") {
        return jobs_api::handle_jobs_route(
            &deps, method, &pathname, query.as_deref(), &headers, body,
        )
        .await;
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个接口: {pathname}") }),
    )
}
