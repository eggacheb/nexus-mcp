//! 本地管理 API HTTP 服务（严格绑定 `127.0.0.1:{panelPort}`）与远程 Bearer 鉴权共享 API 分发层。
//!
//! 纯 JSON 接口设计，不内嵌浏览器网页；提供全量 `/api/*`、高危命令授权 `/api/approvals*`、
//! 历史存储 `/api/history/*` 及多节点 `/api/nodes*` 接口。本机回环入口实施 Host 强校验与 Origin/Referer/Sec-Fetch-Site 防跨站保护，
//! 远程纯客户端入口经主 MCP 端口独立远程管理令牌（`remoteAdminToken`）校验后复用同一分发逻辑（ADR-0020）。

mod approvals_api;
mod browse_api;
mod guards;
mod history_api;
mod history_queries_api;
mod jobs_api;
mod nodes_api;
mod oauth_api;
mod relay_api;
mod service_tunnel_api;
mod sessions_api;
mod status_settings;
mod targets_api;
mod tenants_api;
mod update_api;
mod upstreams_api;
mod userscript_api;

use std::fmt::Write as _;
use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use rand::RngCore;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{RwLock, oneshot};

use crate::approvals::ApprovalBroker;
use crate::config::{
    AppConfig, get_runtime_identity, supported_shells_for_platform, write_private_file_atomic,
};
use crate::history_db::HistoryDb;
use crate::ingress::IngressGuard;
use crate::log_store::{LogStore, read_last_hotswap};
use crate::media::MediaLinkStore;
use crate::node_hub::{NodeHub, detect_lan_ipv4_urls};
use crate::oauth::OAuthProvider;
use crate::router::ExecutorRouter;
use crate::sessions::SessionRegistry;
use crate::tenants::TenantManager;
use crate::tool_calls::ToolCallStore;
use crate::tunnels::TunnelCoordinator;
use crate::upstreams::UpstreamManager;

pub use self::guards::PANEL_TOKEN_HEADER;
use self::guards::{REMOTE_AUTHENTICATED, check_local_panel_token, host_allowed, panel_json};

pub const PANEL_LISTEN_HOST: &str = "127.0.0.1";
pub const PANEL_TOKEN_FILE_NAME: &str = ".panel-token";
pub const WEB_UI_REMOVED_MESSAGE: &str =
    "本地管理接口不提供浏览器网页，请使用 Nexus MCP 桌面客户端";
const HTTP_PREFIX: &str = concat!("http:", "//");

/// 生成 256-bit CSPRNG 十六进制本地管理面板令牌（64 字符小写十六进制）。
pub fn generate_local_panel_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// 将本地管理面板令牌原子写入 `{data_dir}/.panel-token`（Unix 下强制 0o600）。
pub fn write_panel_token_file(data_dir: &Path, token: &str) -> Result<PathBuf, String> {
    let path = data_dir.join(PANEL_TOKEN_FILE_NAME);
    write_private_file_atomic(&path, token)?;
    Ok(path)
}

/// 读取 `{data_dir}/.panel-token` 中的本地管理面板令牌。
pub fn read_panel_token_file(data_dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(data_dir.join(PANEL_TOKEN_FILE_NAME)).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    Some(trimmed.to_string())
}

fn remove_panel_token_if_owned(path: &Path, expected_token: &str) {
    if let Ok(current) = std::fs::read_to_string(path)
        && crate::oauth::safe_equal(current.trim(), expected_token.trim())
    {
        let _ = std::fs::remove_file(path);
    }
}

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
    pub local_panel_token: String,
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
    pub disable_node_dist: bool,
    pub tenant_slug: Option<String>,
    pub tenants: Option<Arc<TenantManager>>,
    pub root_public_base: Option<String>,
}

pub struct PanelHandle {
    pub port: u16,
    pub url: String,
    token_file: Option<(PathBuf, String)>,
    stop_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<tokio::task::JoinHandle<()>>,
}

impl PanelHandle {
    pub fn set_token_file(&mut self, path: PathBuf, token: String) {
        self.token_file = Some((path, token));
    }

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
        if let Some((path, token)) = self.token_file.take() {
            remove_panel_token_if_owned(&path, &token);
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
        if let Some((path, token)) = self.token_file.take() {
            remove_panel_token_if_owned(&path, &token);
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
    if let Some(ref rat) = cfg.remote_admin_token {
        push_secret_variants(&mut out, rat, 1);
    }
    if let Some(ref relay) = cfg.relay {
        push_secret_variants(&mut out, &relay.session_token, 1);
    }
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

pub fn collect_effective_secrets(cfg: &AppConfig, logs: &LogStore) -> Vec<String> {
    let mut secrets = collect_config_secrets(cfg);
    for s in logs.effective_secrets() {
        if !secrets.iter().any(|existing| existing == &s) {
            secrets.push(s);
        }
    }
    secrets
}

impl PanelDeps {
    pub(super) fn is_tenant(&self) -> bool {
        self.tenant_slug.is_some()
    }

    /// 纯中继无头空间（无宿主机本机执行器，包含单人根空间与多租户隔离空间）：
    /// 客户端经账号登录或独立令牌接入后，享有完整的客户端配置能力（工作区、节点授权、命令闸门、MCP 接入），
    /// 同时严格锁定宿主机底层基础设施字段。
    pub(super) fn is_pure_relay_space(&self) -> bool {
        !self.router.is_local_enabled()
    }

    pub(super) async fn effective_hub_base_url(&self) -> String {
        let strip_mcp = |u: &str| -> String {
            u.trim()
                .trim_end_matches('/')
                .trim_end_matches("/mcp")
                .trim_end_matches('/')
                .to_string()
        };
        if let Some(ref slug) = self.tenant_slug {
            if let Some(ref root_base) = self.root_public_base {
                let cleaned = strip_mcp(root_base);
                if !cleaned.is_empty() {
                    return format!("{cleaned}/t/{slug}");
                }
            }
            if self.tunnels.active_mode().await != crate::config::TunnelMode::None {
                let tun_url = self.tunnels.active_public_url().await;
                if !tun_url.trim().is_empty() {
                    let cleaned = strip_mcp(&tun_url);
                    if !cleaned.is_empty() {
                        return format!("{cleaned}/t/{slug}");
                    }
                }
            }
            let mcp_port = self.service_ctrl.mcp_port();
            return format!("{HTTP_PREFIX}{PANEL_LISTEN_HOST}:{mcp_port}/t/{slug}");
        }

        let cfg = self.config.read().await;
        if cfg.effective_tunnel_mode() == crate::config::TunnelMode::Relay {
            drop(cfg);
            let tun_url = self.tunnels.active_public_url().await;
            if !tun_url.trim().is_empty() {
                let cleaned = strip_mcp(&tun_url);
                if !cleaned.is_empty() {
                    return cleaned;
                }
            }
        } else if let Some(pub_u) = cfg.external_public_url() {
            let cleaned = strip_mcp(pub_u);
            if !cleaned.is_empty() {
                return cleaned;
            }
            drop(cfg);
        } else {
            drop(cfg);
        }
        if self.tunnels.active_mode().await != crate::config::TunnelMode::None {
            let tun_url = self.tunnels.active_public_url().await;
            if !tun_url.trim().is_empty() {
                let cleaned = strip_mcp(&tun_url);
                if !cleaned.is_empty() {
                    return cleaned;
                }
            }
        }
        if let Some(ref fallback_origin) = self.root_public_base {
            let cleaned = strip_mcp(fallback_origin);
            if !cleaned.is_empty() {
                return cleaned;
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
        let local_disabled = !self.router.is_local_enabled();

        let executor = if local_disabled {
            json!({
                "state": "disabled",
                "ok": true,
                "label": "仅远端中继",
                "detail": "本机执行器已禁用（禁止访问宿主机）",
            })
        } else {
            match self.router.ping_local().await {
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
            }
        };

        let effective_base = self.effective_hub_base_url().await;
        let tunnel = if self.is_tenant() {
            let tenant_mcp_url = format!("{}/mcp", effective_base.trim_end_matches('/'));
            json!({
                "mode": "external",
                "state": "up",
                "label": "共享主控托管",
                "detail": "当前为独立租户空间，公网入口由共享主控统一转发",
                "url": tenant_mcp_url,
                "publicUrl": effective_base,
            })
        } else {
            serde_json::to_value(self.tunnels.status(mcp_port).await).unwrap_or_else(|_| json!({}))
        };

        let cfg = self.config.read().await;
        let secrets = collect_effective_secrets(&cfg, &self.logs);
        let mut last_hotswap = if self.is_tenant() {
            None
        } else {
            read_last_hotswap(&self.log_dir, &cfg.token)
        };
        if let Some(ref mut hs) = last_hotswap
            && let Some(ref d) = hs.detail
        {
            hs.detail = Some(crate::log_store::redact_with_secrets(d, &secrets));
        }
        let local_slot = usize::from(!local_disabled);
        let node_count = local_slot + cfg.nodes.len();
        let online_node_count = local_slot + self.node_hub.online_count();
        let pending_knock_count = self.node_hub.pending_knock_count();
        let target_count = cfg
            .targets
            .values()
            .filter(|t| !local_disabled || t.node_id != "local")
            .count();

        let public_url_out = if self.is_tenant() {
            effective_base
        } else if cfg.effective_tunnel_mode() == crate::config::TunnelMode::External {
            cfg.external_public_url().unwrap_or("").to_string()
        } else {
            cfg.public_url.clone().unwrap_or_default()
        };

        let relay_info = self.tunnels.relay_info().await;
        let relay_active = cfg.effective_tunnel_mode() == crate::config::TunnelMode::Relay;
        let relay_admin = relay_active
            && relay_info.configured
            && relay_info
                .role
                .as_deref()
                .is_some_and(|r| r.eq_ignore_ascii_case("admin"));
        let effective_tenants_enabled =
            relay_admin || (local_disabled && !self.is_tenant() && self.tenants.is_some());
        let account_username = relay_info
            .username
            .clone()
            .or_else(|| cfg.admin_username.clone())
            .or_else(|| self.tenant_slug.clone());
        let account_role = if relay_info.configured {
            relay_info
                .role
                .clone()
                .unwrap_or_else(|| "user".to_string())
        } else if !self.is_tenant() && self.tenants.is_some() && local_disabled {
            "admin".to_string()
        } else {
            "user".to_string()
        };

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
            "relay": relay_info,
            "root": if local_disabled { "" } else { cfg.root.as_str() },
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
                "pairingCode": pairing.pairing_code,
                "authorizedClients": pairing.authorized_clients,
            },
            "publicUrl": public_url_out,
            "targetCount": target_count,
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
            "remoteAdminMode": guards::is_remote_authenticated(),
            "localExecutorDisabled": local_disabled,
            "localAutoAllowNonSensitive": cfg.local_auto_allow_non_sensitive,
            "nodeDistDisabled": self.disable_node_dist,
            "tenantSlug": self.tenant_slug,
            "tenantsEnabled": effective_tenants_enabled,
            "accountUsername": account_username,
            "accountRole": account_role,
            "passwordAuthEnabled": relay_info.configured || cfg.admin_password_hash.is_some(),
            "oauthRecoveryWarning": self.oauth.recovery_warning(),
        })
    }

    pub(super) async fn credentials_payload(&self) -> Value {
        let mode = if self.is_tenant() {
            crate::config::TunnelMode::External
        } else {
            self.tunnels.active_mode().await
        };
        let ephemeral = if self.is_tenant() {
            false
        } else {
            self.tunnels.is_ephemeral().await
        };
        let tun_pub = self.tunnels.active_public_url().await;
        let mcp_port = self.service_ctrl.mcp_port();
        let local_mcp_url = self.service_ctrl.mcp_local_url();

        let active_base = if self.is_tenant() {
            self.effective_hub_base_url().await
        } else if mode == crate::config::TunnelMode::Relay {
            tun_pub
        } else {
            let cfg = self.config.read().await;
            cfg.external_public_url()
                .map(String::from)
                .unwrap_or(tun_pub)
        };
        let cfg = self.config.read().await;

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

        let hide_token = guards::is_remote_authenticated() && !self.is_pure_relay_space();
        json!({
            "url": local_mcp_url,
            "publicUrl": public_mcp_url,
            "token": if hide_token { "" } else { cfg.token.as_str() },
            "tokenHidden": hide_token,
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
            "toolAnnotationMode": cfg.tool_annotation_mode.as_str(),
            "tunnelUrl": cfg.tunnel_url.clone().unwrap_or_default(),
            "commandPolicy": policy_str,
            "historyRetentionDays": cfg.effective_history_retention_days(),
            "logRetentionDays": cfg.effective_log_retention_days(),
            "autoArchiveIdleHours": cfg.effective_auto_archive_idle_hours(),
            "localAutoAllowNonSensitive": cfg.local_auto_allow_non_sensitive,
        })
    }
}

pub async fn start_panel_server(deps: PanelDeps) -> Result<PanelHandle, String> {
    start_panel_server_with_listener(deps, None).await
}

pub(crate) async fn start_panel_server_with_listener(
    mut deps: PanelDeps,
    prebound: Option<TcpListener>,
) -> Result<PanelHandle, String> {
    let listener = match prebound {
        Some(l) => l,
        None => {
            let bind_addr = format!("{PANEL_LISTEN_HOST}:{}", deps.panel_port);
            TcpListener::bind(&bind_addr).await.map_err(|e| {
                format!(
                    "面板端口 {} 绑定失败: {e}。改 config.json 的 panelPort 或关掉占用它的程序。",
                    deps.panel_port
                )
            })?
        }
    };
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
        token_file: None,
        stop_tx: Some(stop_tx),
        join_handle: Some(join_handle),
    })
}

/// 可复用的管理 API 分发入口：
/// - `remote_authenticated == false`：本机回环入口（127.0.0.1），执行 Host、`X-Nexus-Panel-Token` 与 Origin/Referer/Sec-Fetch-Site 校验。
/// - `remote_authenticated == true`：主 MCP 端口经独立远程管理令牌（`remoteAdminToken`）鉴权通过的远程桌面客户端入口，跳过仅限本机回环的 Host/PanelToken/Origin/Referer/Sec-Fetch-Site 校验，保留 JSON Content-Type、体积上限及 ADR-0020 扩权接口拦截。
pub async fn dispatch_panel_api_request(
    deps: &Arc<PanelDeps>,
    req: Request,
    remote_authenticated: bool,
) -> Response {
    let (parts, body) = req.into_parts();
    let method = parts.method;
    let headers = parts.headers;
    let pathname = parts.uri.path().to_string();
    let query = parts.uri.query().map(String::from);

    if !remote_authenticated
        && let Err(resp) = host_allowed(&headers, deps.panel_port)
    {
        return resp;
    }

    if pathname != "/api" && !pathname.starts_with("/api/") {
        return panel_json(
            StatusCode::NOT_FOUND,
            &json!({ "error": WEB_UI_REMOVED_MESSAGE }),
        );
    }

    // 仅本机回环放行携带有效短时票据的油猴脚本 `.user.js` 安装下载（供浏览器油猴扩展直接接管安装）
    if !remote_authenticated
        && let Some(resp) = userscript_api::handle_userscript_install_download(&method, &pathname)
    {
        return resp;
    }

    if !remote_authenticated
        && let Err(resp) = check_local_panel_token(&headers, &deps.local_panel_token)
    {
        return resp;
    }

    REMOTE_AUTHENTICATED
        .scope(remote_authenticated, async move {
            if matches!(
                pathname.as_str(),
                "/api/status"
                    | "/api/credentials"
                    | "/api/hotswap"
                    | "/api/logs"
                    | "/api/tool-calls"
                    | "/api/settings"
                    | "/api/public-url"
                    | "/api/auth/change-password"
            ) {
                return status_settings::handle_status_settings_route(
                    deps,
                    method,
                    &pathname,
                    query.as_deref(),
                    &headers,
                    body,
                )
                .await;
            }

            if pathname == "/api/approvals" || pathname.starts_with("/api/approvals/") {
                return approvals_api::handle_approvals_route(
                    deps, method, &pathname, &headers, body,
                )
                .await;
            }

            if pathname == "/api/history" || pathname.starts_with("/api/history/") {
                return history_api::handle_history_route(
                    deps,
                    method,
                    &pathname,
                    query.as_deref(),
                    &headers,
                    body,
                )
                .await;
            }

            if matches!(pathname.as_str(), "/api/browse" | "/api/root") {
                return browse_api::handle_browse_route(deps, method, &pathname, &headers, body)
                    .await;
            }

            if matches!(
                pathname.as_str(),
                "/api/service" | "/api/tunnel" | "/api/shutdown"
            ) {
                return service_tunnel_api::handle_service_tunnel_route(
                    deps, method, &pathname, &headers, body,
                )
                .await;
            }

            if pathname.starts_with("/api/pairing/")
                || pathname == "/api/oauth"
                || pathname.starts_with("/api/oauth/")
            {
                return oauth_api::handle_oauth_route(deps, method, &pathname, &headers).await;
            }

            if pathname == "/api/targets" || pathname.starts_with("/api/targets/") {
                return targets_api::handle_targets_route(deps, method, &pathname, &headers, body)
                    .await;
            }

            if pathname == "/api/sessions" || pathname.starts_with("/api/sessions/") {
                return sessions_api::handle_sessions_route(
                    deps,
                    method,
                    &pathname,
                    query.as_deref(),
                    &headers,
                    body,
                )
                .await;
            }

            if pathname == "/api/upstreams" || pathname.starts_with("/api/upstreams/") {
                return upstreams_api::handle_upstreams_route(
                    deps, method, &pathname, &headers, body,
                )
                .await;
            }

            if pathname == "/api/tenants" || pathname.starts_with("/api/tenants/") {
                return tenants_api::handle_tenants_route(deps, method, &pathname, &headers, body)
                    .await;
            }

            if pathname == "/api/relay" || pathname.starts_with("/api/relay/") {
                return relay_api::handle_relay_route(deps, method, &pathname, &headers, body)
                    .await;
            }

            if method == axum::http::Method::GET && pathname == "/api/dist/manifest" {
                let data_dir = deps.config_path.parent().unwrap_or_else(|| Path::new("."));
                let signed_ticket = if deps.disable_node_dist {
                    None
                } else {
                    let secret = crate::node_dist::load_or_init_dist_secret(data_dir);
                    Some(crate::node_dist::sign_dist_ticket_bucketed(&secret, "*"))
                };
                let prefix = deps.tenant_slug.as_deref().map(|slug| format!("/t/{slug}"));
                let lan_base = if deps.is_tenant() || !deps.router.is_local_enabled() {
                    None
                } else {
                    crate::node_hub::detect_lan_ipv4_urls(deps.service_ctrl.mcp_port()).into_iter().next()
                };
                let is_relay_mode = !deps.is_tenant()
                    && deps.config.read().await.effective_tunnel_mode() == crate::config::TunnelMode::Relay;
                let public_base = if is_relay_mode {
                    None
                } else {
                    Some(deps.effective_hub_base_url().await)
                };
                let manifest = crate::node_dist::build_dist_manifest_json_with_urls(
                    data_dir,
                    deps.disable_node_dist,
                    signed_ticket.as_deref(),
                    prefix.as_deref(),
                    None,
                    None,
                    lan_base.as_deref(),
                    public_base.as_deref(),
                )
                .await;
                return panel_json(StatusCode::OK, &manifest);
            }

            if pathname == "/api/nodes" || pathname.starts_with("/api/nodes/") {
                return nodes_api::handle_nodes_route(deps, method, &pathname, &headers, body)
                    .await;
            }

            if pathname == "/api/jobs" || pathname.starts_with("/api/jobs/") {
                return jobs_api::handle_jobs_route(
                    deps,
                    method,
                    &pathname,
                    query.as_deref(),
                    &headers,
                    body,
                )
                .await;
            }

            if pathname == "/api/update" || pathname.starts_with("/api/update/") {
                return update_api::handle_update_route(deps, method, &pathname, &headers).await;
            }

            if pathname == "/api/userscript" || pathname.starts_with("/api/userscript/") {
                return userscript_api::handle_userscript_route(
                    deps,
                    method,
                    &pathname,
                    query.as_deref(),
                    &headers,
                    body,
                )
                .await;
            }

            panel_json(
                StatusCode::NOT_FOUND,
                &json!({ "error": format!("没有这个接口: {pathname}") }),
            )
        })
        .await
}

async fn handle_panel_request(State(deps): State<Arc<PanelDeps>>, req: Request) -> Response {
    dispatch_panel_api_request(&deps, req, false).await
}
