use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use nexus_executor::PathGrant;
use nexus_executor::wire::{HubToNodeFrame, NodeToHubFrame};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{RwLock, mpsc, oneshot, watch};

use crate::config::AppConfig;
use crate::log_store::LogStore;

pub(super) const HEARTBEAT_INTERVAL_SECS: u64 = 15;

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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_win: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_unix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
    pub command_win: String,
    pub command_unix: String,
}

pub(super) struct PendingPairCode {
    pub(super) secret_hash: String,
    pub(super) hub_url: String,
    pub(super) preset_label: Option<String>,
    pub(super) expires_at: u64,
}

pub(super) enum KnockStatus {
    Pending,
    Approving,
    Approved {
        node_id: String,
        label: String,
        node_token: String,
        hub_url: String,
        ws_url: String,
    },
    Rejected,
}

pub(super) struct KnockRecord {
    pub(super) id: String,
    pub(super) poll_secret_hash: String,
    pub(super) hostname: String,
    pub(super) os: String,
    pub(super) arch: String,
    pub(super) remote_ip: String,
    pub(super) requested_label: Option<String>,
    pub(super) lan_hub_url: Option<String>,
    pub(super) created_at: u64,
    pub(super) expires_at: u64,
    pub(super) status: KnockStatus,
}

pub(super) struct ConnectedNode {
    pub(super) conn_seq: u64,
    pub(super) tx: mpsc::Sender<HubToNodeFrame>,
    pub(super) close_tx: watch::Sender<bool>,
    pub(super) hostname: String,
    pub(super) os: String,
    pub(super) arch: String,
    pub(super) version: String,
    pub(super) shell: String,
    pub(super) remote_ip: Option<String>,
    pub(super) connected_at: u64,
    pub(super) last_seen_at: AtomicU64,
    pub(super) rtt_ms: AtomicU64,
    pub(super) active_jobs: AtomicUsize,
}

impl ConnectedNode {
    /// 非阻塞入队发送帧；若对端慢消费导致有界队列已满，主动触发断连以防止主控内存无界堆积。
    pub(super) fn try_send_frame(&self, frame: HubToNodeFrame) -> Result<(), ()> {
        match self.tx.try_send(frame) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => {
                let _ = self.close_tx.send(true);
                Err(())
            }
            Err(mpsc::error::TrySendError::Closed(_)) => Err(()),
        }
    }
}

pub(super) struct PendingRpc {
    pub(super) node_id: String,
    pub(super) conn_seq: u64,
    pub(super) tx: oneshot::Sender<Value>,
}

pub(super) const STREAM_HANDSHAKE_TTL_MS: u64 = 120_000;
pub(super) const STREAM_IDLE_TIMEOUT_MS: u64 = 60_000;
pub(super) const STREAM_MAX_TOTAL_DURATION_MS: u64 = 1_800_000;
pub(super) const STREAM_POST_EOF_DONE_WAIT_MS: u64 = 15_000;

const LEASE_PHASE_HANDSHAKE: u8 = 0;
const LEASE_PHASE_ACTIVE: u8 = 1;
const LEASE_PHASE_POST_EOF: u8 = 2;

/// 跨机流式传输两阶段超时租约：
/// - 握手阶段（`Handshake`）：120s TTL；
/// - 活跃传输阶段（`Active`）：脱离握手倒计时，改按 60s 无新数据块滑动空闲超时 + 1800s 总时长上限保护；
/// - EOF 收尾阶段（`PostEof`）：保留 15s 等待远端回传 `StreamDone`（SHA-256 校验）。
pub(crate) struct StreamTransferLease {
    phase: AtomicU8,
    handshake_expires_at: u64,
    started_at_ms: AtomicU64,
    last_activity_ms: AtomicU64,
    eof_at_ms: AtomicU64,
}

impl StreamTransferLease {
    pub(crate) fn new_handshake(now: u64) -> Self {
        Self {
            phase: AtomicU8::new(LEASE_PHASE_HANDSHAKE),
            handshake_expires_at: now.saturating_add(STREAM_HANDSHAKE_TTL_MS),
            started_at_ms: AtomicU64::new(0),
            last_activity_ms: AtomicU64::new(now),
            eof_at_ms: AtomicU64::new(0),
        }
    }

    pub(crate) fn mark_active(&self, now: u64) {
        self.started_at_ms.store(now, Ordering::Release);
        self.last_activity_ms.store(now, Ordering::Release);
        self.phase.store(LEASE_PHASE_ACTIVE, Ordering::Release);
    }

    pub(crate) fn touch_activity(&self, now: u64) {
        self.last_activity_ms.store(now, Ordering::Release);
    }

    pub(crate) fn mark_eof(&self, now: u64) {
        self.eof_at_ms.store(now, Ordering::Release);
        self.phase.store(LEASE_PHASE_POST_EOF, Ordering::Release);
    }

    pub(crate) fn is_expired(&self, now: u64) -> bool {
        match self.phase.load(Ordering::Acquire) {
            LEASE_PHASE_HANDSHAKE => now >= self.handshake_expires_at,
            LEASE_PHASE_ACTIVE => {
                let started = self.started_at_ms.load(Ordering::Acquire);
                let last = self.last_activity_ms.load(Ordering::Acquire);
                now.saturating_sub(last) >= STREAM_IDLE_TIMEOUT_MS
                    || now.saturating_sub(started) >= STREAM_MAX_TOTAL_DURATION_MS
            }
            LEASE_PHASE_POST_EOF => {
                let eof_at = self.eof_at_ms.load(Ordering::Acquire);
                now.saturating_sub(eof_at) >= STREAM_POST_EOF_DONE_WAIT_MS
            }
            _ => true,
        }
    }
}

pub(super) struct StreamWaiter {
    pub(super) node_id: String,
    pub(super) conn_seq: u64,
    pub(super) expires_at: u64,
    pub(super) tx: oneshot::Sender<NodeToHubFrame>,
}

pub(super) struct StreamDoneWaiter {
    pub(super) node_id: String,
    pub(super) conn_seq: u64,
    pub(super) lease: Arc<StreamTransferLease>,
    pub(super) tx: oneshot::Sender<NodeToHubFrame>,
}

pub struct IncomingUploadStream {
    pub content_length: Option<u64>,
    pub body: Body,
    pub done_ack: oneshot::Sender<Result<(), String>>,
}

pub(super) struct UploadTicketSlot {
    pub(super) node_id: String,
    pub(super) conn_seq: u64,
    pub(super) expires_at: u64,
    pub(super) lease: Arc<StreamTransferLease>,
    pub(super) handoff_tx: oneshot::Sender<IncomingUploadStream>,
}

pub(super) struct DownloadTicketSlot {
    pub(super) node_id: String,
    pub(super) conn_seq: u64,
    pub(super) expires_at: u64,
    pub(super) lease: Arc<StreamTransferLease>,
    pub(super) content_length: Option<u64>,
    pub(super) body: Body,
}

pub struct NodeHub {
    pub(super) config: Arc<RwLock<AppConfig>>,
    pub(super) config_path: PathBuf,
    pub(super) config_write_lock: Arc<tokio::sync::Mutex<()>>,
    pub(super) logs: Arc<LogStore>,
    pub(super) next_conn_seq: AtomicU64,
    pub(super) next_req_id: AtomicU64,
    pub(super) pre_hello_conns: Arc<AtomicUsize>,
    pub(super) conns: Mutex<HashMap<String, Arc<ConnectedNode>>>,
    pub(super) pending_rpcs: Mutex<HashMap<u64, PendingRpc>>,
    pub(super) pair_codes: Mutex<Vec<PendingPairCode>>,
    pub(super) pair_failures: Mutex<HashMap<String, Vec<u64>>>,
    pub(super) knocks: Mutex<HashMap<String, KnockRecord>>,
    pub(super) upload_tickets: Mutex<HashMap<String, UploadTicketSlot>>,
    pub(super) download_tickets: Mutex<HashMap<String, DownloadTicketSlot>>,
    pub(super) stream_ready_waiters: Mutex<HashMap<String, StreamWaiter>>,
    pub(super) stream_done_waiters: Mutex<HashMap<String, StreamDoneWaiter>>,
}
