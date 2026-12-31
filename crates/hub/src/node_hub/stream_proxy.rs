use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use axum::response::Response;
use bytes::Bytes;
use futures_util::StreamExt;
use nexus_executor::wire::{HubToNodeFrame, NodeToHubFrame, StreamDirection};
use serde_json::json;
use tokio::sync::oneshot;

use crate::ingress::{IngressGuard, is_public_request};
use crate::oauth::{now_ms, random_token_b64url, stealth_404_response};

use super::json_status;
use super::types::{
    DownloadTicketSlot, IncomingUploadStream, NodeHub, STREAM_HANDSHAKE_TTL_MS,
    STREAM_IDLE_TIMEOUT_MS, STREAM_MAX_TOTAL_DURATION_MS, STREAM_POST_EOF_DONE_WAIT_MS,
    StreamDoneWaiter, StreamTransferLease, StreamWaiter, UploadTicketSlot,
};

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

impl NodeHub {
    pub async fn request_node_upload_stream(
        &self,
        node_id: &str,
        root: String,
        path: String,
        max_bytes: Option<u64>,
        strict_move_fingerprint: Option<nexus_executor::wire::SourceFileFingerprint>,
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
        let now = now_ms();
        let expires_at = now + STREAM_HANDSHAKE_TTL_MS;
        let lease = Arc::new(StreamTransferLease::new_handshake(now));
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
                    lease: Arc::clone(&lease),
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
                StreamDoneWaiter {
                    node_id: node_id.to_string(),
                    conn_seq,
                    lease,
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
            .try_send_frame(HubToNodeFrame::StreamOpen {
                ticket: ticket.clone(),
                direction: StreamDirection::Upload,
                root,
                path,
                overwrite: false,
                max_bytes,
                strict_move_fingerprint,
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
        let now = now_ms();
        let expires_at = now + STREAM_HANDSHAKE_TTL_MS;
        let lease = Arc::new(StreamTransferLease::new_handshake(now));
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
                    lease: Arc::clone(&lease),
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
                StreamDoneWaiter {
                    node_id: node_id.to_string(),
                    conn_seq,
                    lease,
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
            .try_send_frame(HubToNodeFrame::StreamOpen {
                ticket: ticket.clone(),
                direction: StreamDirection::Download,
                root,
                path,
                overwrite,
                max_bytes: None,
                strict_move_fingerprint: None,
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

        match tokio::time::timeout(
            Duration::from_millis(STREAM_MAX_TOTAL_DURATION_MS + STREAM_POST_EOF_DONE_WAIT_MS),
            done_rx,
        )
        .await
        {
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
    pub async fn handle_stream_upload(
        &self,
        ticket: &str,
        remote_addr: Option<SocketAddr>,
        req: Request<Body>,
        ingress: &IngressGuard,
    ) -> Response {
        let is_pub = is_public_request(remote_addr, req.headers());
        let client_ip = ingress
            .extract_client_ip(remote_addr, req.headers())
            .unwrap_or_else(|| "unknown".to_string());
        let now = now_ms();
        if ingress.is_ip_locked(&client_ip, now) {
            self.logs
                .warn("node.stream.brute_lock", &[("ip", json!(client_ip))]);
            if is_pub {
                return stealth_404_response();
            }
            return json_status(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({ "error": "节点鉴权失败次数过多，请稍后再试" }),
            );
        }
        let Some(authed_node) = self.authenticate_node_bearer(req.headers()).await else {
            if ingress.record_invalid_token(&client_ip, now) {
                self.logs
                    .warn("node.stream.brute_lock", &[("ip", json!(client_ip))]);
                if is_pub {
                    return stealth_404_response();
                }
                return json_status(
                    StatusCode::TOO_MANY_REQUESTS,
                    &json!({ "error": "节点鉴权失败次数过多，请稍后再试" }),
                );
            }
            self.logs
                .warn("node.stream.auth_deny", &[("ip", json!(client_ip))]);
            return stealth_404_response();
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
        let started_ms = now_ms();
        let last_activity_ms = Arc::new(AtomicU64::new(started_ms));
        let lease_for_timeout = Arc::clone(&slot.lease);
        slot.lease.mark_active(started_ms);
        let body = wrap_body_activity(
            wrap_active_stream_body(
                req.into_body(),
                slot.lease,
                Duration::from_millis(STREAM_IDLE_TIMEOUT_MS),
                Duration::from_millis(STREAM_MAX_TOTAL_DURATION_MS),
            ),
            Arc::clone(&last_activity_ms),
        );
        if slot
            .handoff_tx
            .send(IncomingUploadStream {
                content_length,
                body,
                done_ack: ack_tx,
            })
            .is_err()
        {
            self.logs.warn("node.stream.consumer_closed", &[("ip", json!(client_ip))]);
            if is_pub {
                return stealth_404_response();
            }
            return json_status(StatusCode::GONE, &json!({ "error": "stream consumer closed" }));
        }

        // 等待消费端排空整个字节流后再返回 200；同时受总时长与滑动空闲超时保护，避免消费端停摆导致永久挂起
        match wait_for_stream_ack(
            ack_rx,
            last_activity_ms,
            started_ms,
            STREAM_IDLE_TIMEOUT_MS + 2_000,
            STREAM_MAX_TOTAL_DURATION_MS,
        )
        .await
        {
            Ok(()) => json_status(StatusCode::OK, &json!({ "ok": true })),
            Err(StreamAckError::TimedOut(msg)) => {
                lease_for_timeout.mark_eof(now_ms());
                self.cleanup_ticket(ticket);
                self.logs.warn(
                    "node.stream.upload_timeout",
                    &[("ip", json!(client_ip)), ("err", json!(msg))],
                );
                if is_pub {
                    return stealth_404_response();
                }
                json_status(StatusCode::GATEWAY_TIMEOUT, &json!({ "error": msg }))
            }
            Err(StreamAckError::ConsumerError(err)) => {
                self.logs.warn("node.stream.upload_err", &[("ip", json!(client_ip)), ("err", json!(err))]);
                if is_pub {
                    return stealth_404_response();
                }
                json_status(StatusCode::BAD_GATEWAY, &json!({ "error": err }))
            }
            Err(StreamAckError::ConsumerAborted) => {
                self.logs.warn("node.stream.consumer_aborted", &[("ip", json!(client_ip))]);
                if is_pub {
                    return stealth_404_response();
                }
                json_status(
                    StatusCode::BAD_GATEWAY,
                    &json!({ "error": "stream consumer aborted before EOF" }),
                )
            }
        }
    }

    /// 数据面处理：`GET /node/stream/:ticket`（节点拉取下行字节流）。
    pub async fn handle_stream_download(
        &self,
        ticket: &str,
        remote_addr: Option<SocketAddr>,
        headers: &HeaderMap,
        ingress: &IngressGuard,
    ) -> Response {
        let is_pub = is_public_request(remote_addr, headers);
        let client_ip = ingress
            .extract_client_ip(remote_addr, headers)
            .unwrap_or_else(|| "unknown".to_string());
        let now = now_ms();
        if ingress.is_ip_locked(&client_ip, now) {
            self.logs
                .warn("node.stream.brute_lock", &[("ip", json!(client_ip))]);
            if is_pub {
                return stealth_404_response();
            }
            return json_status(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({ "error": "节点鉴权失败次数过多，请稍后再试" }),
            );
        }
        let Some(authed_node) = self.authenticate_node_bearer(headers).await else {
            if ingress.record_invalid_token(&client_ip, now) {
                self.logs
                    .warn("node.stream.brute_lock", &[("ip", json!(client_ip))]);
                if is_pub {
                    return stealth_404_response();
                }
                return json_status(
                    StatusCode::TOO_MANY_REQUESTS,
                    &json!({ "error": "节点鉴权失败次数过多，请稍后再试" }),
                );
            }
            self.logs
                .warn("node.stream.auth_deny", &[("ip", json!(client_ip))]);
            return stealth_404_response();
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

        slot.lease.mark_active(now_ms());
        let guarded_body = wrap_active_stream_body(
            slot.body,
            slot.lease,
            Duration::from_millis(STREAM_IDLE_TIMEOUT_MS),
            Duration::from_millis(STREAM_MAX_TOTAL_DURATION_MS),
        );
        let mut resp = Response::new(guarded_body);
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

enum StreamAckError {
    TimedOut(String),
    ConsumerError(String),
    ConsumerAborted,
}

fn wrap_body_activity(body: Body, last_activity_ms: Arc<AtomicU64>) -> Body {
    let stream = futures_util::stream::unfold(
        (body.into_data_stream(), last_activity_ms),
        |(mut s, last_activity_ms)| async move {
            match s.next().await {
                Some(Ok(chunk)) => {
                    last_activity_ms.store(now_ms(), Ordering::Release);
                    Some((Ok::<Bytes, std::io::Error>(chunk), (s, last_activity_ms)))
                }
                Some(Err(err)) => {
                    last_activity_ms.store(now_ms(), Ordering::Release);
                    Some((Err(std::io::Error::other(err.to_string())), (s, last_activity_ms)))
                }
                None => {
                    last_activity_ms.store(now_ms(), Ordering::Release);
                    None
                }
            }
        },
    );
    Body::from_stream(stream)
}

async fn wait_for_stream_ack(
    mut ack_rx: oneshot::Receiver<Result<(), String>>,
    last_activity_ms: Arc<AtomicU64>,
    started_at_ms: u64,
    idle_timeout_ms: u64,
    max_total_duration_ms: u64,
) -> Result<(), StreamAckError> {
    loop {
        let now = now_ms();
        let total_elapsed = now.saturating_sub(started_at_ms);
        if total_elapsed >= max_total_duration_ms {
            return Err(StreamAckError::TimedOut(
                "stream upload timed out: exceeded max total duration".to_string(),
            ));
        }
        let last = last_activity_ms.load(Ordering::Acquire);
        let idle_elapsed = now.saturating_sub(last);
        if idle_elapsed >= idle_timeout_ms {
            return Err(StreamAckError::TimedOut(
                "stream upload timed out: consumer idle timeout".to_string(),
            ));
        }
        let remaining_total = max_total_duration_ms - total_elapsed;
        let remaining_idle = idle_timeout_ms - idle_elapsed;
        let sleep_ms = remaining_total.min(remaining_idle).max(1);
        tokio::select! {
            res = &mut ack_rx => {
                return match res {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(err)) => Err(StreamAckError::ConsumerError(err)),
                    Err(_) => Err(StreamAckError::ConsumerAborted),
                };
            }
            _ = tokio::time::sleep(Duration::from_millis(sleep_ms)) => {}
        }
    }
}

/// 包装活跃数据流：每收到数据块即刷新滑动空闲计时（60s）并校验总时长上限（1800s），
/// EOF 后切入 `PostEof` 阶段保留 15s 等待远端回传 `StreamDone`。
pub(crate) fn wrap_active_stream_body(
    body: Body,
    lease: Arc<StreamTransferLease>,
    idle_timeout: Duration,
    max_total_duration: Duration,
) -> Body {
    let started = Instant::now();
    let stream = futures_util::stream::unfold(
        (body.into_data_stream(), lease, started, false),
        move |(mut s, lease, started, finished)| async move {
            if finished {
                return None;
            }
            let elapsed = started.elapsed();
            let Some(remaining_total) = max_total_duration.checked_sub(elapsed) else {
                lease.mark_eof(now_ms());
                return Some((
                    Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "跨机流式传输超过最大总时长上限（30 分钟）",
                    )),
                    (s, lease, started, true),
                ));
            };
            let step_timeout = idle_timeout.min(remaining_total);
            match tokio::time::timeout(step_timeout, s.next()).await {
                Ok(Some(Ok(chunk))) => {
                    lease.touch_activity(now_ms());
                    Some((Ok::<Bytes, std::io::Error>(chunk), (s, lease, started, false)))
                }
                Ok(Some(Err(err))) => {
                    lease.mark_eof(now_ms());
                    Some((Err(std::io::Error::other(err.to_string())), (s, lease, started, true)))
                }
                Ok(None) => {
                    lease.mark_eof(now_ms());
                    None
                }
                Err(_) => {
                    lease.mark_eof(now_ms());
                    let msg = if remaining_total <= idle_timeout {
                        "跨机流式传输超过最大总时长上限（30 分钟）"
                    } else {
                        "跨机流式传输 60 秒无新数据块（滑动空闲超时）"
                    };
                    Some((
                        Err(std::io::Error::new(std::io::ErrorKind::TimedOut, msg)),
                        (s, lease, started, true),
                    ))
                }
            }
        },
    );
    Body::from_stream(stream)
}

pub fn wrap_upload_body_with_ack(incoming: IncomingUploadStream) -> Body {
    struct AckOnDrop {
        tx: Option<oneshot::Sender<Result<(), String>>>,
        expected_len: Option<u64>,
        delivered: u64,
        eof_reached: bool,
    }
    impl AckOnDrop {
        fn record_chunk(&mut self, len: usize) {
            self.delivered = self.delivered.saturating_add(len as u64);
            if self.expected_len.is_some_and(|exp| self.delivered >= exp) {
                self.eof_reached = true;
            }
        }
        fn complete_ok(&mut self) {
            self.eof_reached = true;
            if let Some(tx) = self.tx.take() {
                let _ = tx.send(Ok(()));
            }
        }
        fn fail(&mut self, err: String) {
            self.eof_reached = false;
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
        expected_len: incoming.content_length,
        delivered: 0,
        eof_reached: incoming.content_length == Some(0),
    };
    let stream = futures_util::stream::unfold(
        (incoming.body.into_data_stream(), guard),
        |(mut s, mut g)| async move {
            match s.next().await {
                Some(Ok(chunk)) => {
                    g.record_chunk(chunk.len());
                    Some((Ok::<Bytes, std::io::Error>(chunk), (s, g)))
                }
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

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    #[test]
    fn stream_transfer_lease_decouples_handshake_from_active_and_post_eof_windows() {
        let t0 = 1_000_000u64;
        let lease = StreamTransferLease::new_handshake(t0);

        // 握手期维持 120s TTL
        assert!(!lease.is_expired(t0 + 119_999));
        assert!(lease.is_expired(t0 + 120_000));

        // 切入活跃传输期后，超过 120s 只要 60s 内持续有数据块就绝不误杀
        lease.mark_active(t0 + 10_000);
        lease.touch_activity(t0 + 125_000);
        assert!(
            !lease.is_expired(t0 + 150_000),
            "活跃大文件传输超 120s 不得被握手 TTL 误杀"
        );

        // 60s 无新数据块 → 滑动空闲超时
        assert!(!lease.is_expired(t0 + 125_000 + 59_999));
        assert!(lease.is_expired(t0 + 125_000 + 60_000));

        // 持续活跃但超过 30 分钟（1800s）总时长上限 → 触发保护
        lease.touch_activity(t0 + 10_000 + 1_799_000);
        assert!(!lease.is_expired(t0 + 10_000 + 1_799_999));
        assert!(lease.is_expired(t0 + 10_000 + 1_800_000));

        // EOF 后保留 15s 等待 StreamDone（SHA-256 校验）
        let eof_ts = t0 + 200_000;
        lease.mark_eof(eof_ts);
        assert!(!lease.is_expired(eof_ts + 14_999));
        assert!(lease.is_expired(eof_ts + 15_000));
    }

    #[tokio::test]
    async fn wrap_active_stream_body_triggers_idle_timeout_and_marks_eof() {
        let lease = Arc::new(StreamTransferLease::new_handshake(now_ms()));
        lease.mark_active(now_ms());

        let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(4);
        tx.send(Ok(Bytes::from_static(b"chunk-1"))).await.unwrap();
        // 不发送后续块且保持 tx 存活，触发空闲超时
        let raw_body = Body::from_stream(futures_util::stream::unfold(rx, |mut r| async move {
            r.recv().await.map(|item| (item, r))
        }));
        let guarded = wrap_active_stream_body(
            raw_body,
            Arc::clone(&lease),
            Duration::from_millis(80),
            Duration::from_secs(5),
        );
        let mut ds = guarded.into_data_stream();
        let first = ds.next().await.unwrap().unwrap();
        assert_eq!(first, Bytes::from_static(b"chunk-1"));

        let second = ds.next().await.unwrap();
        assert!(second.is_err(), "空闲超时应返回错误中断卡死流");
        drop(tx);
    }
}
