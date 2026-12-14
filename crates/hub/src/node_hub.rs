//! 多节点控制面与数据面中枢（`NodeHub`）：
//! - 控制面：反向 WebSocket `GET /node/ws`（15s 心跳 RTT、请求多路复用、断线自动取消）；
//! - 零摩擦配对：跨网一次性配对码 `POST /node/pair`（`nxp1_...`）与局域网免码敲门 `POST /node/knock`；
//! - 数据面：零磁盘落盘 HTTP 字节流直通管道 `POST | GET /node/stream/:ticket`（原生 TCP 背压）。

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use nexus_executor::PathGrant;
use nexus_executor::wire::{
    HubToNodeFrame, KnockPollRequest, KnockPollResponse, KnockStartRequest, KnockStartResponse,
    NodeToHubFrame, PairRedeemRequest, PairRedeemResponse, StreamDirection, decode_pair_code,
    encode_pair_code, hub_http_to_ws_url,
};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::{RwLock, mpsc, oneshot, watch};

use crate::config::{AppConfig, NodeConfig, save_config_to_path};
use crate::ingress::{extract_client_ip, is_lan_direct_request};
use crate::log_store::LogStore;
use crate::oauth::{now_ms, random_token_b64url, safe_equal, sha256_hex, stealth_404_response};

const PAIR_CODE_TTL_MS: u64 = 10 * 60 * 1000;
const KNOCK_TTL_MS: u64 = 5 * 60 * 1000;
const STREAM_TICKET_TTL_MS: u64 = 120_000;
const HEARTBEAT_INTERVAL_SECS: u64 = 15;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeViewItem {
    pub id: String,
    pub label: String,
    pub online: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_ip: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connected_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u64>,
    pub restricted: bool,
    pub grants: Vec<PathGrant>,
    pub active_jobs: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnockViewItem {
    pub id: String,
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub remote_ip: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_label: Option<String>,
    pub created_at: u64,
    pub expires_at: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairCodeView {
    pub code: String,
    pub hub_url: String,
    pub expires_at: u64,
    pub install_win: String,
    pub install_unix: String,
    pub download_url: String,
    pub command_win: String,
    pub command_unix: String,
}

struct PendingPairCode {
    secret_hash: String,
    hub_url: String,
    preset_label: Option<String>,
    expires_at: u64,
}

enum KnockStatus {
    Pending,
    Approved {
        node_id: String,
        label: String,
        node_token: String,
        hub_url: String,
        ws_url: String,
    },
    Rejected,
}

struct KnockRecord {
    id: String,
    poll_secret_hash: String,
    hostname: String,
    os: String,
    arch: String,
    remote_ip: String,
    requested_label: Option<String>,
    lan_hub_url: Option<String>,
    created_at: u64,
    expires_at: u64,
    status: KnockStatus,
}

struct ConnectedNode {
    conn_seq: u64,
    tx: mpsc::UnboundedSender<HubToNodeFrame>,
    close_tx: watch::Sender<bool>,
    hostname: String,
    os: String,
    arch: String,
    version: String,
    shell: String,
    remote_ip: Option<String>,
    connected_at: u64,
    last_seen_at: AtomicU64,
    rtt_ms: AtomicU64,
    active_jobs: AtomicUsize,
}

struct PendingRpc {
    node_id: String,
    conn_seq: u64,
    tx: oneshot::Sender<Value>,
}

struct StreamWaiter {
    node_id: String,
    conn_seq: u64,
    expires_at: u64,
    tx: oneshot::Sender<NodeToHubFrame>,
}

pub struct IncomingUploadStream {
    pub content_length: Option<u64>,
    pub body: Body,
    pub done_ack: oneshot::Sender<Result<(), String>>,
}

struct UploadTicketSlot {
    node_id: String,
    conn_seq: u64,
    expires_at: u64,
    handoff_tx: oneshot::Sender<IncomingUploadStream>,
}

struct DownloadTicketSlot {
    node_id: String,
    conn_seq: u64,
    expires_at: u64,
    content_length: Option<u64>,
    body: Body,
}

pub struct NodeHub {
    config: Arc<RwLock<AppConfig>>,
    config_path: PathBuf,
    config_write_lock: Arc<tokio::sync::Mutex<()>>,
    logs: Arc<LogStore>,
    next_conn_seq: AtomicU64,
    next_req_id: AtomicU64,
    conns: Mutex<HashMap<String, Arc<ConnectedNode>>>,
    pending_rpcs: Mutex<HashMap<u64, PendingRpc>>,
    pair_codes: Mutex<Vec<PendingPairCode>>,
    pair_failures: Mutex<HashMap<String, Vec<u64>>>,
    knocks: Mutex<HashMap<String, KnockRecord>>,
    upload_tickets: Mutex<HashMap<String, UploadTicketSlot>>,
    download_tickets: Mutex<HashMap<String, DownloadTicketSlot>>,
    stream_ready_waiters: Mutex<HashMap<String, StreamWaiter>>,
    stream_done_waiters: Mutex<HashMap<String, StreamWaiter>>,
}

struct TicketCleanupGuard<'a> {
    hub: &'a NodeHub,
    ticket: String,
    keep_done_waiter: bool,
    disarmed: bool,
}

impl Drop for TicketCleanupGuard<'_> {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        if self.keep_done_waiter {
            if let Ok(mut up) = self.hub.upload_tickets.lock() {
                up.remove(&self.ticket);
            }
            if let Ok(mut down) = self.hub.download_tickets.lock() {
                down.remove(&self.ticket);
            }
            if let Ok(mut rw) = self.hub.stream_ready_waiters.lock() {
                rw.remove(&self.ticket);
            }
        } else {
            self.hub.cleanup_ticket(&self.ticket);
        }
    }
}

/// 当调用方超时或放弃等待时，若远端请求仍在途则自动补发 `Cancel` 控制帧。
struct RpcCancelOnDrop<'a> {
    hub: &'a NodeHub,
    node_id: String,
    req_id: u64,
    completed: bool,
}

impl Drop for RpcCancelOnDrop<'_> {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        let still_pending = self
            .hub
            .pending_rpcs
            .lock()
            .ok()
            .and_then(|mut m| m.remove(&self.req_id))
            .is_some();
        if still_pending
            && let Ok(conns) = self.hub.conns.lock()
            && let Some(conn) = conns.get(&self.node_id)
        {
            let _ = conn.tx.send(HubToNodeFrame::Cancel {
                req_id: self.req_id,
            });
        }
    }
}

fn sanitize_node_slug(raw: &str) -> String {
    let mut slug = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if (ch == '-' || ch == '_' || ch == ' ') && !slug.ends_with('_') && !slug.is_empty()
        {
            slug.push('_');
        }
        if slug.len() >= 16 {
            break;
        }
    }
    let trimmed = slug.trim_matches('_');
    if trimmed.is_empty() {
        "dev".to_string()
    } else {
        trimmed.to_string()
    }
}

fn allocate_unique_node_id(existing: &std::collections::BTreeMap<String, NodeConfig>, base_hint: &str) -> String {
    let slug = sanitize_node_slug(base_hint);
    let candidate = format!("node_{slug}");
    if candidate != "local" && !existing.contains_key(&candidate) {
        return candidate;
    }
    for n in 2..1000 {
        let next = format!("node_{slug}_{n}");
        if !existing.contains_key(&next) {
            return next;
        }
    }
    let rand_tail = &sha256_hex(&random_token_b64url(""))[..6];
    format!("node_{slug}_{rand_tail}")
}

fn is_usable_lan_ipv4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    if v4.is_loopback()
        || v4.is_unspecified()
        || v4.is_link_local()
        || v4.is_multicast()
        || v4.is_broadcast()
    {
        return false;
    }
    // 排除 Clash / Mihomo / Sing-box TUN 虚拟网卡 fake-ip 基准网段 (198.18.0.0/15)
    if o[0] == 198 && (o[1] == 18 || o[1] == 19) {
        return false;
    }
    // 排除 CGNAT / Tailscale 虚拟地址 (100.64.0.0/10)，避免局域网免码接入误拿组网虚拟 IP
    if o[0] == 100 && (64..=127).contains(&o[1]) {
        return false;
    }
    true
}

fn lan_ipv4_rank(v4: Ipv4Addr, is_route_hit: bool) -> u8 {
    let o = v4.octets();
    let is_dot_one = o[3] == 1;
    if o[0] == 192 && o[1] == 168 {
        return match (is_route_hit, is_dot_one) {
            (true, false) => 0,
            (false, false) => 1,
            _ => 2,
        };
    }
    if o[0] == 10 {
        return match (is_route_hit, is_dot_one) {
            (true, false) => 3,
            (false, false) => 4,
            _ => 5,
        };
    }
    if o[0] == 172 && (16..=31).contains(&o[1]) {
        // WSL / Hyper-V / Docker 虚拟交换机宿主机侧通常固定为 172.16-31.x.1，排到最后兜底
        return if is_dot_one { 8 } else { 6 };
    }
    7
}

/// 探测本机可用物理局域网 IPv4 地址列表（自动过滤 TUN 代理虚拟网卡与 WSL/Hyper-V 宿主网桥）。
pub fn detect_lan_ipv4_urls(port: u16) -> Vec<String> {
    let mut candidates: Vec<(Ipv4Addr, bool)> = Vec::new();
    let mut push_candidate = |v4: Ipv4Addr, route_hit: bool| {
        if !is_usable_lan_ipv4(v4) {
            return;
        }
        if let Some(existing) = candidates.iter_mut().find(|(ip, _)| *ip == v4) {
            existing.1 |= route_hit;
        } else {
            candidates.push((v4, route_hit));
        }
    };

    // 1) 利用 UDP connect 查内核路由表（零真实发包），同时探测默认路由与常见局域网网段以绕过 TUN 全局接管
    for probe in [
        "192.0.2.1:80",
        "192.168.1.1:80",
        "192.168.0.1:80",
        "192.168.31.1:80",
        "192.168.50.1:80",
        "10.0.0.1:80",
    ] {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
            && sock.connect(probe).is_ok()
            && let Ok(local_addr) = sock.local_addr()
            && let IpAddr::V4(v4) = local_addr.ip()
        {
            push_candidate(v4, probe == "192.0.2.1:80");
        }
    }

    // 2) 通过本机主机名枚举所有活跃网卡 IPv4（兜底非上述常见子网的物理网卡，如 192.168.123.x / 172.20.x.x）
    if let Ok(host) = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")) {
        let trimmed = host.trim();
        if !trimmed.is_empty()
            && let Ok(addrs) = (trimmed, port).to_socket_addrs()
        {
            for addr in addrs {
                if let IpAddr::V4(v4) = addr.ip() {
                    push_candidate(v4, false);
                }
            }
        }
    }

    candidates.sort_by_key(|(ip, route_hit)| lan_ipv4_rank(*ip, *route_hit));
    candidates
        .into_iter()
        .map(|(v4, _)| format!("http://{v4}:{port}"))
        .collect()
}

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
        Self::spawn_heartbeat_loop(Arc::clone(&hub));
        hub
    }

    fn spawn_heartbeat_loop(hub: Arc<Self>) {
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(HEARTBEAT_INTERVAL_SECS)).await;
                let ts = now_ms();
                if let Ok(conns) = hub.conns.lock() {
                    for conn in conns.values() {
                        let _ = conn.tx.send(HubToNodeFrame::Ping { ts });
                    }
                }
                hub.prune_expired_ephemeral(ts);
            }
        });
    }

    fn prune_expired_ephemeral(&self, now: u64) {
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
            dw.retain(|_, w| w.expires_at > now);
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

    pub fn issue_pair_code(&self, hub_url: &str, preset_label: Option<String>) -> PairCodeView {
        let now = now_ms();
        let expires_at = now + PAIR_CODE_TTL_MS;
        let clean_hub = hub_url.trim().trim_end_matches('/').to_string();
        let secret = random_token_b64url("ps_");
        let secret_hash = sha256_hex(&secret);
        let code = encode_pair_code(&clean_hub, &secret);

        if let Ok(mut list) = self.pair_codes.lock() {
            list.retain(|c| c.expires_at > now);
            if list.len() >= 50 {
                list.remove(0);
            }
            list.push(PendingPairCode {
                secret_hash,
                hub_url: clean_hub.clone(),
                preset_label: preset_label.filter(|s| !s.trim().is_empty()),
                expires_at,
            });
        }

        self.logs.info("node.pair_code.issued", &[("expires_at", json!(expires_at))]);

        PairCodeView {
            install_win: format!("irm \"{clean_hub}/node/install.ps1?code={code}\" | iex"),
            install_unix: format!("curl -fsSL \"{clean_hub}/node/install.sh?code={code}\" | sh"),
            download_url: format!("{clean_hub}/node/bin?code={code}"),
            command_win: format!("nexus-node.exe --install --pair {code}"),
            command_unix: format!("nexus-node --install --pair {code}"),
            code,
            hub_url: clean_hub,
            expires_at,
        }
    }

    /// 只读校验给定 `nxp1_...` 配对码是否处于有效期内（不消耗配对码），
    /// 供一行安装脚本 `/node/install.ps1`、`/node/install.sh` 与二进制分发 `/node/bin` 做公网授权校验。
    pub fn has_valid_pair_code(&self, raw_code: &str) -> bool {
        let Ok(decoded) = decode_pair_code(raw_code.trim()) else {
            return false;
        };
        let now = now_ms();
        let input_hash = sha256_hex(decoded.c.trim());
        let Ok(mut list) = self.pair_codes.lock() else {
            return false;
        };
        list.retain(|c| c.expires_at > now);
        list.iter().any(|c| safe_equal(&c.secret_hash, &input_hash))
    }

    pub async fn handle_pair_redeem(
        &self,
        remote_addr: Option<SocketAddr>,
        headers: &HeaderMap,
        req: PairRedeemRequest,
    ) -> Response {
        let client_ip = extract_client_ip(remote_addr, headers).unwrap_or_else(|| "unknown".to_string());
        let now = now_ms();

        // 防爆破：单 IP 每分钟错误尝试不超过 10 次（上限 1024 个活跃 IP）
        if let Ok(mut fails) = self.pair_failures.lock() {
            let cutoff = now.saturating_sub(60_000);
            fails.retain(|_, v| {
                v.retain(|&ts| ts > cutoff);
                !v.is_empty()
            });
            if fails.len() >= 1024 && !fails.contains_key(&client_ip) {
                return json_status(
                    StatusCode::TOO_MANY_REQUESTS,
                    &json!({ "error": "配对尝试过于频繁，请稍后再试" }),
                );
            }
            if let Some(list) = fails.get(&client_ip)
                && list.len() >= 10
            {
                return json_status(
                    StatusCode::TOO_MANY_REQUESTS,
                    &json!({ "error": "配对尝试过于频繁，请稍后再试" }),
                );
            }
        }

        let input_hash = sha256_hex(req.secret.trim());
        let matched = {
            let Ok(mut list) = self.pair_codes.lock() else {
                return json_status(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": "内部锁异常" }),
                );
            };
            list.retain(|c| c.expires_at > now);
            let pos = list.iter().position(|c| safe_equal(&c.secret_hash, &input_hash));
            pos.map(|idx| list.remove(idx))
        };

        let Some(pair_entry) = matched else {
            if let Ok(mut fails) = self.pair_failures.lock()
                && (fails.len() < 1024 || fails.contains_key(&client_ip))
            {
                fails.entry(client_ip.clone()).or_default().push(now);
            }
            self.logs.warn("node.pair.invalid", &[("ip", json!(client_ip))]);
            return json_status(
                StatusCode::UNAUTHORIZED,
                &json!({ "error": "一次性配对码无效或已过期" }),
            );
        };

        let label = req
            .requested_label
            .filter(|s| !s.trim().is_empty())
            .or(pair_entry.preset_label)
            .unwrap_or_else(|| req.hostname.clone());

        let node_token = random_token_b64url("nxn_");
        let token_hash = sha256_hex(&node_token);

        let node_id = {
            let _write_lock = self.config_write_lock.lock().await;
            let mut cfg = self.config.write().await;
            let id = allocate_unique_node_id(&cfg.nodes, &label);
            cfg.nodes.insert(
                id.clone(),
                NodeConfig {
                    id: id.clone(),
                    label: label.clone(),
                    token_hash,
                    restricted: false,
                    grants: Vec::new(),
                    created_at: now,
                    last_seen_at: Some(now),
                    hostname: Some(req.hostname.clone()),
                    os: Some(req.os.clone()),
                    arch: Some(req.arch.clone()),
                },
            );
            if let Err(err) = save_config_to_path(&self.config_path, &cfg) {
                self.logs.error("node.pair.save_err", &[("err", json!(err))]);
            }
            id
        };

        let ws_url = hub_http_to_ws_url(&pair_entry.hub_url)
            .unwrap_or_else(|_| format!("{}/node/ws", pair_entry.hub_url));

        self.logs.info(
            "node.paired",
            &[
                ("node_id", json!(node_id)),
                ("label", json!(label)),
                ("os", json!(req.os)),
                ("ip", json!(client_ip)),
            ],
        );

        json_status(
            StatusCode::OK,
            &serde_json::to_value(PairRedeemResponse {
                ok: true,
                node_id,
                label,
                node_token,
                hub_url: pair_entry.hub_url,
                ws_url,
            })
            .unwrap_or_default(),
        )
    }

    pub fn handle_knock_start(
        &self,
        remote_addr: Option<SocketAddr>,
        headers: &HeaderMap,
        req: KnockStartRequest,
    ) -> Response {
        // 严格限制为无任何代理转发头的局域网或本机物理直连！
        if !is_lan_direct_request(remote_addr, headers) {
            return stealth_404_response();
        }
        let remote_ip = remote_addr
            .map(|sa| sa.ip().to_string())
            .unwrap_or_else(|| "lan".to_string());
        let lan_hub_url = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .and_then(|h| crate::node_dist::sanitize_hub_base_url(&format!("http://{}", h.trim())));
        let now = now_ms();
        let expires_at = now + KNOCK_TTL_MS;
        let knock_id = format!("knk_{}", &sha256_hex(&random_token_b64url(""))[..12]);
        let poll_secret = random_token_b64url("ksec_");
        let poll_secret_hash = sha256_hex(&poll_secret);

        if let Ok(mut map) = self.knocks.lock() {
            map.retain(|_, k| k.expires_at > now);
            if map.len() >= 30 {
                return json_status(
                    StatusCode::TOO_MANY_REQUESTS,
                    &json!({ "error": "待处理敲门请求过多，请稍后再试" }),
                );
            }
            map.insert(
                knock_id.clone(),
                KnockRecord {
                    id: knock_id.clone(),
                    poll_secret_hash,
                    hostname: req.hostname.clone(),
                    os: req.os.clone(),
                    arch: req.arch.clone(),
                    remote_ip: remote_ip.clone(),
                    requested_label: req.requested_label,
                    lan_hub_url,
                    created_at: now,
                    expires_at,
                    status: KnockStatus::Pending,
                },
            );
        }

        self.logs.info(
            "node.knock",
            &[
                ("knock_id", json!(knock_id)),
                ("hostname", json!(req.hostname)),
                ("ip", json!(remote_ip)),
            ],
        );

        json_status(
            StatusCode::OK,
            &serde_json::to_value(KnockStartResponse {
                ok: true,
                knock_id,
                poll_secret,
                expires_at,
            })
            .unwrap_or_default(),
        )
    }

    pub fn handle_knock_poll(
        &self,
        remote_addr: Option<SocketAddr>,
        headers: &HeaderMap,
        req: KnockPollRequest,
    ) -> Response {
        if !is_lan_direct_request(remote_addr, headers) {
            return stealth_404_response();
        }
        let now = now_ms();
        let secret_hash = sha256_hex(req.poll_secret.trim());
        let Ok(mut map) = self.knocks.lock() else {
            return json_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({ "error": "内部锁异常" }),
            );
        };

        let Some(rec) = map.get(&req.knock_id) else {
            return json_status(
                StatusCode::OK,
                &serde_json::to_value(KnockPollResponse {
                    status: "expired".to_string(),
                    node_id: None,
                    label: None,
                    node_token: None,
                    hub_url: None,
                    ws_url: None,
                })
                .unwrap_or_default(),
            );
        };

        if !safe_equal(&rec.poll_secret_hash, &secret_hash) {
            return json_status(
                StatusCode::UNAUTHORIZED,
                &json!({ "error": "敲门轮询凭证不匹配" }),
            );
        }

        if rec.expires_at <= now {
            map.remove(&req.knock_id);
            return json_status(
                StatusCode::OK,
                &serde_json::to_value(KnockPollResponse {
                    status: "expired".to_string(),
                    node_id: None,
                    label: None,
                    node_token: None,
                    hub_url: None,
                    ws_url: None,
                })
                .unwrap_or_default(),
            );
        }

        match &rec.status {
            KnockStatus::Pending => json_status(
                StatusCode::OK,
                &serde_json::to_value(KnockPollResponse {
                    status: "pending".to_string(),
                    node_id: None,
                    label: None,
                    node_token: None,
                    hub_url: None,
                    ws_url: None,
                })
                .unwrap_or_default(),
            ),
            KnockStatus::Rejected => {
                map.remove(&req.knock_id);
                json_status(
                    StatusCode::OK,
                    &serde_json::to_value(KnockPollResponse {
                        status: "rejected".to_string(),
                        node_id: None,
                        label: None,
                        node_token: None,
                        hub_url: None,
                        ws_url: None,
                    })
                    .unwrap_or_default(),
                )
            }
            KnockStatus::Approved {
                node_id,
                label,
                node_token,
                hub_url,
                ws_url,
            } => {
                let resp = KnockPollResponse {
                    status: "approved".to_string(),
                    node_id: Some(node_id.clone()),
                    label: Some(label.clone()),
                    node_token: Some(node_token.clone()),
                    hub_url: Some(hub_url.clone()),
                    ws_url: Some(ws_url.clone()),
                };
                // 凭证一旦成功拉取立即销毁内存明文
                map.remove(&req.knock_id);
                json_status(StatusCode::OK, &serde_json::to_value(resp).unwrap_or_default())
            }
        }
    }

    pub async fn approve_knock(&self, knock_id: &str, hub_url: &str) -> Result<NodeConfig, String> {
        let now = now_ms();
        let (hostname, os, arch, requested_label, lan_hub_url) = {
            let Ok(map) = self.knocks.lock() else {
                return Err("内部锁异常".to_string());
            };
            let Some(rec) = map.get(knock_id) else {
                return Err("敲门请求不存在或已过期".to_string());
            };
            if rec.expires_at <= now {
                return Err("敲门请求已过期".to_string());
            }
            if !matches!(rec.status, KnockStatus::Pending) {
                return Err("该敲门请求已处理".to_string());
            }
            (
                rec.hostname.clone(),
                rec.os.clone(),
                rec.arch.clone(),
                rec.requested_label.clone(),
                rec.lan_hub_url.clone(),
            )
        };

        let label = requested_label
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| hostname.clone());
        let node_token = random_token_b64url("nxn_");
        let token_hash = sha256_hex(&node_token);

        let node_cfg = {
            let _write_lock = self.config_write_lock.lock().await;
            let mut cfg = self.config.write().await;
            let id = allocate_unique_node_id(&cfg.nodes, &label);
            let created = NodeConfig {
                id: id.clone(),
                label: label.clone(),
                token_hash,
                restricted: false,
                grants: Vec::new(),
                created_at: now,
                last_seen_at: Some(now),
                hostname: Some(hostname),
                os: Some(os),
                arch: Some(arch),
            };
            cfg.nodes.insert(id, created.clone());
            save_config_to_path(&self.config_path, &cfg)?;
            created
        };

        // 局域网敲门设备优先签发其敲门时直连的局域网地址（避免绕经公网临时隧道或在其关闭后失联）
        let clean_hub = lan_hub_url.unwrap_or_else(|| hub_url.trim().trim_end_matches('/').to_string());
        let ws_url = hub_http_to_ws_url(&clean_hub)
            .unwrap_or_else(|_| format!("{clean_hub}/node/ws"));

        if let Ok(mut map) = self.knocks.lock()
            && let Some(rec) = map.get_mut(knock_id)
        {
            rec.status = KnockStatus::Approved {
                node_id: node_cfg.id.clone(),
                label: node_cfg.label.clone(),
                node_token,
                hub_url: clean_hub,
                ws_url,
            };
        }

        self.logs.info(
            "node.knock.approved",
            &[
                ("node_id", json!(node_cfg.id)),
                ("label", json!(node_cfg.label)),
            ],
        );
        Ok(node_cfg)
    }

    pub fn reject_knock(&self, knock_id: &str) -> Result<(), String> {
        let Ok(mut map) = self.knocks.lock() else {
            return Err("内部锁异常".to_string());
        };
        let Some(rec) = map.get_mut(knock_id) else {
            return Err("敲门请求不存在或已过期".to_string());
        };
        rec.status = KnockStatus::Rejected;
        self.logs.info("node.knock.rejected", &[("knock_id", json!(knock_id))]);
        Ok(())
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
            let _ = conn.tx.send(HubToNodeFrame::GrantsSync {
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

    /// 校验 `Authorization: Bearer <node_token>` 并返回匹配的持久化 `NodeConfig`。
    async fn authenticate_node_bearer(&self, headers: &HeaderMap) -> Option<NodeConfig> {
        let auth = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
        let mut parts = auth.split_whitespace();
        let scheme = parts.next()?;
        let tok = parts.next()?;
        if parts.next().is_some() || !scheme.eq_ignore_ascii_case("bearer") || tok.is_empty() {
            return None;
        }
        let hash = sha256_hex(tok);
        let cfg = self.config.read().await;
        cfg.nodes
            .values()
            .find(|n| safe_equal(&n.token_hash, &hash))
            .cloned()
    }

    /// 处理 `GET /node/ws` 反向 WebSocket 接入握手。
    pub async fn handle_ws_upgrade(
        self: &Arc<Self>,
        ws: WebSocketUpgrade,
        remote_addr: Option<SocketAddr>,
        headers: HeaderMap,
    ) -> Response {
        let Some(node_cfg) = self.authenticate_node_bearer(&headers).await else {
            return json_status(
                StatusCode::UNAUTHORIZED,
                &json!({ "error": "节点鉴权失败：无效的 node_token" }),
            );
        };
        let remote_ip = extract_client_ip(remote_addr, &headers);
        let hub = Arc::clone(self);
        ws.on_upgrade(move |socket| hub.run_ws_connection(socket, node_cfg, remote_ip))
    }

    async fn run_ws_connection(
        self: Arc<Self>,
        socket: WebSocket,
        initial_cfg: NodeConfig,
        remote_ip: Option<String>,
    ) {
        let (mut ws_sink, mut ws_source) = socket.split();

        // 首帧必须是 Hello（10 秒超时）
        let hello_res = tokio::time::timeout(Duration::from_secs(10), ws_source.next()).await;
        let Some(Ok(Message::Text(first_text))) = hello_res.ok().flatten() else {
            return;
        };
        let Ok(NodeToHubFrame::Hello {
            hostname,
            os,
            arch,
            version,
            shell,
            active_jobs,
            ..
        }) = serde_json::from_str::<NodeToHubFrame>(&first_text)
        else {
            return;
        };

        let node_id = initial_cfg.id.clone();
        let now = now_ms();
        let conn_seq = self.next_conn_seq.fetch_add(1, Ordering::Relaxed);
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<HubToNodeFrame>();
        let (close_tx, mut close_rx) = watch::channel(false);

        // 读取最新节点白名单并回写节点元信息
        let (label, restricted, grants) = {
            let _write_lock = self.config_write_lock.lock().await;
            let mut cfg = self.config.write().await;
            let Some(n) = cfg.nodes.get_mut(&node_id) else {
                return;
            };
            n.last_seen_at = Some(now);
            n.hostname = Some(hostname.clone());
            n.os = Some(os.clone());
            n.arch = Some(arch.clone());
            let out = (n.label.clone(), n.restricted, n.grants.clone());
            let _ = save_config_to_path(&self.config_path, &cfg);
            out
        };

        let _ = out_tx.send(HubToNodeFrame::HelloAck {
            node_id: node_id.clone(),
            label: label.clone(),
            restricted,
            grants,
        });

        let connected = Arc::new(ConnectedNode {
            conn_seq,
            tx: out_tx,
            close_tx,
            hostname,
            os: os.clone(),
            arch,
            version,
            shell,
            remote_ip: remote_ip.clone(),
            connected_at: now,
            last_seen_at: AtomicU64::new(now),
            rtt_ms: AtomicU64::new(0),
            active_jobs: AtomicUsize::new(active_jobs),
        });

        if let Ok(mut conns) = self.conns.lock()
            && let Some(prev) = conns.insert(node_id.clone(), Arc::clone(&connected))
        {
            let _ = prev.close_tx.send(true);
        }

        self.logs.info(
            "node.online",
            &[
                ("node_id", json!(node_id)),
                ("label", json!(label)),
                ("os", json!(os)),
                ("ip", json!(remote_ip)),
            ],
        );

        let writer_task = tokio::spawn(async move {
            while let Some(frame) = out_rx.recv().await {
                let Ok(text) = serde_json::to_string(&frame) else {
                    continue;
                };
                if ws_sink.send(Message::Text(text)).await.is_err() {
                    break;
                }
            }
            let _ = ws_sink.close().await;
        });

        // 读超时 45 秒（主控每 15 秒发一次 Ping，3 个周期无任何帧即判定半开死连接）
        let read_timeout = Duration::from_secs(HEARTBEAT_INTERVAL_SECS * 3);
        loop {
            let next_msg = tokio::select! {
                _ = close_rx.changed() => {
                    if *close_rx.borrow() {
                        break;
                    }
                    continue;
                }
                res = tokio::time::timeout(read_timeout, ws_source.next()) => {
                    match res {
                        Ok(Some(Ok(m))) => m,
                        _ => break,
                    }
                }
            };

            match next_msg {
                Message::Text(text) => {
                    connected.last_seen_at.store(now_ms(), Ordering::Relaxed);
                    let Ok(frame) = serde_json::from_str::<NodeToHubFrame>(&text) else {
                        continue;
                    };
                    match frame {
                        NodeToHubFrame::Pong { ts, active_jobs } => {
                            let rtt = now_ms().saturating_sub(ts);
                            connected.rtt_ms.store(rtt.max(1), Ordering::Relaxed);
                            connected.active_jobs.store(active_jobs, Ordering::Relaxed);
                        }
                        NodeToHubFrame::ExecRes { req_id, response }
                        | NodeToHubFrame::FsBrowseRes { req_id, response } => {
                            if let Ok(mut map) = self.pending_rpcs.lock()
                                && map
                                    .get(&req_id)
                                    .is_some_and(|p| p.node_id == node_id && p.conn_seq == conn_seq)
                                && let Some(pending) = map.remove(&req_id)
                            {
                                let _ = pending.tx.send(response);
                            }
                        }
                        f @ NodeToHubFrame::StreamReady { .. } => {
                            let ticket = match &f {
                                NodeToHubFrame::StreamReady { ticket, .. } => ticket.clone(),
                                _ => String::new(),
                            };
                            if let Ok(mut map) = self.stream_ready_waiters.lock()
                                && map
                                    .get(&ticket)
                                    .is_some_and(|w| w.node_id == node_id && w.conn_seq == conn_seq)
                                && let Some(waiter) = map.remove(&ticket)
                            {
                                let _ = waiter.tx.send(f);
                            }
                        }
                        f @ NodeToHubFrame::StreamDone { .. } => {
                            let ticket = match &f {
                                NodeToHubFrame::StreamDone { ticket, .. } => ticket.clone(),
                                _ => String::new(),
                            };
                            if let Ok(mut map) = self.stream_done_waiters.lock()
                                && map
                                    .get(&ticket)
                                    .is_some_and(|w| w.node_id == node_id && w.conn_seq == conn_seq)
                                && let Some(waiter) = map.remove(&ticket)
                            {
                                let _ = waiter.tx.send(f);
                            }
                        }
                        NodeToHubFrame::Hello { .. } => {}
                    }
                }
                Message::Ping(_) | Message::Pong(_) => {
                    connected.last_seen_at.store(now_ms(), Ordering::Relaxed);
                }
                Message::Close(_) => break,
                _ => {}
            }
        }

        // 仅当当前槽位仍属于本次 conn_seq 时移除，避免误删快速重连的新连接
        let mut was_current = false;
        if let Ok(mut conns) = self.conns.lock()
            && conns.get(&node_id).is_some_and(|c| c.conn_seq == conn_seq)
        {
            conns.remove(&node_id);
            was_current = true;
        }

        // 唤醒所有属于本次连接但尚未完成的在途 RPC 与流传输等待者
        if let Ok(mut pending) = self.pending_rpcs.lock() {
            let orphaned: Vec<u64> = pending
                .iter()
                .filter_map(|(&rid, p)| {
                    if p.node_id == node_id && p.conn_seq == conn_seq {
                        Some(rid)
                    } else {
                        None
                    }
                })
                .collect();
            for rid in orphaned {
                if let Some(p) = pending.remove(&rid) {
                    let _ = p.tx.send(json!({
                        "id": rid,
                        "ok": false,
                        "error": format!("远端设备节点 \"{node_id}\" 连接中断，请求已中止")
                    }));
                }
            }
        }
        if let Ok(mut rw) = self.stream_ready_waiters.lock() {
            rw.retain(|_, w| !(w.node_id == node_id && w.conn_seq == conn_seq));
        }
        if let Ok(mut dw) = self.stream_done_waiters.lock() {
            dw.retain(|_, w| !(w.node_id == node_id && w.conn_seq == conn_seq));
        }
        if let Ok(mut up) = self.upload_tickets.lock() {
            up.retain(|_, s| !(s.node_id == node_id && s.conn_seq == conn_seq));
        }
        if let Ok(mut down) = self.download_tickets.lock() {
            down.retain(|_, s| !(s.node_id == node_id && s.conn_seq == conn_seq));
        }

        writer_task.abort();
        if was_current {
            if let Ok(mut cfg) = self.config.try_write()
                && let Some(n) = cfg.nodes.get_mut(&node_id)
            {
                n.last_seen_at = Some(now_ms());
            }
            self.logs.info("node.offline", &[("node_id", json!(node_id))]);
        }
    }

    /// 向在线节点发送执行请求并等待响应（带超时与 Drop 自动补发 `Cancel`）。
    pub async fn exec_on_node(
        &self,
        node_id: &str,
        mut payload: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let req_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("id".to_string(), json!(req_id));
        }

        let (tx, rx) = oneshot::channel();
        let conn = {
            let conns = self.conns.lock().map_err(|_| "节点连接表锁异常".to_string())?;
            conns.get(node_id).cloned().ok_or_else(|| {
                format!("远端设备节点 \"{node_id}\" 当前离线，请检查该设备上的 nexus-node 是否在线")
            })?
        };

        if let Ok(mut map) = self.pending_rpcs.lock() {
            map.insert(
                req_id,
                PendingRpc {
                    node_id: node_id.to_string(),
                    conn_seq: conn.conn_seq,
                    tx,
                },
            );
        }

        if conn
            .tx
            .send(HubToNodeFrame::Exec { req_id, payload })
            .is_err()
        {
            if let Ok(mut map) = self.pending_rpcs.lock() {
                map.remove(&req_id);
            }
            return Err(format!("远端设备节点 \"{node_id}\" 发送通道已关闭"));
        }

        let mut cancel_guard = RpcCancelOnDrop {
            hub: self,
            node_id: node_id.to_string(),
            req_id,
            completed: false,
        };

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(val)) => {
                cancel_guard.completed = true;
                Ok(val)
            }
            Ok(Err(_)) => {
                cancel_guard.completed = true;
                Err(format!("远端设备节点 \"{node_id}\" 请求通道意外关闭"))
            }
            Err(_) => Err(format!("等待远端设备节点 \"{node_id}\" 响应超时")),
        }
    }

    /// 向在线节点发送远程目录树浏览指令。
    pub async fn browse_on_node(
        &self,
        node_id: &str,
        path: Option<String>,
        bypass_grants: bool,
    ) -> Result<Value, String> {
        let req_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        let conn = {
            let conns = self.conns.lock().map_err(|_| "节点连接表锁异常".to_string())?;
            conns
                .get(node_id)
                .cloned()
                .ok_or_else(|| format!("远端设备节点 \"{node_id}\" 当前离线，无法浏览目录"))?
        };

        if let Ok(mut map) = self.pending_rpcs.lock() {
            map.insert(
                req_id,
                PendingRpc {
                    node_id: node_id.to_string(),
                    conn_seq: conn.conn_seq,
                    tx,
                },
            );
        }

        if conn
            .tx
            .send(HubToNodeFrame::FsBrowse {
                req_id,
                path,
                bypass_grants,
            })
            .is_err()
        {
            if let Ok(mut map) = self.pending_rpcs.lock() {
                map.remove(&req_id);
            }
            return Err(format!("远端设备节点 \"{node_id}\" 发送通道已关闭"));
        }

        let mut cancel_guard = RpcCancelOnDrop {
            hub: self,
            node_id: node_id.to_string(),
            req_id,
            completed: false,
        };

        match tokio::time::timeout(Duration::from_secs(15), rx).await {
            Ok(Ok(val)) => {
                cancel_guard.completed = true;
                Ok(val)
            }
            Ok(Err(_)) => {
                cancel_guard.completed = true;
                Err("远端目录浏览响应通道断开".to_string())
            }
            Err(_) => Err("远端目录浏览请求超时".to_string()),
        }
    }

    /// 开启一条从远端节点流式上行文件的零落盘管道（用于远端 `/media/:token` 与 `file_transfer` 源端）。
    pub async fn request_node_upload_stream(
        &self,
        node_id: &str,
        root: String,
        path: String,
        max_bytes: Option<u64>,
    ) -> Result<
        (
            u64,
            Option<String>,
            IncomingUploadStream,
            oneshot::Receiver<NodeToHubFrame>,
        ),
        String,
    > {
        let conn = {
            let conns = self.conns.lock().map_err(|_| "节点连接表锁异常".to_string())?;
            conns
                .get(node_id)
                .cloned()
                .ok_or_else(|| format!("远端节点 \"{node_id}\" 当前离线"))?
        };

        let ticket = random_token_b64url("nxs_");
        let expires_at = now_ms() + STREAM_TICKET_TTL_MS;
        let conn_seq = conn.conn_seq;
        let (handoff_tx, handoff_rx) = oneshot::channel::<IncomingUploadStream>();
        let (ready_tx, ready_rx) = oneshot::channel::<NodeToHubFrame>();
        let (done_tx, done_rx) = oneshot::channel::<NodeToHubFrame>();

        if let Ok(mut up) = self.upload_tickets.lock() {
            up.insert(
                ticket.clone(),
                UploadTicketSlot {
                    node_id: node_id.to_string(),
                    conn_seq,
                    expires_at,
                    handoff_tx,
                },
            );
        }
        if let Ok(mut rw) = self.stream_ready_waiters.lock() {
            rw.insert(
                ticket.clone(),
                StreamWaiter {
                    node_id: node_id.to_string(),
                    conn_seq,
                    expires_at,
                    tx: ready_tx,
                },
            );
        }
        if let Ok(mut dw) = self.stream_done_waiters.lock() {
            dw.insert(
                ticket.clone(),
                StreamWaiter {
                    node_id: node_id.to_string(),
                    conn_seq,
                    expires_at,
                    tx: done_tx,
                },
            );
        }

        let mut cleanup_guard = TicketCleanupGuard {
            hub: self,
            ticket: ticket.clone(),
            keep_done_waiter: false,
            disarmed: false,
        };

        if conn
            .tx
            .send(HubToNodeFrame::StreamOpen {
                ticket: ticket.clone(),
                direction: StreamDirection::Upload,
                root,
                path,
                overwrite: false,
                max_bytes,
            })
            .is_err()
        {
            return Err(format!("无法向远端节点 \"{node_id}\" 发送流指令"));
        }

        let ready_frame = match tokio::time::timeout(Duration::from_secs(15), ready_rx).await {
            Ok(Ok(f)) => f,
            _ => {
                return Err(format!("等待远端节点 \"{node_id}\" 打开源文件超时"));
            }
        };

        let (bytes, mime) = match ready_frame {
            NodeToHubFrame::StreamReady {
                ok: true,
                bytes,
                mime_type,
                ..
            } => (bytes.unwrap_or(0), mime_type),
            NodeToHubFrame::StreamReady { error, .. } => {
                return Err(error.unwrap_or_else(|| "远端节点拒绝打开文件流".to_string()));
            }
            _ => {
                return Err("远端节点返回了非预期的流就绪帧".to_string());
            }
        };

        let incoming = match tokio::time::timeout(Duration::from_secs(15), handoff_rx).await {
            Ok(Ok(stream)) => stream,
            _ => {
                return Err(format!("等待远端节点 \"{node_id}\" 建立 HTTP 数据流超时"));
            }
        };

        // 流已成功握手并移交消费端，仅保留 stream_done_waiters 供 StreamDone 接收
        cleanup_guard.keep_done_waiter = true;
        Ok((bytes, mime, incoming, done_rx))
    }

    /// 开启一条向远端节点流式下行写入文件的零落盘管道（用于 `file_transfer` 目标端）。
    pub async fn push_stream_to_node(
        &self,
        node_id: &str,
        root: String,
        path: String,
        overwrite: bool,
        content_length: Option<u64>,
        body: Body,
    ) -> Result<(u64, String, bool), String> {
        let conn = {
            let conns = self.conns.lock().map_err(|_| "节点连接表锁异常".to_string())?;
            conns
                .get(node_id)
                .cloned()
                .ok_or_else(|| format!("目标远端节点 \"{node_id}\" 当前离线"))?
        };

        let ticket = random_token_b64url("nxs_");
        let expires_at = now_ms() + STREAM_TICKET_TTL_MS;
        let conn_seq = conn.conn_seq;
        let (ready_tx, ready_rx) = oneshot::channel::<NodeToHubFrame>();
        let (done_tx, done_rx) = oneshot::channel::<NodeToHubFrame>();

        if let Ok(mut down) = self.download_tickets.lock() {
            down.insert(
                ticket.clone(),
                DownloadTicketSlot {
                    node_id: node_id.to_string(),
                    conn_seq,
                    expires_at,
                    content_length,
                    body,
                },
            );
        }
        if let Ok(mut rw) = self.stream_ready_waiters.lock() {
            rw.insert(
                ticket.clone(),
                StreamWaiter {
                    node_id: node_id.to_string(),
                    conn_seq,
                    expires_at,
                    tx: ready_tx,
                },
            );
        }
        if let Ok(mut dw) = self.stream_done_waiters.lock() {
            dw.insert(
                ticket.clone(),
                StreamWaiter {
                    node_id: node_id.to_string(),
                    conn_seq,
                    expires_at,
                    tx: done_tx,
                },
            );
        }

        let _cleanup_guard = TicketCleanupGuard {
            hub: self,
            ticket: ticket.clone(),
            keep_done_waiter: false,
            disarmed: false,
        };

        if conn
            .tx
            .send(HubToNodeFrame::StreamOpen {
                ticket: ticket.clone(),
                direction: StreamDirection::Download,
                root,
                path,
                overwrite,
                max_bytes: None,
            })
            .is_err()
        {
            return Err(format!("无法向目标节点 \"{node_id}\" 发送下行流指令"));
        }

        match tokio::time::timeout(Duration::from_secs(15), ready_rx).await {
            Ok(Ok(NodeToHubFrame::StreamReady { ok: true, .. })) => {}
            Ok(Ok(NodeToHubFrame::StreamReady { error, .. })) => {
                return Err(error.unwrap_or_else(|| "目标节点拒绝写入路径".to_string()));
            }
            _ => {
                return Err(format!("等待目标节点 \"{node_id}\" 准备写入路径超时"));
            }
        }

        match tokio::time::timeout(Duration::from_secs(600), done_rx).await {
            Ok(Ok(NodeToHubFrame::StreamDone {
                ok: true,
                bytes,
                sha256,
                created,
                ..
            })) => Ok((bytes, sha256.unwrap_or_default(), created.unwrap_or(true))),
            Ok(Ok(NodeToHubFrame::StreamDone { error, .. })) => {
                Err(error.unwrap_or_else(|| "目标节点流式落盘失败".to_string()))
            }
            _ => Err(format!("等待目标节点 \"{node_id}\" 流式落盘完成超时")),
        }
    }

    fn cleanup_ticket(&self, ticket: &str) {
        if let Ok(mut up) = self.upload_tickets.lock() {
            up.remove(ticket);
        }
        if let Ok(mut down) = self.download_tickets.lock() {
            down.remove(ticket);
        }
        if let Ok(mut rw) = self.stream_ready_waiters.lock() {
            rw.remove(ticket);
        }
        if let Ok(mut dw) = self.stream_done_waiters.lock() {
            dw.remove(ticket);
        }
    }

    /// 数据面处理：`POST /node/stream/:ticket`（节点流式上行字节流直通消费端）。
    pub async fn handle_stream_upload(&self, ticket: &str, req: Request<Body>) -> Response {
        let Some(authed_node) = self.authenticate_node_bearer(req.headers()).await else {
            return json_status(StatusCode::UNAUTHORIZED, &json!({ "error": "unauthorized" }));
        };

        let now = now_ms();
        let slot = {
            let Ok(mut m) = self.upload_tickets.lock() else {
                return stealth_404_response();
            };
            match m.get(ticket) {
                Some(s) if s.expires_at <= now => {
                    m.remove(ticket);
                    None
                }
                Some(s) if s.node_id == authed_node.id => m.remove(ticket),
                _ => None,
            }
        };

        let Some(slot) = slot else {
            return stealth_404_response();
        };

        let content_length = req
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok());

        let (ack_tx, ack_rx) = oneshot::channel::<Result<(), String>>();
        let body = req.into_body();
        if slot
            .handoff_tx
            .send(IncomingUploadStream {
                content_length,
                body,
                done_ack: ack_tx,
            })
            .is_err()
        {
            return json_status(StatusCode::GONE, &json!({ "error": "stream consumer closed" }));
        }

        // 等待消费端排空整个字节流后再返回 200；若消费端中途断开或报错则返回 502，避免源节点误判成功
        match ack_rx.await {
            Ok(Ok(())) => json_status(StatusCode::OK, &json!({ "ok": true })),
            Ok(Err(err)) => json_status(StatusCode::BAD_GATEWAY, &json!({ "error": err })),
            Err(_) => json_status(
                StatusCode::BAD_GATEWAY,
                &json!({ "error": "stream consumer aborted before EOF" }),
            ),
        }
    }

    /// 数据面处理：`GET /node/stream/:ticket`（节点拉取下行字节流）。
    pub async fn handle_stream_download(&self, ticket: &str, headers: &HeaderMap) -> Response {
        let Some(authed_node) = self.authenticate_node_bearer(headers).await else {
            return json_status(StatusCode::UNAUTHORIZED, &json!({ "error": "unauthorized" }));
        };

        let now = now_ms();
        let slot = {
            let Ok(mut m) = self.download_tickets.lock() else {
                return stealth_404_response();
            };
            match m.get(ticket) {
                Some(s) if s.expires_at <= now => {
                    m.remove(ticket);
                    None
                }
                Some(s) if s.node_id == authed_node.id => m.remove(ticket),
                _ => None,
            }
        };

        let Some(slot) = slot else {
            return stealth_404_response();
        };

        let mut resp = Response::new(slot.body);
        *resp.status_mut() = StatusCode::OK;
        let h = resp.headers_mut();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if let Some(len) = slot.content_length
            && let Ok(hv) = HeaderValue::from_str(&len.to_string())
        {
            h.insert(header::CONTENT_LENGTH, hv);
        }
        resp
    }
}

/// 将 `axum::body::Body` 包装为仅在完整读到 EOF 时向 `done_ack` 发送 `Ok(())`、中途断开或出错时发送 `Err` 的流。
pub fn wrap_upload_body_with_ack(incoming: IncomingUploadStream) -> Body {
    struct AckOnDrop {
        tx: Option<oneshot::Sender<Result<(), String>>>,
        eof_reached: bool,
    }
    impl AckOnDrop {
        fn complete_ok(&mut self) {
            self.eof_reached = true;
            if let Some(tx) = self.tx.take() {
                let _ = tx.send(Ok(()));
            }
        }
        fn fail(&mut self, err: String) {
            if let Some(tx) = self.tx.take() {
                let _ = tx.send(Err(err));
            }
        }
    }
    impl Drop for AckOnDrop {
        fn drop(&mut self) {
            if let Some(tx) = self.tx.take() {
                if self.eof_reached {
                    let _ = tx.send(Ok(()));
                } else {
                    let _ = tx.send(Err("stream consumer aborted before EOF".to_string()));
                }
            }
        }
    }
    let guard = AckOnDrop {
        tx: Some(incoming.done_ack),
        eof_reached: false,
    };
    let stream = futures_util::stream::unfold(
        (incoming.body.into_data_stream(), guard),
        |(mut s, mut g)| async move {
            match s.next().await {
                Some(Ok(chunk)) => Some((Ok::<Bytes, std::io::Error>(chunk), (s, g))),
                Some(Err(err)) => {
                    let msg = err.to_string();
                    g.fail(msg.clone());
                    Some((Err(std::io::Error::other(msg)), (s, g)))
                }
                None => {
                    g.complete_ok();
                    None
                }
            }
        },
    );
    Body::from_stream(stream)
}

fn json_status(status: StatusCode, val: &Value) -> Response {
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
