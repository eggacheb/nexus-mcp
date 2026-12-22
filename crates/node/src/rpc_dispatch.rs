use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use nexus_executor::wire::{NodeToHubFrame, StreamDirection};
use nexus_executor::{handle_value_with_policy, is_control_value};
use serde_json::{Value, json};

use crate::pairing::ensure_node_local_shell_spec;
use crate::stream_server::handle_stream_open;
use crate::ws_loop::{BoundedOutTx, NodeRuntimeState};

pub(super) fn dispatch_fs_browse_frame(
    state: &Arc<NodeRuntimeState>,
    out_tx: &BoundedOutTx,
    req_id: u64,
    path: Option<String>,
    bypass_grants: bool,
) {
    let st = Arc::clone(state);
    let tx = out_tx.clone();
    tokio::spawn(async move {
        let Ok(permit) = Arc::clone(&st.control_sem).acquire_owned().await else {
            return;
        };
        let pol = st.effective_policy(bypass_grants);
        let payload = json!({
            "id": req_id,
            "op": "list_dir",
            "path": path
        });
        let response = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            handle_value_with_policy(payload, &AtomicBool::new(false), pol.as_ref())
        })
        .await
        .unwrap_or_else(
            |e| json!({ "id": req_id, "ok": false, "error": format!("线程异常: {e}") }),
        );
        let _ = tx.try_send(NodeToHubFrame::FsBrowseRes { req_id, response });
    });
}

pub(super) fn dispatch_exec_frame(
    state: &Arc<NodeRuntimeState>,
    out_tx: &BoundedOutTx,
    inflight_cancels: &Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>>,
    req_id: u64,
    mut payload: Value,
) {
    let st = Arc::clone(state);
    let tx = out_tx.clone();
    let cancels = Arc::clone(inflight_cancels);
    let cancel_flag = Arc::new(AtomicBool::new(false));
    if let Ok(mut map) = cancels.lock() {
        map.insert(req_id, Arc::clone(&cancel_flag));
    }
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("id".to_string(), json!(req_id));
    }
    ensure_node_local_shell_spec(&mut payload);
    let is_ctrl = is_control_value(&payload);
    tokio::spawn(async move {
        let sem = if is_ctrl {
            Arc::clone(&st.control_sem)
        } else {
            Arc::clone(&st.ordinary_sem)
        };
        let Ok(permit) = sem.acquire_owned().await else {
            return;
        };
        if cancel_flag.load(Ordering::Acquire) {
            if let Ok(mut map) = cancels.lock() {
                map.remove(&req_id);
            }
            let _ = tx.try_send(NodeToHubFrame::ExecRes {
                req_id,
                response: json!({ "id": req_id, "ok": false, "error": "请求在排队期间已取消" }),
            });
            return;
        }
        st.active_execs.fetch_add(1, Ordering::Relaxed);
        let pol = st.effective_policy(false);
        let cf = Arc::clone(&cancel_flag);
        let response = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            if cf.load(Ordering::Acquire) {
                return json!({ "id": req_id, "ok": false, "error": "请求已取消" });
            }
            handle_value_with_policy(payload, &cf, pol.as_ref())
        })
        .await
        .unwrap_or_else(
            |e| json!({ "id": req_id, "ok": false, "error": format!("执行线程崩溃: {e}") }),
        );
        st.active_execs.fetch_sub(1, Ordering::Relaxed);
        if let Ok(mut map) = cancels.lock() {
            map.remove(&req_id);
        }
        let _ = tx.try_send(NodeToHubFrame::ExecRes { req_id, response });
    });
}

#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_stream_open_frame(
    state: &Arc<NodeRuntimeState>,
    out_tx: &BoundedOutTx,
    ticket: String,
    direction: StreamDirection,
    root: String,
    path: String,
    overwrite: bool,
    max_bytes: Option<u64>,
    strict_move_fingerprint: Option<nexus_executor::wire::SourceFileFingerprint>,
) {
    let st = Arc::clone(state);
    let tx = out_tx.clone();
    tokio::spawn(async move {
        let Ok(_permit) = st.stream_sem.acquire().await else {
            return;
        };
        handle_stream_open(
            Arc::clone(&st),
            tx,
            ticket,
            direction,
            root,
            path,
            overwrite,
            max_bytes,
            strict_move_fingerprint,
        )
        .await;
    });
}
