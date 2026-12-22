use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
pub(super) const OUTBOUND_QUEUE_CAPACITY: usize = 256;

/// 有界出站帧通道包装：固定容量 256；队满时判定 WS 写侧卡死，立刻触发 `stall_tx` 通知主循环断开并取消在途请求。
#[derive(Clone)]
pub(super) struct BoundedOutTx {
    tx: mpsc::Sender<NodeToHubFrame>,
    stall_tx: watch::Sender<bool>,
}

impl BoundedOutTx {
    pub(super) fn new(tx: mpsc::Sender<NodeToHubFrame>, stall_tx: watch::Sender<bool>) -> Self {
        Self { tx, stall_tx }
    }

    pub(super) fn try_send(&self, frame: NodeToHubFrame) -> bool {
        match self.tx.try_send(frame) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                eprintln!(
                    "[nexus-node] WS 出站队列已满（容量 {OUTBOUND_QUEUE_CAPACITY}），判定连接卡死并触发主动断开重连"
                );
                let _ = self.stall_tx.send(true);
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }
}

/// 为重连退避时间施加 ±25% 随机抖动（`unit_sample ∈ [0.0, 1.0]` 映射至 `[0.75, 1.25]`）。
pub(super) fn apply_backoff_jitter(base_ms: u64, unit_sample: f64) -> u64 {
    let clamped = unit_sample.clamp(0.0, 1.0);
    let factor = 0.75 + clamped * 0.50;
    ((base_ms as f64) * factor).round().max(1.0) as u64
}

fn next_jitter_unit_sample() -> f64 {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(seq);
    hasher.write_u64(nanos);
    hasher.write_u32(std::process::id());
    let bits = hasher.finish();
    (bits as f64) / (u64::MAX as f64)
}

pub struct NodeAgentOptions {
    pub credentials: NodeCredentials,
    pub output_dir: Option<PathBuf>,
}

pub(super) struct SyncedPolicyState {
    restricted: bool,
    grants: Vec<PathGrant>,
    compiled: CompiledPathPolicy,
}

impl SyncedPolicyState {
    fn deny_all() -> Self {
        Self {
            restricted: true,
            grants: Vec::new(),
            compiled: CompiledPathPolicy::restricted(&[]),
        }
    }
}

fn intersect_path_grants(
    local_policy: &CompiledPathPolicy,
    local_grants: &[PathGrant],
    hub_policy: &CompiledPathPolicy,
    hub_grants: &[PathGrant],
) -> Vec<PathGrant> {
    let mut out: Vec<PathGrant> = Vec::new();
    let mut push_unique = |grant: PathGrant| {
        if !out
            .iter()
            .any(|g| g.path == grant.path && g.readonly == grant.readonly)
        {
            out.push(grant);
        }
    };

    for l in local_grants {
        if hub_policy.verify_access(&l.path, None, false).is_ok() {
            let readonly = l.readonly || hub_policy.verify_access(&l.path, None, true).is_err();
            push_unique(PathGrant {
                path: l.path.clone(),
                readonly,
                label: l.label.clone(),
            });
        }
    }
    for h in hub_grants {
        if local_policy.verify_access(&h.path, None, false).is_ok() {
            let readonly = h.readonly || local_policy.verify_access(&h.path, None, true).is_err();
            push_unique(PathGrant {
                path: h.path.clone(),
                readonly,
                label: h.label.clone(),
            });
        }
    }
    out
}

pub(super) struct NodeRuntimeState {
    pub(super) local_hard_policy: Option<CompiledPathPolicy>,
    pub(super) local_hard_grants: Option<Vec<PathGrant>>,
    pub(super) synced_policy: RwLock<SyncedPolicyState>,
    pub(super) seen_scopes: std::sync::Mutex< std::collections::HashSet<String>>,
    pub(super) control_sem: Arc<Semaphore>,
    pub(super) ordinary_sem: Arc<Semaphore>,
    pub(super) stream_sem: Arc<Semaphore>,
    pub(super) active_execs: Arc<AtomicUsize>,
    pub(super) http_client: reqwest::Client,
    pub(super) creds: NodeCredentials,
}

impl NodeRuntimeState {
    pub(super) fn effective_policy(&self, allow_bypass_synced: bool) -> Option<CompiledPathPolicy> {
        let synced = self
            .synced_policy
            .read()
            .unwrap_or_else(|e| e.into_inner());

        if let (Some(hard), Some(hard_grants)) = (&self.local_hard_policy, &self.local_hard_grants)
        {
            if allow_bypass_synced || !synced.restricted {
                return Some(hard.clone());
            }
            let intersected =
                intersect_path_grants(hard, hard_grants, &synced.compiled, &synced.grants);
            return Some(CompiledPathPolicy::restricted(&intersected));
        }

        if allow_bypass_synced {
            return None;
        }
        if synced.restricted {
            Some(synced.compiled.clone())
        } else {
            None
        }
    }

    pub(super) fn reset_synced_policy_deny_all(&self) {
        let mut guard = self
            .synced_policy
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *guard = SyncedPolicyState::deny_all();
    }

    pub(super) fn update_synced_policy(&self, restricted: bool, grants: &[PathGrant]) {
        let mut guard = self
            .synced_policy
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *guard = if restricted {
            SyncedPolicyState {
                restricted: true,
                grants: grants.to_vec(),
                compiled: CompiledPathPolicy::restricted(grants),
            }
        } else {
            SyncedPolicyState {
                restricted: false,
                grants: Vec::new(),
                compiled: CompiledPathPolicy::unrestricted(),
            }
        };
    }
}

/// 启动长驻客户端节点主循环（自动重连，直至 `shutdown` 收到 `true`）。
pub async fn run_node_agent(
    options: NodeAgentOptions,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(), String> {
    init_output_dir(options.output_dir);

    let local_hard_grants = options.credentials.local_grants.clone();
    let local_hard_policy = local_hard_grants
        .as_ref()
        .map(|g| CompiledPathPolicy::restricted(g));

    let mut executor_lease = nexus_executor::ExecutorInstanceLease::acquire();
    let state = Arc::new(NodeRuntimeState {
        local_hard_policy,
        local_hard_grants,
        // 在收到主控 HelloAck 之前默认拒绝一切路径访问，防止握手前越权。
        synced_policy: RwLock::new(SyncedPolicyState::deny_all()),
        seen_scopes: std::sync::Mutex::new(std::collections::HashSet::new()),
        control_sem: Arc::new(Semaphore::new(LANE_CONCURRENCY)),
        ordinary_sem: Arc::new(Semaphore::new(LANE_CONCURRENCY)),
        stream_sem: Arc::new(Semaphore::new(LANE_CONCURRENCY)),
        active_execs: Arc::new(AtomicUsize::new(0)),
        http_client: build_stream_http_client()?,
        creds: options.credentials,
    });

    let take_scopes = |st: &NodeRuntimeState| -> Vec<String> {
        st.seen_scopes
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    };

    let mut backoff_ms = 1_000u64;
    loop {
        if *shutdown.borrow() {
            executor_lease.release_with_scopes(&take_scopes(&state));
            return Ok(());
        }

        let connected_healthy = run_single_ws_session(Arc::clone(&state), &mut shutdown).await;
        if *shutdown.borrow() {
            executor_lease.release_with_scopes(&take_scopes(&state));
            return Ok(());
        }

        if connected_healthy {
            backoff_ms = 1_000;
        }
        let wait_ms = apply_backoff_jitter(backoff_ms, next_jitter_unit_sample());
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    executor_lease.release_with_scopes(&take_scopes(&state));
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
    state.reset_synced_policy_deny_all();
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
    let (out_tx_inner, mut out_rx) = mpsc::channel::<NodeToHubFrame>(OUTBOUND_QUEUE_CAPACITY);
    let (stall_tx, mut stall_rx) = watch::channel(false);
    let out_tx = BoundedOutTx::new(out_tx_inner, stall_tx);

    let hello = NodeToHubFrame::Hello {
        node_id: state.creds.node_id.clone(),
        hostname: detect_hostname(),
        os: detect_os_label().to_string(),
        arch: std::env::consts::ARCH.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        shell: detect_default_shell_label().to_string(),
        active_jobs: state.active_execs.load(Ordering::Relaxed),
    };
    if !out_tx.try_send(hello) {
        return false;
    }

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
            _ = stall_rx.wait_for(|&stalled| stalled) => {
                break;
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
                                if !out_tx.try_send(NodeToHubFrame::Pong {
                                    ts,
                                    active_jobs: state.active_execs.load(Ordering::Relaxed),
                                }) {
                                    break;
                                }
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
                                if let Some(sc) = payload.get("scope").and_then(serde_json::Value::as_str)
                                    && !sc.trim().is_empty()
                                    && let Ok(mut g) = state.seen_scopes.lock()
                                {
                                    g.insert(sc.trim().to_string());
                                }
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
                                strict_move_fingerprint,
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
                                    strict_move_fingerprint,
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
    let stalled = *stall_rx.borrow();
    drop(out_tx);
    if stalled {
        // 写侧已卡死（出站队列满），直接中止 writer 立即进入自动重连
        writer_handle.abort();
    } else {
        let abort_handle = writer_handle.abort_handle();
        if tokio::time::timeout(Duration::from_secs(2), writer_handle)
            .await
            .is_err()
        {
            abort_handle.abort();
        }
    }
    received_ack
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_test_state(local_grants: Option<Vec<PathGrant>>) -> NodeRuntimeState {
        let local_hard_policy = local_grants
            .as_ref()
            .map(|g| CompiledPathPolicy::restricted(g));
        NodeRuntimeState {
            local_hard_policy,
            local_hard_grants: local_grants,
            synced_policy: RwLock::new(SyncedPolicyState::deny_all()),
            seen_scopes: std::sync::Mutex::new(std::collections::HashSet::new()),
            control_sem: Arc::new(Semaphore::new(LANE_CONCURRENCY)),
            ordinary_sem: Arc::new(Semaphore::new(LANE_CONCURRENCY)),
            stream_sem: Arc::new(Semaphore::new(LANE_CONCURRENCY)),
            active_execs: Arc::new(AtomicUsize::new(0)),
            http_client: build_stream_http_client().unwrap(),
            creds: NodeCredentials {
                node_id: "node_test".to_string(),
                label: "test".to_string(),
                node_token: "tok_test".to_string(),
                hub_url: "http://127.0.0.1:8787".to_string(),
                ws_url: "ws://127.0.0.1:8787/node/ws".to_string(),
                local_grants: None,
            },
        }
    }

    #[test]
    fn synced_policy_starts_deny_all_until_hello_ack() {
        let tmp = std::env::temp_dir();
        let tmp_str = tmp.to_string_lossy().into_owned();
        let state = make_test_state(None);

        let before_ack = state
            .effective_policy(false)
            .expect("before HelloAck, synced_policy must be restricted deny-all");
        assert!(before_ack.verify_access(&tmp_str, None, false).is_err());

        state.update_synced_policy(false, &[]);
        assert!(state.effective_policy(false).is_none());

        state.reset_synced_policy_deny_all();
        let after_reset = state
            .effective_policy(false)
            .expect("after reset, synced_policy must return to deny-all");
        assert!(after_reset.verify_access(&tmp_str, None, false).is_err());
    }

    #[test]
    fn local_hard_policy_never_expands_and_respects_hub_narrowing() {
        let base = std::env::temp_dir().join(format!(
            "nexus_node_policy_test_{}",
            std::process::id()
        ));
        let sub = base.join("sub");
        let other = base.join("other");
        let _ = std::fs::create_dir_all(&sub);
        let _ = std::fs::create_dir_all(&other);

        let base_str = base.to_string_lossy().into_owned();
        let sub_str = sub.to_string_lossy().into_owned();
        let other_str = other.to_string_lossy().into_owned();

        let state = make_test_state(Some(vec![PathGrant {
            path: base_str.clone(),
            readonly: false,
            label: None,
        }]));

        // 1) HelloAck 下发 unrestricted 时，本地硬白名单仍生效（不可扩张到 base 之外）
        state.update_synced_policy(false, &[]);
        let pol = state.effective_policy(false).unwrap();
        assert!(pol.verify_access(&sub_str, None, true).is_ok());

        // 2) Hub 收窄为只读子目录 sub 时，应取交集：仅允许 sub 只读，拒绝写入及 other
        state.update_synced_policy(
            true,
            &[PathGrant {
                path: sub_str.clone(),
                readonly: true,
                label: None,
            }],
        );
        let narrowed = state.effective_policy(false).unwrap();
        assert!(narrowed.verify_access(&sub_str, None, false).is_ok());
        assert!(narrowed.verify_access(&sub_str, None, true).is_err());
        assert!(narrowed.verify_access(&other_str, None, false).is_err());

        // 3) Hub 试图给只读本地硬白名单扩张写权限时，本地 readonly 不可被突破
        let ro_state = make_test_state(Some(vec![PathGrant {
            path: sub_str.clone(),
            readonly: true,
            label: None,
        }]));
        ro_state.update_synced_policy(
            true,
            &[PathGrant {
                path: base_str.clone(),
                readonly: false,
                label: None,
            }],
        );
        let ro_pol = ro_state.effective_policy(false).unwrap();
        assert!(ro_pol.verify_access(&sub_str, None, false).is_ok());
        assert!(ro_pol.verify_access(&sub_str, None, true).is_err());
        assert!(ro_pol.verify_access(&other_str, None, false).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn bounded_outbound_queue_signals_stall_at_capacity_256() {
        let (tx_inner, _rx) = mpsc::channel::<NodeToHubFrame>(OUTBOUND_QUEUE_CAPACITY);
        let (stall_tx, stall_rx) = watch::channel(false);
        let out_tx = BoundedOutTx::new(tx_inner, stall_tx);

        for i in 0..OUTBOUND_QUEUE_CAPACITY {
            assert!(
                out_tx.try_send(NodeToHubFrame::Pong {
                    ts: i as u64,
                    active_jobs: 0
                }),
                "第 {i} 帧应顺利入队"
            );
            assert!(!*stall_rx.borrow());
        }

        // 第 257 帧队满：应返回 false 并触发 stall_rx=true（断开连接并取消在途请求）
        assert!(!out_tx.try_send(NodeToHubFrame::Pong {
            ts: 999,
            active_jobs: 0
        }));
        assert!(*stall_rx.borrow(), "出站队满后必须触发 stall 信号");
    }

    #[test]
    fn reconnect_backoff_jitter_stays_within_plus_minus_25_percent() {
        for base in [1_000u64, 2_000, 4_000, 8_000, 15_000] {
            let min_val = apply_backoff_jitter(base, 0.0);
            let mid_val = apply_backoff_jitter(base, 0.5);
            let max_val = apply_backoff_jitter(base, 1.0);
            assert_eq!(min_val, (base * 3) / 4);
            assert_eq!(mid_val, base);
            assert_eq!(max_val, (base * 5) / 4);
            for _ in 0..32 {
                let sample = apply_backoff_jitter(base, next_jitter_unit_sample());
                assert!(
                    (min_val..=max_val).contains(&sample),
                    "jitter {sample} 超出 [{min_val}, {max_val}]"
                );
            }
        }
    }
}
