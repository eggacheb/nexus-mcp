use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize};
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
    pub install_win: String,
    pub install_unix: String,
    pub download_url: String,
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

pub(super) struct StreamWaiter {
    pub(super) node_id: String,
    pub(super) conn_seq: u64,
    pub(super) expires_at: u64,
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
    pub(super) handoff_tx: oneshot::Sender<IncomingUploadStream>,
}

pub(super) struct DownloadTicketSlot {
    pub(super) node_id: String,
    pub(super) conn_seq: u64,
    pub(super) expires_at: u64,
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
    pub(super) stream_done_waiters: Mutex<HashMap<String, StreamWaiter>>,
}
