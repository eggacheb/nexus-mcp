//! 独立单连接异步批量写线程（`80ms` / `64` 条合并进单个 `BEGIN IMMEDIATE` 事务，无锁入队、屏障截断与事务外安全增量 Vacuum）。

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rusqlite::{Connection, params};

use super::codec::encode_text;
use super::retention::{auto_archive_idle_sessions, clear_category, prune_expired};
use super::schema::{
    ClearCategory, PersistedJobRow, PersistedLogRow, PersistedSessionRow, PersistedToolCallRow,
    PruneReport,
};
use super::writer_ops::{
    exec_append_log, exec_archive_sessions, exec_purge_sessions, exec_restore_sessions,
    exec_set_sessions_pinned, exec_upsert_job, exec_upsert_session, exec_upsert_tool_call,
};

const CHANNEL_CAPACITY: usize = 4_096;
const MAX_BATCH_OPS: usize = 64;
const BATCH_COALESCE_MS: u64 = 80;
const IDLE_POLL_MS: u64 = 200;

pub(super) enum WriteOp {
    UpsertSession(PersistedSessionRow),
    DeleteSession(String),
    DeleteAllSessions,
    ArchiveSessions {
        session_ids: Vec<String>,
        archived_at: u64,
        ack: Option<SyncSender<Vec<String>>>,
    },
    RestoreSessions {
        session_ids: Vec<String>,
        ack: Option<SyncSender<Vec<PersistedSessionRow>>>,
    },
    SetSessionsPinned {
        session_ids: Vec<String>,
        pinned: bool,
        ack: Option<SyncSender<usize>>,
    },
    PurgeSessions {
        session_ids: Vec<String>,
        delete_tool_calls: bool,
        ack: Option<SyncSender<usize>>,
    },
    AutoArchiveIdle {
        idle_cutoff_ms: u64,
        now_ms: u64,
        protected_sids: HashSet<String>,
        ack: Option<SyncSender<Vec<String>>>,
    },
    PruneExpired {
        history_cutoff_ms: Option<u64>,
        log_cutoff_ms: u64,
        active_session_ids: HashSet<String>,
        ack: Option<SyncSender<PruneReport>>,
    },
    UpsertToolCall(PersistedToolCallRow),
    AbortSessionToolCalls {
        session_id: String,
        ended_at: u64,
        reason: String,
    },
    AbortAllToolCalls {
        ended_at: u64,
        reason: String,
    },
    UpsertJob(PersistedJobRow),
    AppendLog(PersistedLogRow),
    ClearCategory {
        category: ClearCategory,
        active_session_ids: HashSet<String>,
        now_ms: u64,
        ack: SyncSender<PruneReport>,
    },
    Flush(SyncSender<()>),
    Shutdown(SyncSender<()>),
}

impl WriteOp {
    fn is_barrier(&self) -> bool {
        matches!(
            self,
            Self::Flush(_)
                | Self::Shutdown(_)
                | Self::ClearCategory { .. }
                | Self::AutoArchiveIdle { .. }
                | Self::PruneExpired { .. }
                | Self::ArchiveSessions { ack: Some(_), .. }
                | Self::RestoreSessions { ack: Some(_), .. }
                | Self::SetSessionsPinned { ack: Some(_), .. }
                | Self::PurgeSessions { ack: Some(_), .. }
        )
    }
}

pub(super) fn spawn_writer(
    conn: Connection,
) -> (SyncSender<WriteOp>, Arc<AtomicBool>, JoinHandle<()>) {
    let (tx, rx) = mpsc::sync_channel::<WriteOp>(CHANNEL_CAPACITY);
    let closed = Arc::new(AtomicBool::new(false));
    let closed_bg = Arc::clone(&closed);
    let join = thread::Builder::new()
        .name("nexus-history-writer".into())
        .spawn(move || writer_loop(conn, rx, closed_bg))
        .expect("启动历史库写线程失败");
    (tx, closed, join)
}

/// 无锁异步入队：不经过任何 `Mutex`，长耗时 Vacuum 期间高频写操作可直接推入有界通道。
pub(super) fn enqueue_op(tx: &SyncSender<WriteOp>, closed: &AtomicBool, op: WriteOp) {
    if closed.load(Ordering::Acquire) {
        return;
    }
    match tx.try_send(op) {
        Ok(()) => {}
        Err(TrySendError::Full(important)) => {
            if !matches!(important, WriteOp::AppendLog(_)) && !closed.load(Ordering::Acquire) {
                let _ = tx.send(important);
            }
        }
        Err(TrySendError::Disconnected(_)) => {}
    }
}

/// 无锁同步控制调用：直接经 `SyncSender` 发送屏障指令并等待写线程提交后回执。
pub(super) fn send_sync_op<T: Default>(
    tx: &SyncSender<WriteOp>,
    closed: &AtomicBool,
    timeout: Duration,
    build: impl FnOnce(SyncSender<T>) -> WriteOp,
) -> T {
    if closed.load(Ordering::Acquire) {
        return T::default();
    }
    let (ack_tx, ack_rx) = mpsc::sync_channel(1);
    if tx.send(build(ack_tx)).is_err() {
        return T::default();
    }
    ack_rx.recv_timeout(timeout).unwrap_or_default()
}

pub(super) fn shutdown_writer(
    tx: &SyncSender<WriteOp>,
    closed: &AtomicBool,
    join_slot: &Mutex<Option<JoinHandle<()>>>,
    timeout: Duration,
) {
    let Ok(mut guard) = join_slot.lock() else {
        return;
    };
    if guard.is_none() {
        return;
    }
    closed.store(true, Ordering::Release);
    let (ack_tx, ack_rx) = mpsc::sync_channel(1);
    let finished = match tx.try_send(WriteOp::Shutdown(ack_tx)) {
        Ok(()) => !matches!(
            ack_rx.recv_timeout(timeout),
            Err(mpsc::RecvTimeoutError::Timeout)
        ),
        Err(TrySendError::Full(op)) => {
            if tx.send(op).is_ok() {
                !matches!(
                    ack_rx.recv_timeout(timeout),
                    Err(mpsc::RecvTimeoutError::Timeout)
                )
            } else {
                true
            }
        }
        Err(TrySendError::Disconnected(_)) => true,
    };
    if finished
        && let Some(jh) = guard.take()
    {
        let _ = jh.join();
    }
}

pub(super) fn drop_writer(
    tx: &SyncSender<WriteOp>,
    closed: &AtomicBool,
    join_slot: &Mutex<Option<JoinHandle<()>>>,
) {
    let jh_opt = join_slot.lock().ok().and_then(|mut g| g.take());
    if let Some(jh) = jh_opt {
        closed.store(true, Ordering::Release);
        let (ack_tx, _ack_rx) = mpsc::sync_channel(1);
        let _ = tx.try_send(WriteOp::Shutdown(ack_tx));
        let _ = jh.join();
    }
}

fn writer_loop(mut conn: Connection, rx: Receiver<WriteOp>, closed: Arc<AtomicBool>) {
    let mut batch: Vec<WriteOp> = Vec::with_capacity(MAX_BATCH_OPS);
    let mut pending_shutdown_ack: Option<SyncSender<()>> = None;

    loop {
        let first = loop {
            match rx.recv_timeout(Duration::from_millis(IDLE_POLL_MS)) {
                Ok(op) => break Some(op),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if closed.load(Ordering::Acquire) {
                        break None;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break None,
            }
        };
        let Some(first) = first else {
            break;
        };
        batch.clear();
        batch.push(first);

        let deadline = Instant::now() + Duration::from_millis(BATCH_COALESCE_MS);
        while batch.len() < MAX_BATCH_OPS {
            if batch.last().is_some_and(WriteOp::is_barrier) {
                break;
            }
            let remain = deadline.saturating_duration_since(Instant::now());
            if remain.is_zero() {
                while batch.len() < MAX_BATCH_OPS {
                    if batch.last().is_some_and(WriteOp::is_barrier) {
                        break;
                    }
                    match rx.try_recv() {
                        Ok(op) => batch.push(op),
                        Err(_) => break,
                    }
                }
                break;
            }
            match rx.recv_timeout(remain) {
                Ok(op) => batch.push(op),
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }

        apply_batch(&mut conn, &mut batch, &mut pending_shutdown_ack);
        if pending_shutdown_ack.is_some() || closed.load(Ordering::Acquire) {
            break;
        }
    }

    // 关停排空：完整落盘通道内所有残余操作，完成 WAL 检查点并释放文件句柄后再发送关停 ACK
    while let Ok(op) = rx.try_recv() {
        batch.push(op);
        if batch.len() >= MAX_BATCH_OPS || batch.last().is_some_and(WriteOp::is_barrier) {
            apply_batch(&mut conn, &mut batch, &mut pending_shutdown_ack);
        }
    }
    if !batch.is_empty() {
        apply_batch(&mut conn, &mut batch, &mut pending_shutdown_ack);
    }
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
    drop(conn);
    if let Some(ack) = pending_shutdown_ack {
        let _ = ack.send(());
    }
}

enum DeferredAck {
    Prune(SyncSender<PruneReport>, PruneReport),
    VecStr(SyncSender<Vec<String>>, Vec<String>),
    Sessions(SyncSender<Vec<PersistedSessionRow>>, Vec<PersistedSessionRow>),
    Count(SyncSender<usize>, usize),
    Unit(SyncSender<()>),
}

impl DeferredAck {
    fn send_committed(self) {
        match self {
            Self::Prune(tx, rep) => { let _ = tx.send(rep); }
            Self::VecStr(tx, list) => { let _ = tx.send(list); }
            Self::Sessions(tx, list) => { let _ = tx.send(list); }
            Self::Count(tx, n) => { let _ = tx.send(n); }
            Self::Unit(tx) => { let _ = tx.send(()); }
        }
    }

    fn send_rolled_back(self) {
        match self {
            Self::Prune(tx, _) => { let _ = tx.send(PruneReport::default()); }
            Self::VecStr(tx, _) => { let _ = tx.send(Vec::new()); }
            Self::Sessions(tx, _) => { let _ = tx.send(Vec::new()); }
            Self::Count(tx, _) => { let _ = tx.send(0); }
            Self::Unit(tx) => { let _ = tx.send(()); }
        }
    }
}

fn send_abort_fallback_for_op(op: WriteOp, pending_shutdown_ack: &mut Option<SyncSender<()>>) {
    match op {
        WriteOp::ArchiveSessions { ack: Some(tx), .. }
        | WriteOp::AutoArchiveIdle { ack: Some(tx), .. } => { let _ = tx.send(Vec::new()); }
        WriteOp::RestoreSessions { ack: Some(tx), .. } => { let _ = tx.send(Vec::new()); }
        WriteOp::SetSessionsPinned { ack: Some(tx), .. }
        | WriteOp::PurgeSessions { ack: Some(tx), .. } => { let _ = tx.send(0); }
        WriteOp::PruneExpired { ack: Some(tx), .. }
        | WriteOp::ClearCategory { ack: tx, .. } => { let _ = tx.send(PruneReport::default()); }
        WriteOp::Flush(tx) => { let _ = tx.send(()); }
        WriteOp::Shutdown(ack) => {
            if let Some(prev) = pending_shutdown_ack.replace(ack) {
                let _ = prev.send(());
            }
        }
        _ => {}
    }
}

fn tx_has_freelist_pages(tx: &Connection) -> bool {
    tx.query_row("PRAGMA freelist_count;", [], |r| r.get::<_, i64>(0))
        .unwrap_or(0)
        > 0
}

/// 严格在显式事务提交完成（autocommit 模式）之后独立执行增量 Vacuum 与 WAL 检查点。
fn run_post_commit_maintenance(conn: &Connection, full_vacuum: bool, post_vacuum: bool) {
    if full_vacuum {
        let auto_vac: i64 = conn
            .query_row("PRAGMA auto_vacuum;", [], |r| r.get(0))
            .unwrap_or(0);
        if auto_vac == 2 {
            if let Err(e) = conn.execute_batch("PRAGMA incremental_vacuum;") {
                eprintln!("[nexus-history-db] 执行全量 incremental_vacuum 失败: {e}");
            }
        } else if let Err(e) = conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL; VACUUM;") {
            eprintln!("[nexus-history-db] 升级 auto_vacuum=INCREMENTAL 并执行 VACUUM 失败: {e}");
        }
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    } else if post_vacuum {
        if let Err(e) = conn.execute_batch("PRAGMA incremental_vacuum(200);") {
            eprintln!("[nexus-history-db] 执行增量 incremental_vacuum(200) 失败: {e}");
        }
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
    }
}

fn apply_batch(
    conn: &mut Connection,
    batch: &mut Vec<WriteOp>,
    pending_shutdown_ack: &mut Option<SyncSender<()>>,
) {
    if batch.is_empty() {
        return;
    }

    let tx = match conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate) {
        Ok(tx) => tx,
        Err(e) => {
            eprintln!(
                "[nexus-history-db] 开启 BEGIN IMMEDIATE 事务失败，回退回执 ({} ops): {e}",
                batch.len()
            );
            for op in batch.drain(..) {
                send_abort_fallback_for_op(op, pending_shutdown_ack);
            }
            return;
        }
    };

    let mut post_vacuum = false;
    let mut full_vacuum = false;
    let mut deferred_acks: Vec<DeferredAck> = Vec::new();

    for op in batch.drain(..) {
        match op {
            WriteOp::UpsertSession(row) => exec_upsert_session(&tx, &row),
            WriteOp::DeleteSession(sid) => {
                let _ = tx.execute("DELETE FROM sessions WHERE session_id = ?1", params![sid]);
            }
            WriteOp::DeleteAllSessions => {
                let _ = tx.execute("DELETE FROM sessions", []);
            }
            WriteOp::ArchiveSessions {
                session_ids,
                archived_at,
                ack,
            } => {
                let archived = exec_archive_sessions(&tx, &session_ids, archived_at);
                if let Some(a) = ack {
                    deferred_acks.push(DeferredAck::VecStr(a, archived));
                }
            }
            WriteOp::RestoreSessions { session_ids, ack } => {
                let restored = exec_restore_sessions(&tx, &session_ids);
                if let Some(a) = ack {
                    deferred_acks.push(DeferredAck::Sessions(a, restored));
                }
            }
            WriteOp::SetSessionsPinned {
                session_ids,
                pinned,
                ack,
            } => {
                let updated = exec_set_sessions_pinned(&tx, &session_ids, pinned);
                if let Some(a) = ack {
                    deferred_acks.push(DeferredAck::Count(a, updated));
                }
            }
            WriteOp::PurgeSessions {
                session_ids,
                delete_tool_calls,
                ack,
            } => {
                let deleted = exec_purge_sessions(&tx, &session_ids, delete_tool_calls);
                if deleted > 0 {
                    post_vacuum = true;
                }
                if let Some(a) = ack {
                    deferred_acks.push(DeferredAck::Count(a, deleted));
                }
            }
            WriteOp::AutoArchiveIdle {
                idle_cutoff_ms,
                now_ms,
                protected_sids,
                ack,
            } => {
                let archived =
                    auto_archive_idle_sessions(&tx, idle_cutoff_ms, now_ms, &protected_sids);
                if let Some(a) = ack {
                    deferred_acks.push(DeferredAck::VecStr(a, archived));
                }
            }
            WriteOp::PruneExpired {
                history_cutoff_ms,
                log_cutoff_ms,
                active_session_ids,
                ack,
            } => {
                let rep = prune_expired(&tx, history_cutoff_ms, log_cutoff_ms, &active_session_ids);
                if rep.deleted_logs
                    + rep.deleted_tool_calls
                    + rep.deleted_jobs
                    + rep.deleted_sessions
                    > 0
                {
                    post_vacuum = true;
                }
                if let Some(a) = ack {
                    deferred_acks.push(DeferredAck::Prune(a, rep));
                }
            }
            WriteOp::UpsertToolCall(row) => exec_upsert_tool_call(&tx, &row),
            WriteOp::AbortSessionToolCalls {
                session_id,
                ended_at,
                reason,
            } => {
                let (enc, blob, raw_len) = encode_text(&reason);
                let short: String = session_id.chars().take(8).collect();
                let _ = tx.execute(
                    "UPDATE tool_calls
                     SET status = 'error',
                         ended_at = ?1,
                         duration_ms = MAX(0, ?1 - started_at),
                         result_raw_len = ?2,
                         result_encoding = ?3,
                         result_blob = ?4,
                         is_error = 1
                     WHERE status = 'running' AND (session_id = ?5 OR sid = ?6)",
                    params![ended_at as i64, raw_len as i64, enc, blob, session_id, short],
                );
            }
            WriteOp::AbortAllToolCalls { ended_at, reason } => {
                let (enc, blob, raw_len) = encode_text(&reason);
                let _ = tx.execute(
                    "UPDATE tool_calls
                     SET status = 'error',
                         ended_at = ?1,
                         duration_ms = MAX(0, ?1 - started_at),
                         result_raw_len = ?2,
                         result_encoding = ?3,
                         result_blob = ?4,
                         is_error = 1
                     WHERE status = 'running'",
                    params![ended_at as i64, raw_len as i64, enc, blob],
                );
            }
            WriteOp::UpsertJob(row) => exec_upsert_job(&tx, &row),
            WriteOp::AppendLog(row) => exec_append_log(&tx, &row),
            WriteOp::ClearCategory {
                category,
                active_session_ids,
                now_ms,
                ack,
            } => {
                let rep = clear_category(&tx, category, &active_session_ids, now_ms);
                let deleted_total = rep.deleted_logs
                    + rep.deleted_tool_calls
                    + rep.deleted_jobs
                    + rep.deleted_sessions;
                if !matches!(category, ClearCategory::DiskLogs)
                    && (deleted_total > 0 || tx_has_freelist_pages(&tx))
                {
                    post_vacuum = true;
                    full_vacuum = true;
                }
                deferred_acks.push(DeferredAck::Prune(ack, rep));
            }
            WriteOp::Flush(ack) => deferred_acks.push(DeferredAck::Unit(ack)),
            WriteOp::Shutdown(ack) => {
                // 不提前 break，确保同批次排在 Shutdown 之后的写操作全部落盘后再由 writer_loop 排空收尾
                if let Some(prev) = pending_shutdown_ack.replace(ack) {
                    let _ = prev.send(());
                }
            }
        }
    }

    match tx.commit() {
        Ok(()) => {
            run_post_commit_maintenance(conn, full_vacuum, post_vacuum);
            for item in deferred_acks {
                item.send_committed();
            }
        }
        Err(e) => {
            eprintln!("[nexus-history-db] 提交写事务失败，本批次已回滚: {e}");
            for item in deferred_acks {
                item.send_rolled_back();
            }
        }
    }
}
