//! 多节点控制面与数据面中枢（`NodeHub`）：
//! - 控制面：反向 WebSocket `GET /node/ws`（15s 心跳 RTT、请求多路复用、断线自动取消）；
//! - 零摩擦配对：跨网一次性配对码 `POST /node/pair`（`nxp1_...`）与局域网免码敲门 `POST /node/knock`；
//! - 数据面：零磁盘落盘 HTTP 字节流直通管道 `POST | GET /node/stream/:ticket`（原生 TCP 背压）。

mod lan_discovery;
mod pairing;
mod stream_proxy;
mod types;
mod ws_handler;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use nexus_executor::PathGrant;
use nexus_executor::wire::HubToNodeFrame;
use serde_json::{Value, json};
use tokio::sync::RwLock;

use crate::config::{AppConfig, NodeConfig, save_config_to_path};
use crate::log_store::LogStore;
use crate::oauth::now_ms;

use self::types::{HEARTBEAT_INTERVAL_SECS, KnockStatus};

pub use lan_discovery::detect_lan_ipv4_urls;
pub use stream_proxy::wrap_upload_body_with_ack;
pub use types::{IncomingUploadStream, KnockViewItem, NodeHub, NodeViewItem, PairCodeView};

impl NodeHub {
    pub fn new(
        config: Arc<RwLock<AppConfig>>,
        config_path: PathBuf,
        config_write_lock: Arc<tokio::sync::Mutex<()>>,
        logs: Arc<LogStore>,
    ) -> Arc<Self> {
        let hub = Arc::new(Self {
            config,
            config_path,
            config_write_lock,
            logs,
            next_conn_seq: AtomicU64::new(1),
            next_req_id: AtomicU64::new(1),
            pre_hello_conns: Arc::new(AtomicUsize::new(0)),
            conns: Mutex::new(HashMap::new()),
            pending_rpcs: Mutex::new(HashMap::new()),
            pair_codes: Mutex::new(Vec::new()),
            pair_failures: Mutex::new(HashMap::new()),
            knocks: Mutex::new(HashMap::new()),
            upload_tickets: Mutex::new(HashMap::new()),
            download_tickets: Mutex::new(HashMap::new()),
            stream_ready_waiters: Mutex::new(HashMap::new()),
            stream_done_waiters: Mutex::new(HashMap::new()),
        });
        Self::spawn_heartbeat_loop(Arc::downgrade(&hub));
        hub
    }

    fn spawn_heartbeat_loop(hub_weak: Weak<Self>) {
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(HEARTBEAT_INTERVAL_SECS)).await;
                let Some(hub) = hub_weak.upgrade() else {
                    break;
                };
                let ts = now_ms();
                if let Ok(conns) = hub.conns.lock() {
                    for conn in conns.values() {
                        let _ = conn.try_send_frame(HubToNodeFrame::Ping { ts });
                    }
                }
                hub.prune_expired_ephemeral(ts);
            }
        });
    }

    /// 主动断开当前所有已连接的远端节点 WebSocket（用于租户停用/删除或主控关停）。
    pub fn disconnect_all(&self) {
        if let Ok(mut conns) = self.conns.lock() {
            for (_, conn) in conns.drain() {
                let _ = conn.close_tx.send(true);
            }
        }
        if let Ok(mut codes) = self.pair_codes.lock() {
            codes.clear();
        }
        if let Ok(mut knocks) = self.knocks.lock() {
            knocks.clear();
        }
    }

    pub(super) fn prune_expired_ephemeral(&self, now: u64) {
        if let Ok(mut codes) = self.pair_codes.lock() {
            codes.retain(|c| c.expires_at > now);
        }
        if let Ok(mut fails) = self.pair_failures.lock() {
            let cutoff = now.saturating_sub(60_000);
            fails.retain(|_, v| {
                v.retain(|&ts| ts > cutoff);
                !v.is_empty()
            });
        }
        if let Ok(mut knocks) = self.knocks.lock() {
            knocks.retain(|_, k| k.expires_at > now);
        }
        if let Ok(mut up) = self.upload_tickets.lock() {
            up.retain(|_, t| t.expires_at > now);
        }
        if let Ok(mut down) = self.download_tickets.lock() {
            down.retain(|_, t| t.expires_at > now);
        }
        if let Ok(mut rw) = self.stream_ready_waiters.lock() {
            rw.retain(|_, w| w.expires_at > now);
        }
        if let Ok(mut dw) = self.stream_done_waiters.lock() {
            dw.retain(|_, w| !w.lease.is_expired(now));
        }
    }

    pub fn online_count(&self) -> usize {
        self.conns.lock().map(|c| c.len()).unwrap_or(0)
    }

    pub fn pending_knock_count(&self) -> usize {
        let now = now_ms();
        self.knocks
            .lock()
            .map(|m| {
                m.values()
                    .filter(|k| k.expires_at > now && matches!(k.status, KnockStatus::Pending))
                    .count()
            })
            .unwrap_or(0)
    }

    pub fn is_node_online(&self, node_id: &str) -> bool {
        if node_id == "local" {
            return true;
        }
        self.conns
            .lock()
            .map(|c| c.contains_key(node_id))
            .unwrap_or(false)
    }

    pub fn get_online_node_shell(&self, node_id: &str) -> Option<String> {
        self.conns
            .lock()
            .ok()
            .and_then(|c| c.get(node_id).map(|n| n.shell.clone()))
    }

    pub fn get_online_node_os(&self, node_id: &str) -> Option<String> {
        self.conns
            .lock()
            .ok()
            .and_then(|c| c.get(node_id).map(|n| n.os.clone()))
    }

    pub async fn list_nodes_and_knocks(&self) -> (Vec<NodeViewItem>, Vec<KnockViewItem>) {
        let cfg = self.config.read().await;
        let now = now_ms();
        let mut views = Vec::with_capacity(cfg.nodes.len());

        {
            let conns_guard = self.conns.lock().ok();
            for node_cfg in cfg.nodes.values() {
                let conn = conns_guard.as_ref().and_then(|m| m.get(&node_cfg.id));
                if let Some(c) = conn {
                    let rtt = c.rtt_ms.load(Ordering::Relaxed);
                    views.push(NodeViewItem {
                        id: node_cfg.id.clone(),
                        label: node_cfg.label.clone(),
                        online: true,
                        hostname: Some(c.hostname.clone()),
                        os: Some(c.os.clone()),
                        arch: Some(c.arch.clone()),
                        version: Some(c.version.clone()),
                        shell: Some(c.shell.clone()),
                        remote_ip: c.remote_ip.clone(),
                        connected_at: Some(c.connected_at),
                        last_seen_at: Some(c.last_seen_at.load(Ordering::Relaxed)),
                        rtt_ms: if rtt > 0 { Some(rtt) } else { None },
                        restricted: node_cfg.restricted,
                        grants: node_cfg.grants.clone(),
                        active_jobs: c.active_jobs.load(Ordering::Relaxed),
                    });
                } else {
                    views.push(NodeViewItem {
                        id: node_cfg.id.clone(),
                        label: node_cfg.label.clone(),
                        online: false,
                        hostname: node_cfg.hostname.clone(),
                        os: node_cfg.os.clone(),
                        arch: node_cfg.arch.clone(),
                        version: None,
                        shell: None,
                        remote_ip: None,
                        connected_at: None,
                        last_seen_at: node_cfg.last_seen_at,
                        rtt_ms: None,
                        restricted: node_cfg.restricted,
                        grants: node_cfg.grants.clone(),
                        active_jobs: 0,
                    });
                }
            }
        }

        let mut knocks = Vec::new();
        if let Ok(mut kmap) = self.knocks.lock() {
            kmap.retain(|_, k| k.expires_at > now);
            for k in kmap.values() {
                if matches!(k.status, KnockStatus::Pending) {
                    knocks.push(KnockViewItem {
                        id: k.id.clone(),
                        hostname: k.hostname.clone(),
                        os: k.os.clone(),
                        arch: k.arch.clone(),
                        remote_ip: k.remote_ip.clone(),
                        requested_label: k.requested_label.clone(),
                        created_at: k.created_at,
                        expires_at: k.expires_at,
                    });
                }
            }
        }
        knocks.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        (views, knocks)
    }

    pub async fn update_node_settings(
        &self,
        node_id: &str,
        label: Option<String>,
        restricted: Option<bool>,
        grants: Option<Vec<PathGrant>>,
    ) -> Result<NodeConfig, String> {
        let updated = {
            let _write_lock = self.config_write_lock.lock().await;
            let mut cfg = self.config.write().await;
            let Some(node) = cfg.nodes.get_mut(node_id) else {
                return Err(format!("设备节点不存在: {node_id}"));
            };
            if let Some(lbl) = label.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
                node.label = lbl;
            }
            if let Some(r) = restricted {
                node.restricted = r;
            }
            if let Some(g) = grants {
                node.grants = g;
            }
            let snapshot = node.clone();
            save_config_to_path(&self.config_path, &cfg)?;
            snapshot
        };

        // 实时向在线节点推送最新白名单策略
        if let Ok(conns) = self.conns.lock()
            && let Some(conn) = conns.get(node_id)
        {
            let _ = conn.try_send_frame(HubToNodeFrame::GrantsSync {
                restricted: updated.restricted,
                grants: updated.grants.clone(),
            });
        }
        self.logs.info(
            "node.updated",
            &[
                ("node_id", json!(node_id)),
                ("restricted", json!(updated.restricted)),
                ("grants", json!(updated.grants.len())),
            ],
        );
        Ok(updated)
    }

    /// 确保目标目录已被节点白名单覆盖（若节点处于受限模式且尚未覆盖该目录，则自动追加并实时推送 `GrantsSync`）。
    /// 返回 `Ok(true)` 表示本次新增或放宽了授权，`Ok(false)` 表示原本已覆盖或节点未限制。
    pub async fn ensure_path_granted(
        &self,
        node_id: &str,
        raw_path: &str,
        readonly: bool,
    ) -> Result<bool, String> {
        let target_norm = normalize_grant_compare_path(raw_path);
        if target_norm.is_empty() {
            return Ok(false);
        }

        let updated_opt = {
            let _write_lock = self.config_write_lock.lock().await;
            let mut cfg = self.config.write().await;
            let Some(node) = cfg.nodes.get_mut(node_id) else {
                return Err(format!("设备节点不存在: {node_id}"));
            };
            if !node.restricted {
                return Ok(false);
            }
            let already_covered = node.grants.iter().any(|g| {
                (!g.readonly || readonly)
                    && path_is_covered_by_grant(&target_norm, &normalize_grant_compare_path(&g.path))
            });
            if already_covered {
                return Ok(false);
            }
            // 若已有完全同路径的只读授权且本次需要读写，则原地升级为读写，避免重复项
            let mut upgraded = false;
            if !readonly {
                for g in &mut node.grants {
                    if normalize_grant_compare_path(&g.path) == target_norm && g.readonly {
                        g.readonly = false;
                        upgraded = true;
                        break;
                    }
                }
            }
            if !upgraded {
                node.grants.push(PathGrant {
                    path: raw_path.to_string(),
                    readonly,
                    label: None,
                });
            }
            let snapshot = node.clone();
            save_config_to_path(&self.config_path, &cfg)?;
            Some(snapshot)
        };

        if let Some(updated) = updated_opt {
            if let Ok(conns) = self.conns.lock()
                && let Some(conn) = conns.get(node_id)
            {
                let _ = conn.try_send_frame(HubToNodeFrame::GrantsSync {
                    restricted: updated.restricted,
                    grants: updated.grants.clone(),
                });
            }
            self.logs.info(
                "node.auto_granted_path",
                &[
                    ("node_id", json!(node_id)),
                    ("path", json!(raw_path)),
                    ("readonly", json!(readonly)),
                ],
            );
            return Ok(true);
        }
        Ok(false)
    }

    pub async fn remove_node(&self, node_id: &str) -> Result<bool, String> {
        let existed = {
            let _write_lock = self.config_write_lock.lock().await;
            let mut cfg = self.config.write().await;
            let removed = cfg.nodes.remove(node_id).is_some();
            if removed {
                save_config_to_path(&self.config_path, &cfg)?;
            }
            removed
        };
        if existed {
            if let Ok(mut conns) = self.conns.lock()
                && let Some(old_conn) = conns.remove(node_id)
            {
                let _ = old_conn.close_tx.send(true);
            }
            self.logs.warn("node.removed", &[("node_id", json!(node_id))]);
        }
        Ok(existed)
    }
}

fn normalize_grant_compare_path(raw: &str) -> String {
    let unified = raw.trim().replace('\\', "/");
    if unified == "/" {
        return "/".to_string();
    }
    let trimmed = unified.trim_end_matches('/');
    // Windows 盘符路径不区分大小写（如 D:/Github 与 d:/github）
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_string()
    }
}

fn path_is_covered_by_grant(target_norm: &str, grant_norm: &str) -> bool {
    if grant_norm.is_empty() {
        return false;
    }
    if grant_norm == "/" {
        return target_norm.starts_with('/');
    }
    if target_norm == grant_norm {
        return true;
    }
    target_norm
        .strip_prefix(grant_norm)
        .is_some_and(|rest| rest.starts_with('/'))
}

pub(super) fn json_status(status: StatusCode, val: &Value) -> Response {
    let body = serde_json::to_vec(val).unwrap_or_default();
    let mut resp = (status, body).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}
