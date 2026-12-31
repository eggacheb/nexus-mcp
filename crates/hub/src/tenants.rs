//! 单域名多租户运行时管理器（`TenantManager`）：
//! - 以 `<root_data_dir>/tenants.json` 作为租户清单，每个租户独占 `<root_data_dir>/tenants/<slug>/` 目录；
//! - 每个租户拥有完全独立的 `AppConfig`（独立 MCP 令牌与远程管理令牌）、`OAuthProvider`、`NodeHub`、
//!   `ApprovalBroker`、`SessionRegistry`、`ToolCallStore`、`MediaLinkStore`、`HistoryDb`、`LogStore` 与 `UpstreamManager`；
//! - 所有租户强制禁用本机执行器（`ExecutorRouter::new_with_local_enabled(..., false)`），仅允许访问各自电脑配对接入的远端工作节点；
//! - 通过单域名路径路由（`/t/<slug>/*` 及 RFC 9728 / RFC 8414 路径插入式 `/.well-known/*/t/<slug>*`）共享同一公网入口与端口。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::RwLock;

use crate::approvals::ApprovalBroker;
use crate::config::{
    AppConfig, IngressMode, load_config_from_path_without_env, save_config_to_path,
    write_private_file_atomic,
};
use crate::history_db::HistoryDb;
use crate::http_dispatch::MainHttpState;
use crate::ingress::{GoogleCidrMatcher, IngressGuard, TrustedProxyMatcher};
use crate::log_maintenance::sweep_disk_logs_in_dir;
use crate::log_store::LogStore;
use crate::media::MediaLinkStore;
use crate::node_hub::{NodeHub, detect_lan_ipv4_urls};
use crate::oauth::{OAuthProvider, now_ms, random_token_b64url};
use crate::panel::{BoxFuture, PanelServiceControl, collect_config_secrets};
use crate::router::ExecutorRouter;
use crate::sessions::SessionRegistry;
use crate::tool_calls::ToolCallStore;
use crate::tunnels::TunnelCoordinator;
use crate::upstreams::UpstreamManager;
use crate::LifecycleSweepOutcome;

const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 86_400_000;
const TENANTS_INDEX_FILE: &str = "tenants.json";
const MAX_TENANTS: usize = 128;

const RESERVED_TENANT_SLUGS: &[&str] = &[
    "admin",
    "api",
    "assets",
    "default",
    "health",
    "mcp",
    "media",
    "node",
    "nodes",
    "oauth",
    "root",
    "static",
    "system",
    "t",
    "tenant",
    "tenants",
    "well-known",
];

fn default_true() -> bool {
    true
}

fn default_index_version() -> u32 {
    1
}

/// 校验租户空间标识（`slug`）：
/// 仅允许 2-32 位小写字母、数字、连字符与下划线，必须以小写字母或数字开头，禁止路径遍历与保留路由名。
pub fn validate_tenant_slug(raw: &str) -> Result<String, String> {
    let slug = raw.trim().to_ascii_lowercase();
    let bytes = slug.as_bytes();
    if bytes.len() < 2 || bytes.len() > 32 {
        return Err("租户标识（slug）长度必须在 2-32 个字符之间".to_string());
    }
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return Err("租户标识（slug）必须以小写字母或数字开头".to_string());
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    {
        return Err("租户标识（slug）仅允许小写字母、数字、连字符（-）与下划线（_）".to_string());
    }
    if RESERVED_TENANT_SLUGS.contains(&slug.as_str()) {
        return Err(format!("租户标识 \"{slug}\" 为系统保留名称，请换一个名称"));
    }
    Ok(slug)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedTenantRoute {
    pub slug: String,
    pub inner_pathname: String,
}

/// 识别单域名下的租户路由前缀：
/// 1. 直接路径前缀：`/t/<slug>`、`/t/<slug>/...` → `(slug, "/...")`；
/// 2. RFC 9728 路径插入式受保护资源元数据：`/.well-known/oauth-protected-resource/t/<slug>(/mcp)?` → `(slug, "/.well-known/oauth-protected-resource")`；
/// 3. RFC 8414 / OIDC 路径插入式授权服务器元数据：`/.well-known/oauth-authorization-server/t/<slug>(/...)?` 或 `/.well-known/openid-configuration/t/<slug>(/...)?` → `(slug, "/.well-known/oauth-authorization-server")`。
pub fn extract_tenant_route(pathname: &str) -> Option<ExtractedTenantRoute> {
    if let Some(rest) = pathname.strip_prefix("/t/") {
        let (raw_slug, tail) = match rest.split_once('/') {
            Some((s, after)) => (s, format!("/{after}")),
            None => (rest, "/".to_string()),
        };
        if raw_slug.is_empty() {
            return None;
        }
        return Some(ExtractedTenantRoute {
            slug: raw_slug.to_string(),
            inner_pathname: tail,
        });
    }

    const WELL_KNOWN_PREFIXES: &[(&str, &str)] = &[
        (
            "/.well-known/oauth-protected-resource/t/",
            "/.well-known/oauth-protected-resource",
        ),
        (
            "/.well-known/oauth-authorization-server/t/",
            "/.well-known/oauth-authorization-server",
        ),
        (
            "/.well-known/openid-configuration/t/",
            "/.well-known/oauth-authorization-server",
        ),
    ];

    for (prefix, mapped_inner) in WELL_KNOWN_PREFIXES {
        if let Some(rest) = pathname.strip_prefix(prefix) {
            let (raw_slug, tail) = match rest.split_once('/') {
                Some((s, after)) => (s, format!("/{after}")),
                None => (rest, String::new()),
            };
            let tail_allowed = tail.is_empty()
                || tail == "/"
                || tail == "/mcp"
                || tail == "/mcp/";
            if !raw_slug.is_empty() && tail_allowed {
                return Some(ExtractedTenantRoute {
                    slug: raw_slug.to_string(),
                    inner_pathname: (*mapped_inner).to_string(),
                });
            }
        }
    }

    None
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TenantRecord {
    pub slug: String,
    pub label: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TenantIndexFile {
    #[serde(default = "default_index_version")]
    version: u32,
    #[serde(default)]
    tenants: BTreeMap<String, TenantRecord>,
}

#[derive(Debug, Clone)]
pub struct CreateTenantInput {
    pub slug: String,
    pub label: Option<String>,
    pub note: Option<String>,
    pub password: Option<String>,
    pub ingress_mode: Option<IngressMode>,
    pub open_pairing_minutes: Option<u64>,
    pub issue_pair_code: bool,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateTenantInput {
    pub label: Option<String>,
    pub note: Option<Option<String>>,
    pub enabled: Option<bool>,
    pub ingress_mode: Option<IngressMode>,
}

struct TenantServiceControl {
    slug: String,
    config: Arc<RwLock<AppConfig>>,
    config_path: PathBuf,
    config_write_lock: Arc<tokio::sync::Mutex<()>>,
    log_dir: PathBuf,
    logs: Arc<LogStore>,
    history_db: Arc<HistoryDb>,
    sessions: Arc<SessionRegistry>,
    tool_calls: Arc<ToolCallStore>,
    media_store: Arc<MediaLinkStore>,
    upstreams: Arc<UpstreamManager>,
    mcp_port: Arc<AtomicU16>,
    sweep_lock: tokio::sync::Mutex<()>,
}

impl TenantServiceControl {
    async fn execute_lifecycle_sweep(
        &self,
        retention_days_override: Option<u32>,
    ) -> LifecycleSweepOutcome {
        let _sweep_guard = self.sweep_lock.lock().await;
        let (cfg_history_days, history_days, log_days, idle_hours) = {
            let cfg = self.config.read().await;
            let cfg_hist = cfg.effective_history_retention_days();
            (
                cfg_hist,
                retention_days_override.unwrap_or(cfg_hist),
                cfg.effective_log_retention_days(),
                cfg.effective_auto_archive_idle_hours(),
            )
        };

        self.sessions.sweep_idle();
        let protected = self.sessions.live_session_ids();

        let db = Arc::clone(&self.history_db);
        let sessions = Arc::clone(&self.sessions);
        let tool_calls = Arc::clone(&self.tool_calls);
        let log_dir = self.log_dir.clone();

        tokio::task::spawn_blocking(move || {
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

            let disk = sweep_disk_logs_in_dir(&log_dir, log_days);

            LifecycleSweepOutcome {
                auto_archived_sessions: auto_archived_ids.len(),
                auto_archived_ids,
                sqlite,
                disk,
            }
        })
        .await
        .unwrap_or_default()
    }
}

impl PanelServiceControl for TenantServiceControl {
    fn is_mcp_running(&self) -> bool {
        true
    }

    fn mcp_port(&self) -> u16 {
        self.mcp_port.load(Ordering::Relaxed)
    }

    fn mcp_local_url(&self) -> String {
        format!(
            "http://127.0.0.1:{}/t/{}/mcp",
            self.mcp_port(),
            self.slug
        )
    }

    fn start_mcp(&self) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { Err("租户空间禁止启停共享主控服务".to_string()) })
    }

    fn stop_mcp(&self) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { Err("租户空间禁止启停共享主控服务".to_string()) })
    }

    fn reload_runtime_config(&self) -> BoxFuture<'_, Result<u16, String>> {
        Box::pin(async move {
            let _lock = self.config_write_lock.lock().await;
            let mut loaded = load_config_from_path_without_env(&self.config_path)?;
            loaded.disable_local_executor = Some(true);
            loaded.require_target_binding = Some(true);
            loaded.lan_discovery = Some(false);

            let secrets = collect_config_secrets(&loaded);
            self.logs.update_config(loaded.log_level, secrets);
            if let Some(ref rat) = loaded.remote_admin_token
                && !rat.trim().is_empty()
            {
                self.logs.add_pinned_secret(rat.clone());
            }

            let hist_days = loaded.effective_history_retention_days();
            self.sessions.set_retention_days(hist_days);
            self.sessions.sync_retention_cutoff(hist_days);

            let media_cfg = loaded.resolved_upstream_media();
            self.media_store.update_limits(
                media_cfg.resolved_max_image_bytes(),
                media_cfg.resolved_max_total_bytes(),
            );

            let builtin_schema_changed = {
                let mut cfg = self.config.write().await;
                let changed = cfg.targets.is_empty() != loaded.targets.is_empty()
                    || cfg.tool_annotation_mode != loaded.tool_annotation_mode;
                *cfg = loaded.clone();
                changed
            };
            let upstreams_changed = self.upstreams.refresh_tools(&loaded, None).await;
            if upstreams_changed || builtin_schema_changed {
                self.sessions.notify_tools_list_changed();
            }
            Ok(0)
        })
    }

    fn run_lifecycle_sweep_now(
        &self,
        retention_days_override: Option<u32>,
    ) -> BoxFuture<'_, LifecycleSweepOutcome> {
        Box::pin(async move { self.execute_lifecycle_sweep(retention_days_override).await })
    }

    fn trigger_shutdown(&self, _include_tunnel: bool) {
        // 租户空间严禁触发共享主控进程退出
    }
}

struct LoadedTenant {
    state: MainHttpState,
    service_ctrl: Arc<TenantServiceControl>,
}

impl LoadedTenant {
    fn shutdown_resources(&self) {
        self.state.node_hub.disconnect_all();
        self.state.sessions.flush_and_release_active();
        self.state
            .history_db
            .shutdown_flush(Duration::from_millis(500));
    }
}

pub struct TenantManager {
    root_data_dir: PathBuf,
    root_config: Arc<RwLock<AppConfig>>,
    root_tunnels: Arc<TunnelCoordinator>,
    root_logs: Arc<LogStore>,
    google_cidr: Arc<GoogleCidrMatcher>,
    trusted_proxies: Arc<TrustedProxyMatcher>,
    disable_node_dist: bool,
    mcp_port: Arc<AtomicU16>,
    panel_port: Arc<AtomicU16>,
    write_lock: Arc<tokio::sync::Mutex<()>>,
    records: RwLock<BTreeMap<String, TenantRecord>>,
    runtimes: RwLock<HashMap<String, Arc<LoadedTenant>>>,
}

impl TenantManager {
    #[allow(clippy::too_many_arguments)]
    pub async fn load(
        root_data_dir: PathBuf,
        root_config: Arc<RwLock<AppConfig>>,
        root_tunnels: Arc<TunnelCoordinator>,
        root_logs: Arc<LogStore>,
        google_cidr: Arc<GoogleCidrMatcher>,
        trusted_proxies: Arc<TrustedProxyMatcher>,
        disable_node_dist: bool,
        mcp_port: Arc<AtomicU16>,
        panel_port: Arc<AtomicU16>,
    ) -> Result<Arc<Self>, String> {
        let index_path = root_data_dir.join(TENANTS_INDEX_FILE);
        let records = if index_path.is_file() {
            let raw = std::fs::read_to_string(&index_path)
                .map_err(|e| format!("读取 tenants.json 失败: {e}"))?;
            let parsed: TenantIndexFile = serde_json::from_str(&raw)
                .map_err(|e| format!("解析 tenants.json 失败: {e}"))?;
            let mut valid = BTreeMap::new();
            for (k, mut rec) in parsed.tenants {
                if let Ok(slug) = validate_tenant_slug(&k) {
                    rec.slug = slug.clone();
                    valid.insert(slug, rec);
                }
            }
            valid
        } else {
            BTreeMap::new()
        };

        let mgr = Arc::new(Self {
            root_data_dir,
            root_config,
            root_tunnels,
            root_logs,
            google_cidr,
            trusted_proxies,
            disable_node_dist,
            mcp_port,
            panel_port,
            write_lock: Arc::new(tokio::sync::Mutex::new(())),
            records: RwLock::new(records.clone()),
            runtimes: RwLock::new(HashMap::new()),
        });

        for rec in records.values() {
            if !rec.enabled {
                continue;
            }
            match mgr.boot_tenant_runtime(&rec.slug).await {
                Ok(rt) => {
                    mgr.runtimes
                        .write()
                        .await
                        .insert(rec.slug.clone(), Arc::new(rt));
                }
                Err(err) => {
                    mgr.root_logs.error(
                        "tenant.boot_failed",
                        &[("slug", json!(rec.slug)), ("err", json!(err))],
                    );
                }
            }
        }

        if !records.is_empty() {
            let active = mgr.runtimes.read().await.len();
            mgr.root_logs.info(
                "tenants.loaded",
                &[("total", json!(records.len())), ("active", json!(active))],
            );
        }

        Ok(mgr)
    }

    fn tenant_dir(&self, slug: &str) -> PathBuf {
        self.root_data_dir.join("tenants").join(slug)
    }

    fn index_path(&self) -> PathBuf {
        self.root_data_dir.join(TENANTS_INDEX_FILE)
    }

    fn persist_index(&self, records: &BTreeMap<String, TenantRecord>) -> Result<(), String> {
        let index = TenantIndexFile {
            version: 1,
            tenants: records.clone(),
        };
        let serialized = serde_json::to_string_pretty(&index)
            .map_err(|e| format!("序列化 tenants.json 失败: {e}"))?;
        write_private_file_atomic(&self.index_path(), &format!("{serialized}\n"))
    }

    async fn boot_tenant_runtime(&self, slug: &str) -> Result<LoadedTenant, String> {
        let tenant_dir = self.tenant_dir(slug);
        let cfg_path = tenant_dir.join("config.json");
        let log_dir = tenant_dir.join("logs");

        let mut cfg = load_config_from_path_without_env(&cfg_path)?;
        // 强制覆盖安全基线：租户永远禁用本机执行器、强制目标绑定、关闭局域网广播
        cfg.disable_local_executor = Some(true);
        cfg.disable_node_dist = Some(self.disable_node_dist);
        cfg.require_target_binding = Some(true);
        cfg.lan_discovery = Some(false);

        let (history_db, seed) = HistoryDb::open_with_policies(
            &tenant_dir,
            cfg.effective_history_retention_days(),
            cfg.effective_log_retention_days(),
        )?;

        let secrets = collect_config_secrets(&cfg);
        history_db.set_secrets(secrets.clone());
        let logs = Arc::new(LogStore::new(cfg.log_level, Some(log_dir.clone()), secrets));
        if let Some(ref rat) = cfg.remote_admin_token
            && !rat.trim().is_empty()
        {
            logs.add_pinned_secret(rat.clone());
        }
        logs.attach_history_db(Arc::clone(&history_db), &seed.recent_logs);

        let ingress = Arc::new(IngressGuard::with_trusted_proxies(
            Arc::clone(&self.google_cidr),
            Arc::clone(&self.trusted_proxies),
        ));
        let oauth = Arc::new(OAuthProvider::new(tenant_dir.join("oauth-store.json")));
        if let Some(warn) = oauth.recovery_warning() {
            logs.error("oauth.store_corrupt_recovered", &[("warning", json!(warn))]);
        }
        let sessions = Arc::new(SessionRegistry::with_history(
            Arc::clone(&history_db),
            &seed.sessions,
            cfg.effective_history_retention_days(),
        ));
        let tool_calls = Arc::new(ToolCallStore::new());
        tool_calls.attach_history_db(
            Arc::clone(&history_db),
            seed.max_tool_call_seq,
            &seed.recent_tool_calls,
        );
        let approvals = ApprovalBroker::new();
        let media_cfg = cfg.resolved_upstream_media();
        let media_store = Arc::new(MediaLinkStore::new(
            media_cfg.resolved_max_image_bytes(),
            media_cfg.resolved_max_total_bytes(),
        ));
        let upstreams = UpstreamManager::new(Arc::clone(&logs));

        let cfg_snapshot = cfg.clone();
        let config = Arc::new(RwLock::new(cfg));
        let config_write_lock = Arc::new(tokio::sync::Mutex::new(()));

        let node_hub = NodeHub::new(
            Arc::clone(&config),
            cfg_path.clone(),
            Arc::clone(&config_write_lock),
            Arc::clone(&logs),
        );
        // 绝对安全红线：租户路由器硬禁用本机执行器（local_enabled = false）
        let router = ExecutorRouter::new_with_local_enabled(Arc::clone(&node_hub), false);

        let service_ctrl = Arc::new(TenantServiceControl {
            slug: slug.to_string(),
            config: Arc::clone(&config),
            config_path: cfg_path.clone(),
            config_write_lock: Arc::clone(&config_write_lock),
            log_dir: log_dir.clone(),
            logs: Arc::clone(&logs),
            history_db: Arc::clone(&history_db),
            sessions: Arc::clone(&sessions),
            tool_calls: Arc::clone(&tool_calls),
            media_store: Arc::clone(&media_store),
            upstreams: Arc::clone(&upstreams),
            mcp_port: Arc::clone(&self.mcp_port),
            sweep_lock: tokio::sync::Mutex::new(()),
        });
        let service_ctrl_slot: Arc<OnceLock<Weak<dyn PanelServiceControl>>> =
            Arc::new(OnceLock::new());
        let weak_ctrl: Weak<dyn PanelServiceControl> =
            Arc::downgrade(&(Arc::clone(&service_ctrl) as Arc<dyn PanelServiceControl>));
        let _ = service_ctrl_slot.set(weak_ctrl);

        let state = MainHttpState {
            config: Arc::clone(&config),
            config_path: cfg_path,
            config_write_lock,
            shared_node_dist_dir: self.root_data_dir.clone(),
            disable_node_dist: self.disable_node_dist,
            log_dir,
            logs: Arc::clone(&logs),
            history_db,
            approvals,
            ingress,
            oauth,
            sessions: Arc::clone(&sessions),
            tool_calls,
            media_store,
            upstreams: Arc::clone(&upstreams),
            node_hub,
            router,
            tunnels: Arc::clone(&self.root_tunnels),
            mcp_port: Arc::clone(&self.mcp_port),
            panel_port: Arc::clone(&self.panel_port),
            service_ctrl: service_ctrl_slot,
            tenant_slug: Some(slug.to_string()),
            tenants: None,
            root_config: Some(Arc::clone(&self.root_config)),
            root_tunnels: Some(Arc::clone(&self.root_tunnels)),
        };

        // 后台预热该租户自定义上游 MCP 工具清单（若有）
        if !cfg_snapshot.upstreams.is_empty() {
            let up_bg = Arc::clone(&upstreams);
            let sess_bg = Arc::clone(&sessions);
            tokio::spawn(async move {
                if up_bg.refresh_tools(&cfg_snapshot, None).await {
                    sess_bg.notify_tools_list_changed();
                }
            });
        }

        Ok(LoadedTenant {
            state,
            service_ctrl,
        })
    }

    pub(crate) async fn get_enabled_state(&self, slug: &str) -> Option<MainHttpState> {
        let guard = self.runtimes.read().await;
        guard.get(slug).map(|rt| rt.state.clone())
    }

    pub async fn effective_root_base_url(&self) -> String {
        let strip_mcp = |u: &str| -> String {
            u.trim()
                .trim_end_matches('/')
                .trim_end_matches("/mcp")
                .trim_end_matches('/')
                .to_string()
        };
        let cfg = self.root_config.read().await;
        if let Some(pub_u) = cfg.external_public_url() {
            let cleaned = strip_mcp(pub_u);
            if !cleaned.is_empty() {
                return cleaned;
            }
        }
        drop(cfg);

        let tun_url = self.root_tunnels.active_public_url().await;
        if !tun_url.trim().is_empty() {
            let cleaned = strip_mcp(&tun_url);
            if !cleaned.is_empty() {
                return cleaned;
            }
        }

        let mcp_port = self.mcp_port.load(Ordering::Relaxed);
        let lan = detect_lan_ipv4_urls(mcp_port);
        lan.into_iter()
            .next()
            .unwrap_or_else(|| format!("http://127.0.0.1:{mcp_port}"))
    }

    async fn build_summary(&self, rec: &TenantRecord, base_url: &str) -> Value {
        let clean_base = base_url.trim_end_matches('/');
        let remote_url = format!("{clean_base}/t/{}", rec.slug);
        let mcp_url = format!("{remote_url}/mcp");

        let runtime_opt = self.runtimes.read().await.get(&rec.slug).cloned();
        if let Some(rt) = runtime_opt {
            let cfg = rt.state.config.read().await;
            let pairing = rt.state.oauth.pairing_status();
            let approval_digest = rt.state.approvals.status_digest();
            let target_count = cfg
                .targets
                .values()
                .filter(|t| t.node_id != "local")
                .count();
            json!({
                "slug": rec.slug,
                "username": rec.slug,
                "label": rec.label,
                "note": rec.note,
                "enabled": rec.enabled,
                "hasPassword": cfg.admin_password_hash.is_some(),
                "createdAt": rec.created_at,
                "updatedAt": rec.updated_at,
                "mcpUrl": mcp_url,
                "remoteUrl": remote_url,
                "ingressMode": cfg.ingress_mode.as_str(),
                "pairingLocked": pairing.locked,
                "pairingOpenUntil": pairing.open_until,
                "authorizedClients": pairing.authorized_clients,
                "nodeCount": cfg.nodes.len(),
                "onlineNodeCount": rt.state.node_hub.online_count(),
                "targetCount": target_count,
                "activeSessions": rt.state.sessions.active_count(),
                "pendingApprovalsCount": approval_digest.pending_count,
            })
        } else {
            let cfg_opt =
                load_config_from_path_without_env(&self.tenant_dir(&rec.slug).join("config.json"))
                    .ok();
            let ingress_mode = cfg_opt
                .as_ref()
                .map(|c| c.ingress_mode.as_str())
                .unwrap_or("google");
            let has_password = cfg_opt
                .as_ref()
                .is_some_and(|c| c.admin_password_hash.is_some());
            let node_count = cfg_opt.as_ref().map_or(0, |c| c.nodes.len());
            let target_count = cfg_opt.as_ref().map_or(0, |c| {
                c.targets.values().filter(|t| t.node_id != "local").count()
            });
            json!({
                "slug": rec.slug,
                "username": rec.slug,
                "label": rec.label,
                "note": rec.note,
                "enabled": rec.enabled,
                "hasPassword": has_password,
                "createdAt": rec.created_at,
                "updatedAt": rec.updated_at,
                "mcpUrl": mcp_url,
                "remoteUrl": remote_url,
                "ingressMode": ingress_mode,
                "pairingLocked": true,
                "pairingOpenUntil": Value::Null,
                "authorizedClients": 0,
                "nodeCount": node_count,
                "onlineNodeCount": 0,
                "targetCount": target_count,
                "activeSessions": 0,
                "pendingApprovalsCount": 0,
            })
        }
    }

    pub async fn list_summaries(&self, base_url_override: Option<&str>) -> Vec<Value> {
        let base = match base_url_override.map(str::trim).filter(|s| !s.is_empty()) {
            Some(b) => b.trim_end_matches('/').to_string(),
            None => self.effective_root_base_url().await,
        };
        let recs: Vec<TenantRecord> = self.records.read().await.values().cloned().collect();
        let mut out = Vec::with_capacity(recs.len());
        for rec in &recs {
            out.push(self.build_summary(rec, &base).await);
        }
        out
    }

    pub async fn create_tenant(
        &self,
        input: CreateTenantInput,
        base_url: &str,
    ) -> Result<Value, String> {
        let slug = validate_tenant_slug(&input.slug)?;
        let _guard = self.write_lock.lock().await;

        {
            let recs = self.records.read().await;
            if recs.contains_key(&slug) {
                return Err(format!("租户空间 \"{slug}\" 已存在"));
            }
            if recs.len() >= MAX_TENANTS {
                return Err(format!("租户数量已达上限（最多 {MAX_TENANTS} 个）"));
            }
        }

        let tenant_dir = self.tenant_dir(&slug);
        if tenant_dir.exists() {
            return Err(format!(
                "租户数据目录已存在（{}），请先清理或换一个标识",
                tenant_dir.display()
            ));
        }

        let (root_ingress, root_admin_user) = {
            let rc = self.root_config.read().await;
            (rc.ingress_mode, rc.admin_username.clone())
        };
        if root_admin_user
            .as_deref()
            .unwrap_or("admin")
            .eq_ignore_ascii_case(&slug)
        {
            return Err(format!("账号「{slug}」与管理员账号冲突，请换一个标识"));
        }
        let ingress_mode = input.ingress_mode.unwrap_or(root_ingress);
        let plain_password = match input.password.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(pw) => {
                crate::auth::validate_password_for_user(pw, Some(&slug))?;
                pw.to_string()
            }
            None => crate::auth::generate_random_password(),
        };
        let password_hash = crate::auth::hash_password_async(plain_password.clone()).await;
        let mcp_token = random_token_b64url("nxm_");
        let remote_admin_token = random_token_b64url("nxr_");

        let workspace_placeholder = tenant_dir.join("workspace");
        let cfg_json = json!({
            "root": workspace_placeholder.to_string_lossy(),
            "transport": "http",
            "port": self.mcp_port.load(Ordering::Relaxed),
            "panelPort": self.panel_port.load(Ordering::Relaxed),
            "token": mcp_token,
            "remoteAdminToken": remote_admin_token,
            "adminUsername": slug,
            "adminPasswordHash": password_hash,
            "shell": "auto",
            "maxOutputBytes": 65536,
            "defaultTimeoutMs": 45000,
            "ingressMode": ingress_mode.as_str(),
            "disableLocalExecutor": true,
            "requireTargetBinding": true,
            "lanDiscovery": false,
            "historyRetentionDays": 7,
            "logRetentionDays": 7,
            "autoArchiveIdleHours": 24,
            "commandPolicy": { "allow": [], "deny": [], "onUnmatched": "deny" }
        });
        let cfg_path = tenant_dir.join("config.json");
        let serialized = serde_json::to_string_pretty(&cfg_json)
            .map_err(|e| format!("序列化租户配置失败: {e}"))?;
        write_private_file_atomic(&cfg_path, &format!("{serialized}\n"))?;

        let now = now_ms();
        let label = input
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(64).collect::<String>())
            .unwrap_or_else(|| slug.clone());
        let note = input
            .note
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(200).collect::<String>());

        let rec = TenantRecord {
            slug: slug.clone(),
            label,
            enabled: true,
            created_at: now,
            updated_at: now,
            note,
        };

        let rt = match self.boot_tenant_runtime(&slug).await {
            Ok(rt) => Arc::new(rt),
            Err(err) => {
                let _ = std::fs::remove_dir_all(&tenant_dir);
                return Err(format!("启动租户运行时失败: {err}"));
            }
        };

        // 开放或锁定初始 OAuth 配对窗口
        match input.open_pairing_minutes {
            Some(0) => {
                let _ = rt.state.oauth.lock_pairing();
            }
            Some(mins) => {
                let clamped = mins.clamp(1, 120);
                let _ = rt.state.oauth.open_pairing_window(Some(clamped * 60_000));
            }
            None => {
                let _ = rt.state.oauth.open_pairing_window(Some(15 * 60_000));
            }
        }

        let clean_base = base_url.trim_end_matches('/');
        let remote_url = format!("{clean_base}/t/{slug}");
        let mcp_url = format!("{remote_url}/mcp");

        let pair_code_val = if input.issue_pair_code {
            let pv = rt.state.node_hub.issue_pair_code_with_dist(
                &remote_url,
                Some(rec.label.clone()),
                !self.disable_node_dist,
            );
            Some(serde_json::to_value(pv).unwrap_or_else(|_| json!({})))
        } else {
            None
        };

        {
            let mut recs = self.records.write().await;
            recs.insert(slug.clone(), rec.clone());
            if let Err(err) = self.persist_index(&recs) {
                recs.remove(&slug);
                rt.shutdown_resources();
                drop(rt);
                let _ = std::fs::remove_dir_all(&tenant_dir);
                return Err(err);
            }
        }
        self.runtimes
            .write()
            .await
            .insert(slug.clone(), Arc::clone(&rt));

        self.root_logs.info(
            "tenant.created",
            &[
                ("slug", json!(slug)),
                ("ingressMode", json!(ingress_mode.as_str())),
            ],
        );

        let summary = self.build_summary(&rec, clean_base).await;
        Ok(json!({
            "ok": true,
            "tenant": summary,
            "credentials": {
                "serverUrl": clean_base,
                "username": slug,
                "password": plain_password,
                "mcpUrl": mcp_url,
                "mcpToken": mcp_token,
                "remoteUrl": remote_url,
                "remoteAdminToken": remote_admin_token,
            },
            "pairCode": pair_code_val,
        }))
    }

    pub async fn update_tenant(
        &self,
        slug: &str,
        input: UpdateTenantInput,
        base_url: &str,
    ) -> Result<Value, String> {
        let _guard = self.write_lock.lock().await;
        let mut rec = {
            let recs = self.records.read().await;
            recs.get(slug)
                .cloned()
                .ok_or_else(|| format!("租户空间不存在: {slug}"))?
        };

        if let Some(lbl) = input.label {
            let t = lbl.trim();
            if !t.is_empty() {
                rec.label = t.chars().take(64).collect();
            }
        }
        if let Some(note_opt) = input.note {
            rec.note = note_opt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(200).collect());
        }

        let prev_enabled = rec.enabled;
        if let Some(en) = input.enabled {
            rec.enabled = en;
        }
        rec.updated_at = now_ms();

        // 若变更 ingressMode，写回该租户 config.json 与内存配置
        if let Some(next_ingress) = input.ingress_mode {
            let cfg_path = self.tenant_dir(slug).join("config.json");
            let runtime_opt = self.runtimes.read().await.get(slug).cloned();
            if let Some(rt) = runtime_opt {
                let _wl = rt.state.config_write_lock.lock().await;
                let mut cfg = rt.state.config.write().await;
                let mut next = cfg.clone();
                next.ingress_mode = next_ingress;
                save_config_to_path(&cfg_path, &next)?;
                *cfg = next;
            } else {
                let mut cfg = load_config_from_path_without_env(&cfg_path)?;
                cfg.ingress_mode = next_ingress;
                save_config_to_path(&cfg_path, &cfg)?;
            }
        }

        // 处理启停状态切换
        if prev_enabled && !rec.enabled {
            if let Some(old_rt) = self.runtimes.write().await.remove(slug) {
                old_rt.shutdown_resources();
            }
        } else if !prev_enabled && rec.enabled {
            let new_rt = self.boot_tenant_runtime(slug).await?;
            self.runtimes
                .write()
                .await
                .insert(slug.to_string(), Arc::new(new_rt));
        }

        {
            let mut recs = self.records.write().await;
            recs.insert(slug.to_string(), rec.clone());
            self.persist_index(&recs)?;
        }

        self.root_logs.info(
            "tenant.updated",
            &[("slug", json!(slug)), ("enabled", json!(rec.enabled))],
        );

        let summary = self.build_summary(&rec, base_url).await;
        Ok(json!({ "ok": true, "tenant": summary }))
    }

    pub async fn set_tenant_pairing(
        &self,
        slug: &str,
        open: bool,
        minutes: Option<u64>,
        base_url: &str,
    ) -> Result<Value, String> {
        let rec = self
            .records
            .read()
            .await
            .get(slug)
            .cloned()
            .ok_or_else(|| format!("租户空间不存在: {slug}"))?;
        let rt = self
            .runtimes
            .read()
            .await
            .get(slug)
            .cloned()
            .ok_or_else(|| format!("租户空间 \"{slug}\" 当前已停用，请先启用后再操作配对窗口"))?;

        let pairing = if open {
            let mins = minutes.unwrap_or(15).clamp(1, 120);
            rt.state.oauth.open_pairing_window(Some(mins * 60_000))
        } else {
            rt.state.oauth.lock_pairing()
        };

        self.root_logs.info(
            "tenant.pairing",
            &[
                ("slug", json!(slug)),
                ("action", json!(if open { "open" } else { "lock" })),
            ],
        );
        let summary = self.build_summary(&rec, base_url).await;
        Ok(json!({
            "ok": true,
            "tenant": summary,
            "pairing": pairing,
        }))
    }

    pub async fn issue_tenant_pair_code(
        &self,
        slug: &str,
        preset_label: Option<String>,
        base_url: &str,
    ) -> Result<Value, String> {
        let rec = self
            .records
            .read()
            .await
            .get(slug)
            .cloned()
            .ok_or_else(|| format!("租户空间不存在: {slug}"))?;
        let rt = self
            .runtimes
            .read()
            .await
            .get(slug)
            .cloned()
            .ok_or_else(|| format!("租户空间 \"{slug}\" 当前已停用，请先启用后再签发节点配对码"))?;

        let clean_base = base_url.trim_end_matches('/');
        let tenant_hub_url = format!("{clean_base}/t/{slug}");
        let label = preset_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| Some(rec.label.clone()));
        let pair_view = rt.state.node_hub.issue_pair_code_with_dist(
            &tenant_hub_url,
            label,
            !self.disable_node_dist,
        );
        self.root_logs
            .info("tenant.pair_code_issued", &[("slug", json!(slug))]);
        Ok(serde_json::to_value(pair_view).unwrap_or_else(|_| json!({})))
    }

    pub async fn rotate_tenant_tokens(
        &self,
        slug: &str,
        rotate_mcp: bool,
        rotate_remote: bool,
        revoke_oauth: bool,
        base_url: &str,
    ) -> Result<Value, String> {
        if !rotate_mcp && !rotate_remote {
            return Err("至少需要轮换 MCP 令牌或远程管理令牌之一".to_string());
        }
        let _guard = self.write_lock.lock().await;
        let rec = self
            .records
            .read()
            .await
            .get(slug)
            .cloned()
            .ok_or_else(|| format!("租户空间不存在: {slug}"))?;

        let new_mcp = rotate_mcp.then(|| random_token_b64url("nxm_"));
        let new_remote = rotate_remote.then(|| random_token_b64url("nxr_"));
        let cfg_path = self.tenant_dir(slug).join("config.json");

        let runtime_opt = self.runtimes.read().await.get(slug).cloned();
        let (final_mcp_present, final_remote_present) = if let Some(ref rt) = runtime_opt {
            let _wl = rt.state.config_write_lock.lock().await;
            let mut cfg = rt.state.config.write().await;
            let mut next = cfg.clone();
            if let Some(ref m) = new_mcp {
                next.token = m.clone();
            }
            if let Some(ref r) = new_remote {
                next.remote_admin_token = Some(r.clone());
            }
            save_config_to_path(&cfg_path, &next)?;
            let secrets = collect_config_secrets(&next);
            rt.state.history_db.set_secrets(secrets.clone());
            rt.state.logs.update_config(next.log_level, secrets);
            if let Some(ref rat) = next.remote_admin_token {
                rt.state.logs.add_pinned_secret(rat.clone());
            }
            *cfg = next;
            drop(cfg);
            if revoke_oauth {
                let _ = rt.state.oauth.revoke_all();
                let _ = rt.state.sessions.revoke_all();
                rt.state.approvals.clear_all_grants();
                rt.state.media_store.clear();
            }
            (new_mcp.clone(), new_remote.clone())
        } else {
            let mut cfg = load_config_from_path_without_env(&cfg_path)?;
            if let Some(ref m) = new_mcp {
                cfg.token = m.clone();
            }
            if let Some(ref r) = new_remote {
                cfg.remote_admin_token = Some(r.clone());
            }
            save_config_to_path(&cfg_path, &cfg)?;
            (new_mcp.clone(), new_remote.clone())
        };

        self.root_logs.warn(
            "tenant.tokens_rotated",
            &[
                ("slug", json!(slug)),
                ("rotateMcp", json!(rotate_mcp)),
                ("rotateRemote", json!(rotate_remote)),
                ("revokeOAuth", json!(revoke_oauth)),
            ],
        );

        let clean_base = base_url.trim_end_matches('/');
        let remote_url = format!("{clean_base}/t/{slug}");
        let mcp_url = format!("{remote_url}/mcp");
        let summary = self.build_summary(&rec, clean_base).await;

        Ok(json!({
            "ok": true,
            "tenant": summary,
            "credentials": {
                "mcpUrl": mcp_url,
                "mcpToken": final_mcp_present,
                "remoteUrl": remote_url,
                "remoteAdminToken": final_remote_present,
            }
        }))
    }

    /// 统一登录接口调用：按用户名匹配启用中的租户空间并在阻塞线程池做恒定时间密码校验。
    /// 返回 `(ran_pbkdf2, login_payload)`，确保调用方精确执行一次 PBKDF2，杜绝用户名枚举耗时侧信道。
    pub async fn authenticate_tenant_login(
        &self,
        raw_username: &str,
        password: &str,
        root_origin: &str,
    ) -> (bool, Option<Value>) {
        let slug = raw_username.trim().to_ascii_lowercase();
        let Some(rt) = self.runtimes.read().await.get(&slug).cloned() else {
            return (false, None);
        };
        let (stored_hash, session_token) = {
            let cfg = rt.state.config.read().await;
            let Some(h) = cfg.admin_password_hash.clone() else {
                return (false, None);
            };
            let Some(tok) = cfg
                .validated_remote_admin_token()
                .ok()
                .flatten()
                .map(String::from)
            else {
                return (false, None);
            };
            (h, tok)
        };
        if !crate::auth::verify_password_async(password.to_string(), stored_hash).await {
            return (true, None);
        }
        let clean_origin = root_origin.trim_end_matches('/');
        let space_url = format!("{clean_origin}/t/{slug}");
        let mcp_url = format!("{space_url}/mcp");
        (
            true,
            Some(json!({
                "ok": true,
                "role": "user",
                "username": slug,
                "tenantSlug": slug,
                "spaceUrl": space_url,
                "mcpUrl": mcp_url,
                "sessionToken": session_token,
            })),
        )
    }

    /// 管理员重置指定租户登录密码（同时轮换内部会话令牌，立即踢出旧设备登录态；可选同步吊销 OAuth）。
    pub async fn reset_tenant_password(
        &self,
        slug: &str,
        new_password: Option<String>,
        revoke_oauth: bool,
        base_url: &str,
    ) -> Result<Value, String> {
        let _guard = self.write_lock.lock().await;
        let rec = self
            .records
            .read()
            .await
            .get(slug)
            .cloned()
            .ok_or_else(|| format!("租户空间不存在: {slug}"))?;

        let plain_password = match new_password.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(pw) => {
                crate::auth::validate_password_for_user(pw, Some(slug))?;
                pw.to_string()
            }
            None => crate::auth::generate_random_password(),
        };
        let password_hash = crate::auth::hash_password_async(plain_password.clone()).await;
        let new_remote = random_token_b64url("nxr_");
        let cfg_path = self.tenant_dir(slug).join("config.json");

        let runtime_opt = self.runtimes.read().await.get(slug).cloned();
        if let Some(ref rt) = runtime_opt {
            let _wl = rt.state.config_write_lock.lock().await;
            let mut cfg = rt.state.config.write().await;
            let mut next = cfg.clone();
            next.admin_username = Some(slug.to_string());
            next.admin_password_hash = Some(password_hash);
            next.remote_admin_token = Some(new_remote.clone());
            save_config_to_path(&cfg_path, &next)?;
            let secrets = collect_config_secrets(&next);
            rt.state.history_db.set_secrets(secrets.clone());
            rt.state.logs.update_config(next.log_level, secrets);
            rt.state.logs.add_pinned_secret(new_remote.clone());
            *cfg = next;
            drop(cfg);
            if revoke_oauth {
                let _ = rt.state.oauth.revoke_all();
                let _ = rt.state.sessions.revoke_all();
                rt.state.approvals.clear_all_grants();
                rt.state.media_store.clear();
            }
        } else {
            let mut cfg = load_config_from_path_without_env(&cfg_path)?;
            cfg.admin_username = Some(slug.to_string());
            cfg.admin_password_hash = Some(password_hash);
            cfg.remote_admin_token = Some(new_remote.clone());
            save_config_to_path(&cfg_path, &cfg)?;
        }

        self.root_logs.warn(
            "tenant.password_reset",
            &[
                ("slug", json!(slug)),
                ("revokeOAuth", json!(revoke_oauth)),
            ],
        );

        let clean_base = base_url.trim_end_matches('/');
        let remote_url = format!("{clean_base}/t/{slug}");
        let mcp_url = format!("{remote_url}/mcp");
        let summary = self.build_summary(&rec, clean_base).await;

        Ok(json!({
            "ok": true,
            "tenant": summary,
            "credentials": {
                "serverUrl": clean_base,
                "username": slug,
                "password": plain_password,
                "mcpUrl": mcp_url,
                "remoteUrl": remote_url,
                "remoteAdminToken": new_remote,
            }
        }))
    }

    pub async fn delete_tenant(&self, slug: &str) -> Result<bool, String> {
        let _guard = self.write_lock.lock().await;
        let existed = {
            let mut recs = self.records.write().await;
            let removed = recs.remove(slug).is_some();
            if removed {
                self.persist_index(&recs)?;
            }
            removed
        };
        if !existed {
            return Ok(false);
        }

        if let Some(rt) = self.runtimes.write().await.remove(slug) {
            rt.shutdown_resources();
            drop(rt);
        }

        let dir = self.tenant_dir(slug);
        if dir.exists() {
            let _ = tokio::task::spawn_blocking(move || {
                remove_dir_with_retries(&dir);
            })
            .await;
        }

        self.root_logs
            .warn("tenant.deleted", &[("slug", json!(slug))]);
        Ok(true)
    }

    pub async fn sweep_idle_all(&self) {
        let list: Vec<Arc<LoadedTenant>> = self.runtimes.read().await.values().cloned().collect();
        for rt in list {
            rt.state.sessions.sweep_idle();
        }
    }

    pub async fn sweep_lifecycle_all(&self) {
        let list: Vec<Arc<LoadedTenant>> = self.runtimes.read().await.values().cloned().collect();
        for rt in list {
            let _ = rt.service_ctrl.execute_lifecycle_sweep(None).await;
        }
    }

    pub async fn shutdown_all(&self) {
        let drained: Vec<Arc<LoadedTenant>> = {
            let mut map = self.runtimes.write().await;
            map.drain().map(|(_, v)| v).collect()
        };
        for rt in drained {
            rt.shutdown_resources();
        }
    }
}

fn remove_dir_with_retries(dir: &Path) {
    for attempt in 0..6 {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return,
            Err(_) if attempt < 5 => {
                std::thread::sleep(Duration::from_millis(60));
            }
            Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_tenant_slug_enforces_safe_format_and_reserved_names() {
        assert_eq!(validate_tenant_slug("alice").unwrap(), "alice");
        assert_eq!(validate_tenant_slug("Team-01_a").unwrap(), "team-01_a");
        assert!(validate_tenant_slug("a").is_err());
        assert!(validate_tenant_slug("-alice").is_err());
        assert!(validate_tenant_slug("alice/bob").is_err());
        assert!(validate_tenant_slug("../etc").is_err());
        assert!(validate_tenant_slug("alice.bob").is_err());
        assert!(validate_tenant_slug("admin").is_err());
        assert!(validate_tenant_slug("mcp").is_err());
        assert!(validate_tenant_slug("tenants").is_err());
    }

    #[test]
    fn extract_tenant_route_handles_direct_and_rfc_well_known_paths() {
        assert_eq!(
            extract_tenant_route("/t/alice/mcp"),
            Some(ExtractedTenantRoute {
                slug: "alice".to_string(),
                inner_pathname: "/mcp".to_string(),
            })
        );
        assert_eq!(
            extract_tenant_route("/t/alice/api/status"),
            Some(ExtractedTenantRoute {
                slug: "alice".to_string(),
                inner_pathname: "/api/status".to_string(),
            })
        );
        assert_eq!(
            extract_tenant_route("/.well-known/oauth-protected-resource/t/alice/mcp"),
            Some(ExtractedTenantRoute {
                slug: "alice".to_string(),
                inner_pathname: "/.well-known/oauth-protected-resource".to_string(),
            })
        );
        assert_eq!(
            extract_tenant_route("/.well-known/oauth-authorization-server/t/alice"),
            Some(ExtractedTenantRoute {
                slug: "alice".to_string(),
                inner_pathname: "/.well-known/oauth-authorization-server".to_string(),
            })
        );
        assert_eq!(
            extract_tenant_route("/.well-known/openid-configuration/t/alice"),
            Some(ExtractedTenantRoute {
                slug: "alice".to_string(),
                inner_pathname: "/.well-known/oauth-authorization-server".to_string(),
            })
        );
        assert_eq!(extract_tenant_route("/mcp"), None);
        assert_eq!(
            extract_tenant_route("/.well-known/oauth-protected-resource"),
            None
        );
        assert_eq!(
            extract_tenant_route("/.well-known/oauth-protected-resource/t/alice/evil"),
            None
        );
    }
}
