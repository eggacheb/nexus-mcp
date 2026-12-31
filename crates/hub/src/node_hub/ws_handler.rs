use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use nexus_executor::wire::{HubToNodeFrame, NodeToHubFrame};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};

use crate::config::{NodeConfig, save_config_to_path};
use crate::ingress::{IngressGuard, is_public_request};
use crate::oauth::{now_ms, safe_equal, sha256_hex, stealth_404_response};

use super::json_status;
use super::types::{ConnectedNode, HEARTBEAT_INTERVAL_SECS, NodeHub, PendingRpc};

const WS_MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
const WS_MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
const WS_OUTBOUND_QUEUE_CAP: usize = 256;
const MAX_PRE_HELLO_WS_CONNS: usize = 64;
pub(super) const MAX_META_FIELD_CHARS: usize = 128;

struct PreHelloConnGuard {
    counter: Arc<AtomicUsize>,
    released: bool,
}

impl PreHelloConnGuard {
    fn try_acquire(counter: &Arc<AtomicUsize>, cap: usize) -> Option<Self> {
        let mut cur = counter.load(Ordering::Relaxed);
        loop {
            if cur >= cap {
                return None;
            }
            match counter.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    return Some(Self {
                        counter: Arc::clone(counter),
                        released: false,
                    });
                }
                Err(actual) => cur = actual,
            }
        }
    }

    fn release(&mut self) {
        if !self.released {
            self.released = true;
            self.counter.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for PreHelloConnGuard {
    fn drop(&mut self) {
        self.release();
    }
}

/// 截断并剥离控制字符，防止恶意或异常节点上报超大元信息撑大配置文件。
pub(super) fn sanitize_meta_field(raw: &str, max_chars: usize) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect()
}

struct RpcCancelOnDrop<'a> {
    hub: &'a NodeHub,
    node_id: String,
    conn_seq: u64,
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
            && conn.conn_seq == self.conn_seq
        {
            let _ = conn.try_send_frame(HubToNodeFrame::Cancel {
                req_id: self.req_id,
            });
        }
    }
}

impl NodeHub {
    /// 校验 `Authorization: Bearer <node_token>` 并返回匹配的持久化 `NodeConfig`。
    pub(super) async fn authenticate_node_bearer(&self, headers: &HeaderMap) -> Option<NodeConfig> {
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

    /// 处理 `GET /node/ws` 反向 WebSocket 接入握手（带 IP 防爆破锁、单帧上限与有界背压）。
    pub async fn handle_ws_upgrade(
        self: &Arc<Self>,
        ws: WebSocketUpgrade,
        remote_addr: Option<SocketAddr>,
        headers: HeaderMap,
        ingress: &IngressGuard,
    ) -> Response {
        let is_pub = is_public_request(remote_addr, &headers);
        let remote_ip = ingress.extract_client_ip(remote_addr, &headers);
        let client_ip = remote_ip.as_deref().unwrap_or("unknown");
        let now = now_ms();
        if ingress.is_ip_locked(client_ip, now) {
            self.logs
                .warn("node.ws.brute_lock", &[("ip", json!(client_ip))]);
            if is_pub {
                return stealth_404_response();
            }
            return json_status(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({ "error": "节点鉴权失败次数过多，请稍后再试" }),
            );
        }
        let Some(node_cfg) = self.authenticate_node_bearer(&headers).await else {
            let locked = ingress.record_invalid_token(client_ip, now);
            self.logs.warn(
                if locked { "node.ws.brute_lock" } else { "node.ws.auth_deny" },
                &[("ip", json!(client_ip))],
            );
            if is_pub {
                return stealth_404_response();
            }
            if locked {
                return json_status(
                    StatusCode::TOO_MANY_REQUESTS,
                    &json!({ "error": "节点鉴权失败次数过多，请稍后再试" }),
                );
            }
            return json_status(
                StatusCode::UNAUTHORIZED,
                &json!({ "error": "节点鉴权失败：无效的 node_token" }),
            );
        };
        let Some(pre_hello_guard) =
            PreHelloConnGuard::try_acquire(&self.pre_hello_conns, MAX_PRE_HELLO_WS_CONNS)
        else {
            self.logs
                .warn("node.ws.pre_hello_cap", &[("ip", json!(client_ip))]);
            if is_pub {
                return stealth_404_response();
            }
            return json_status(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({ "error": "待握手节点连接数已达上限，请稍后再试" }),
            );
        };
        let hub = Arc::clone(self);
        ws.max_message_size(WS_MAX_MESSAGE_BYTES)
            .max_frame_size(WS_MAX_FRAME_BYTES)
            .on_upgrade(move |socket| {
                hub.run_ws_connection(socket, node_cfg, remote_ip, pre_hello_guard)
            })
    }

    async fn run_ws_connection(
        self: Arc<Self>,
        socket: WebSocket,
        initial_cfg: NodeConfig,
        remote_ip: Option<String>,
        mut pre_hello_guard: PreHelloConnGuard,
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
        pre_hello_guard.release();

        let hostname = sanitize_meta_field(&hostname, MAX_META_FIELD_CHARS);
        let os = sanitize_meta_field(&os, MAX_META_FIELD_CHARS);
        let arch = sanitize_meta_field(&arch, MAX_META_FIELD_CHARS);
        let version = sanitize_meta_field(&version, MAX_META_FIELD_CHARS);
        let shell = sanitize_meta_field(&shell, MAX_META_FIELD_CHARS);

        let node_id = initial_cfg.id.clone();
        let now = now_ms();
        let conn_seq = self.next_conn_seq.fetch_add(1, Ordering::Relaxed);
        let (out_tx, mut out_rx) = mpsc::channel::<HubToNodeFrame>(WS_OUTBOUND_QUEUE_CAP);
        let (close_tx, mut close_rx) = watch::channel(false);

        // 读取最新节点白名单；仅在元信息变化时落盘，避免每次重连都重写 config.json
        let (label, restricted, grants) = {
            let mut need_save = false;
            let snapshot = {
                let mut cfg = self.config.write().await;
                let Some(n) = cfg.nodes.get_mut(&node_id) else {
                    return;
                };
                n.last_seen_at = Some(now);
                let meta_changed = n.hostname.as_deref() != Some(hostname.as_str())
                    || n.os.as_deref() != Some(os.as_str())
                    || n.arch.as_deref() != Some(arch.as_str());
                if meta_changed {
                    n.hostname = Some(hostname.clone());
                    n.os = Some(os.clone());
                    n.arch = Some(arch.clone());
                    need_save = true;
                }
                (n.label.clone(), n.restricted, n.grants.clone())
            };
            if need_save {
                let _write_lock = self.config_write_lock.lock().await;
                let cfg = self.config.read().await;
                let _ = save_config_to_path(&self.config_path, &cfg);
            }
            snapshot
        };

        let _ = out_tx.try_send(HubToNodeFrame::HelloAck {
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
            .try_send_frame(HubToNodeFrame::Exec { req_id, payload })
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
            conn_seq: conn.conn_seq,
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
            .try_send_frame(HubToNodeFrame::FsBrowse {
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
            conn_seq: conn.conn_seq,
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
}
