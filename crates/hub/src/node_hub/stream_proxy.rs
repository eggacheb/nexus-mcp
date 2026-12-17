use std::net::SocketAddr;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use axum::response::Response;
use bytes::Bytes;
use futures_util::StreamExt;
use nexus_executor::wire::{HubToNodeFrame, NodeToHubFrame, StreamDirection};
use serde_json::json;
use tokio::sync::oneshot;

use crate::ingress::{IngressGuard, extract_client_ip};
use crate::oauth::{now_ms, random_token_b64url, stealth_404_response};

use super::json_status;
use super::types::{
    DownloadTicketSlot, IncomingUploadStream, NodeHub, StreamWaiter, UploadTicketSlot,
};

const STREAM_TICKET_TTL_MS: u64 = 120_000;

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
            .try_send_frame(HubToNodeFrame::StreamOpen {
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
            .try_send_frame(HubToNodeFrame::StreamOpen {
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
    pub async fn handle_stream_upload(
        &self,
        ticket: &str,
        remote_addr: Option<SocketAddr>,
        req: Request<Body>,
        ingress: &IngressGuard,
    ) -> Response {
        let client_ip =
            extract_client_ip(remote_addr, req.headers()).unwrap_or_else(|| "unknown".to_string());
        let now = now_ms();
        if ingress.is_ip_locked(&client_ip, now) {
            self.logs
                .warn("node.stream.brute_lock", &[("ip", json!(client_ip))]);
            return json_status(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({ "error": "节点鉴权失败次数过多，请稍后再试" }),
            );
        }
        let Some(authed_node) = self.authenticate_node_bearer(req.headers()).await else {
            if ingress.record_invalid_token(&client_ip, now) {
                self.logs
                    .warn("node.stream.brute_lock", &[("ip", json!(client_ip))]);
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
    pub async fn handle_stream_download(
        &self,
        ticket: &str,
        remote_addr: Option<SocketAddr>,
        headers: &HeaderMap,
        ingress: &IngressGuard,
    ) -> Response {
        let client_ip =
            extract_client_ip(remote_addr, headers).unwrap_or_else(|| "unknown".to_string());
        let now = now_ms();
        if ingress.is_ip_locked(&client_ip, now) {
            self.logs
                .warn("node.stream.brute_lock", &[("ip", json!(client_ip))]);
            return json_status(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({ "error": "节点鉴权失败次数过多，请稍后再试" }),
            );
        }
        let Some(authed_node) = self.authenticate_node_bearer(headers).await else {
            if ingress.record_invalid_token(&client_ip, now) {
                self.logs
                    .warn("node.stream.brute_lock", &[("ip", json!(client_ip))]);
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
