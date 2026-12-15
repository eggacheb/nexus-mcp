use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use nexus_executor::wire::{HubToNodeFrame, NodeToHubFrame};
use nexus_executor::{CompiledPathPolicy, PathGrant, init_output_dir};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::pairing::{
    NodeCredentials, build_stream_http_client, detect_default_shell_label, detect_hostname,
    detect_os_label,
};
use crate::rpc_dispatch::{dispatch_exec_frame, dispatch_fs_browse_frame, dispatch_stream_open_frame};

const LANE_CONCURRENCY: usize = 16;

pub struct NodeAgentOptions {
    pub credentials: NodeCredentials,
    pub output_dir: Option<PathBuf>,
}

pub(super) struct NodeRuntimeState {
    pub(super) local_hard_policy: Option<CompiledPathPolicy>,
    pub(super) synced_policy: RwLock<CompiledPathPolicy>,
    pub(super) control_sem: Arc<Semaphore>,
    pub(super) ordinary_sem: Arc<Semaphore>,
    pub(super) stream_sem: Arc<Semaphore>,
    pub(super) active_execs: Arc<AtomicUsize>,
    pub(super) http_client: reqwest::Client,
    pub(super) creds: NodeCredentials,
}

impl NodeRuntimeState {
    pub(super) fn effective_policy(&self, allow_bypass_synced: bool) -> Option<CompiledPathPolicy> {
        if let Some(ref hard) = self.local_hard_policy {
            return Some(hard.clone());
        }
        if allow_bypass_synced {
            return None;
        }
        let guard = self
            .synced_policy
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if guard.is_restricted() {
            Some(guard.clone())
        } else {
            None
        }
    }

    pub(super) fn update_synced_policy(&self, restricted: bool, grants: &[PathGrant]) {
        let mut guard = self
            .synced_policy
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *guard = if restricted {
            CompiledPathPolicy::restricted(grants)
        } else {
            CompiledPathPolicy::unrestricted()
        };
    }
}

/// 启动长驻客户端节点主循环（自动重连，直至 `shutdown` 收到 `true`）。
pub async fn run_node_agent(
    options: NodeAgentOptions,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(), String> {
    init_output_dir(options.output_dir);

    let local_hard_policy = options
        .credentials
        .local_grants
        .as_ref()
        .map(|g| CompiledPathPolicy::restricted(g));

    let state = Arc::new(NodeRuntimeState {
        local_hard_policy,
        synced_policy: RwLock::new(CompiledPathPolicy::unrestricted()),
        control_sem: Arc::new(Semaphore::new(LANE_CONCURRENCY)),
        ordinary_sem: Arc::new(Semaphore::new(LANE_CONCURRENCY)),
        stream_sem: Arc::new(Semaphore::new(LANE_CONCURRENCY)),
        active_execs: Arc::new(AtomicUsize::new(0)),
        http_client: build_stream_http_client()?,
        creds: options.credentials,
    });

    let mut backoff_ms = 1_000u64;
    loop {
        if *shutdown.borrow() {
            nexus_executor::kill_all_running_jobs();
            return Ok(());
        }

        let connected_healthy = run_single_ws_session(Arc::clone(&state), &mut shutdown).await;
        if *shutdown.borrow() {
            nexus_executor::kill_all_running_jobs();
            return Ok(());
        }

        if connected_healthy {
            backoff_ms = 1_000;
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    nexus_executor::kill_all_running_jobs();
                    return Ok(());
                }
            }
        }
        backoff_ms = (backoff_ms * 2).min(15_000);
    }
}

async fn run_single_ws_session(
    state: Arc<NodeRuntimeState>,
    shutdown: &mut watch::Receiver<bool>,
) -> bool {
    let mut request = match state.creds.ws_url.as_str().into_client_request() {
        Ok(r) => r,
        Err(_) => return false,
    };
    if let Ok(val) = http::HeaderValue::from_str(&format!("Bearer {}", state.creds.node_token)) {
        request.headers_mut().insert(http::header::AUTHORIZATION, val);
    }

    let connect_res = tokio::time::timeout(
        Duration::from_secs(12),
        tokio_tungstenite::connect_async(request),
    )
    .await;

    let Ok(Ok((ws_stream, _))) = connect_res else {
        return false;
    };

    let (mut ws_sink, mut ws_source) = ws_stream.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<NodeToHubFrame>();

    let hello = NodeToHubFrame::Hello {
        node_id: state.creds.node_id.clone(),
        hostname: detect_hostname(),
        os: detect_os_label().to_string(),
        arch: std::env::consts::ARCH.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        shell: detect_default_shell_label().to_string(),
        active_jobs: state.active_execs.load(Ordering::Relaxed),
    };
    let _ = out_tx.send(hello);

    let inflight_cancels: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let mut received_ack = false;

    let writer_handle = tokio::spawn(async move {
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

    loop {
        let idle_limit = if received_ack {
            Duration::from_secs(45)
        } else {
            Duration::from_secs(15)
        };
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
            timed_msg = tokio::time::timeout(idle_limit, ws_source.next()) => {
                let Ok(Some(Ok(msg))) = timed_msg else {
                    break;
                };
                match msg {
                    Message::Text(text) => {
                        let Ok(frame) = serde_json::from_str::<HubToNodeFrame>(&text) else {
                            continue;
                        };
                        match frame {
                            HubToNodeFrame::HelloAck { restricted, grants, .. } => {
                                received_ack = true;
                                state.update_synced_policy(restricted, &grants);
                            }
                            HubToNodeFrame::GrantsSync { restricted, grants } => {
                                state.update_synced_policy(restricted, &grants);
                            }
                            HubToNodeFrame::Ping { ts } => {
                                let _ = out_tx.send(NodeToHubFrame::Pong {
                                    ts,
                                    active_jobs: state.active_execs.load(Ordering::Relaxed),
                                });
                            }
                            HubToNodeFrame::Cancel { req_id } => {
                                if let Ok(map) = inflight_cancels.lock()
                                    && let Some(flag) = map.get(&req_id)
                                {
                                    flag.store(true, Ordering::Release);
                                }
                            }
                            HubToNodeFrame::FsBrowse {
                                req_id,
                                path,
                                bypass_grants,
                            } => {
                                dispatch_fs_browse_frame(
                                    &state,
                                    &out_tx,
                                    req_id,
                                    path,
                                    bypass_grants,
                                );
                            }
                            HubToNodeFrame::Exec { req_id, payload } => {
                                dispatch_exec_frame(
                                    &state,
                                    &out_tx,
                                    &inflight_cancels,
                                    req_id,
                                    payload,
                                );
                            }
                            HubToNodeFrame::StreamOpen {
                                ticket,
                                direction,
                                root,
                                path,
                                overwrite,
                                max_bytes,
                            } => {
                                dispatch_stream_open_frame(
                                    &state,
                                    &out_tx,
                                    ticket,
                                    direction,
                                    root,
                                    path,
                                    overwrite,
                                    max_bytes,
                                );
                            }
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        }
    }

    // 连接断开时立即触发全部在途请求的取消标记，避免孤儿阻塞命令挂死
    if let Ok(mut map) = inflight_cancels.lock() {
        for flag in map.values() {
            flag.store(true, Ordering::Release);
        }
        map.clear();
    }
    drop(out_tx);
    let _ = writer_handle.await;
    received_ack
}
