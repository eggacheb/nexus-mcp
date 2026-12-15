//! 独立单连接异步批量写线程（`80ms` / `64` 条合并进单个 `BEGIN IMMEDIATE` 事务，零阻塞业务路径）。

use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rusqlite::{Connection, params};

use crate::sessions::RECENT_ACTIVE_MS;
use crate::tool_calls::{ToolCallSource, ToolCallStatus};

use super::codec::{
    MAX_JOB_COMMAND_STORAGE_BYTES, MAX_JOB_OUTPUT_STORAGE_BYTES, MAX_LOG_LINE_STORAGE_BYTES,
    MAX_TOOL_ARGS_STORAGE_BYTES, MAX_TOOL_RESULT_STORAGE_BYTES, cap_utf8_text, encode_text,
};
use super::schema::{
    ClearCategory, PersistedJobRow, PersistedLogRow, PersistedSessionRow, PersistedToolCallRow,
    PruneReport,
};

const CHANNEL_CAPACITY: usize = 4_096;
const MAX_BATCH_OPS: usize = 64;
const BATCH_COALESCE_MS: u64 = 80;
const DAY_MS: u64 = 86_400_000;

pub enum WriteOp {
    UpsertSession(PersistedSessionRow),
    DeleteSession(String),
    DeleteAllSessions,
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
    SweepRetention {
        retention_days: u32,
        now_ms: u64,
        ack: Option<SyncSender<PruneReport>>,
    },
    ClearCategory {
        category: ClearCategory,
        now_ms: u64,
        ack: SyncSender<PruneReport>,
    },
    Flush(SyncSender<()>),
    Shutdown(SyncSender<()>),
}

pub struct HistoryWriter {
    tx: Option<SyncSender<WriteOp>>,
    join: Option<JoinHandle<()>>,
}

impl HistoryWriter {
    pub fn spawn(conn: Connection) -> Self {
        let (tx, rx) = mpsc::sync_channel::<WriteOp>(CHANNEL_CAPACITY);
        let join = thread::Builder::new()
            .name("nexus-history-writer".into())
            .spawn(move || writer_loop(conn, rx))
            .expect("启动历史库写线程失败");
        Self {
            tx: Some(tx),
            join: Some(join),
        }
    }

    pub fn enqueue(&self, op: WriteOp) {
        let Some(ref tx) = self.tx else {
            return;
        };
        match tx.try_send(op) {
            Ok(()) => {}
            Err(TrySendError::Full(important)) => {
                // 日志流在高负载满队列时允许丢弃最末端非关键日志，但会话/任务/控制命令用短阻塞兜底不丢
                if !matches!(important, WriteOp::AppendLog(_)) {
                    let _ = tx.send(important);
                }
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    pub fn sweep_retention_sync(&self, retention_days: u32, now_ms: u64) -> PruneReport {
        let Some(ref tx) = self.tx else {
            return PruneReport::default();
        };
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        let _ = tx.send(WriteOp::SweepRetention {
            retention_days,
            now_ms,
            ack: Some(ack_tx),
        });
        ack_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_default()
    }

    pub fn clear_category_sync(&self, category: ClearCategory, now_ms: u64) -> PruneReport {
        let Some(ref tx) = self.tx else {
            return PruneReport::default();
        };
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        let _ = tx.send(WriteOp::ClearCategory {
            category,
            now_ms,
            ack: ack_tx,
        });
        ack_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_default()
    }

    pub fn flush_sync(&self, timeout: Duration) {
        let Some(ref tx) = self.tx else {
            return;
        };
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if tx.send(WriteOp::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv_timeout(timeout);
        }
    }

    pub fn shutdown_sync(&mut self, timeout: Duration) {
        if let Some(ref tx) = self.tx {
            let (ack_tx, ack_rx) = mpsc::sync_channel(1);
            if tx.send(WriteOp::Shutdown(ack_tx)).is_ok() && ack_rx.recv_timeout(timeout).is_ok() {
                drop(self.tx.take());
                if let Some(jh) = self.join.take() {
                    let _ = jh.join();
                }
            }
        }
    }
}

impl Drop for HistoryWriter {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(jh) = self.join.take() {
            let _ = jh.join();
        }
    }
}

fn writer_loop(mut conn: Connection, rx: Receiver<WriteOp>) {
    let mut batch: Vec<WriteOp> = Vec::with_capacity(MAX_BATCH_OPS);
    loop {
        let first = match rx.recv() {
            Ok(op) => op,
            Err(_) => break,
        };
        batch.clear();
        batch.push(first);

        let deadline = Instant::now() + Duration::from_millis(BATCH_COALESCE_MS);
        while batch.len() < MAX_BATCH_OPS {
            let has_barrier = batch.last().is_some_and(|op| {
                matches!(
                    op,
                    WriteOp::Flush(_)
                        | WriteOp::Shutdown(_)
                        | WriteOp::SweepRetention { ack: Some(_), .. }
                        | WriteOp::ClearCategory { .. }
                )
            });
            if has_barrier {
                break;
            }
            let remain = deadline.saturating_duration_since(Instant::now());
            if remain.is_zero() {
                while batch.len() < MAX_BATCH_OPS {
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

        let should_exit = apply_batch(&mut conn, &mut batch);
        if should_exit {
            break;
        }
    }
    // 排空通道内可能残留的全部尾项并执行 WAL 检查点，确保 Drop/退出零丢数
    while let Ok(op) = rx.try_recv() {
        batch.push(op);
        if batch.len() >= MAX_BATCH_OPS {
            let _ = apply_batch(&mut conn, &mut batch);
        }
    }
    if !batch.is_empty() {
        let _ = apply_batch(&mut conn, &mut batch);
    }
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
}

fn apply_batch(conn: &mut Connection, batch: &mut Vec<WriteOp>) -> bool {
    let mut post_vacuum = false;
    let mut full_vacuum = false;
    let mut flush_acks: Vec<SyncSender<()>> = Vec::new();
    let mut shutdown_ack: Option<SyncSender<()>> = None;
    let mut prune_acks: Vec<(SyncSender<PruneReport>, PruneReport)> = Vec::new();

    if let Ok(tx) = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate) {
        for op in batch.drain(..) {
            match op {
                WriteOp::UpsertSession(row) => exec_upsert_session(&tx, &row),
                WriteOp::DeleteSession(sid) => {
                    let _ = tx.execute("DELETE FROM sessions WHERE session_id = ?1", params![sid]);
                }
                WriteOp::DeleteAllSessions => {
                    let _ = tx.execute("DELETE FROM sessions", []);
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
                WriteOp::SweepRetention {
                    retention_days,
                    now_ms,
                    ack,
                } => {
                    let rep = exec_sweep_retention(&tx, retention_days, now_ms);
                    if rep.deleted_logs
                        + rep.deleted_tool_calls
                        + rep.deleted_jobs
                        + rep.deleted_sessions
                        > 0
                    {
                        post_vacuum = true;
                    }
                    if let Some(a) = ack {
                        prune_acks.push((a, rep));
                    }
                }
                WriteOp::ClearCategory {
                    category,
                    now_ms,
                    ack,
                } => {
                    let rep = exec_clear_category(&tx, category, now_ms);
                    post_vacuum = true;
                    full_vacuum = true;
                    prune_acks.push((ack, rep));
                }
                WriteOp::Flush(ack) => flush_acks.push(ack),
                WriteOp::Shutdown(ack) => {
                    shutdown_ack = Some(ack);
                    break;
                }
            }
        }
        let _ = tx.commit();
    }

    if full_vacuum {
        let _ = conn.execute_batch(
            "PRAGMA incremental_vacuum;
             PRAGMA wal_checkpoint(TRUNCATE);",
        );
    } else if post_vacuum {
        let _ = conn.execute_batch(
            "PRAGMA incremental_vacuum(512);
             PRAGMA wal_checkpoint(PASSIVE);",
        );
    }

    for (ack, rep) in prune_acks {
        let _ = ack.send(rep);
    }
    for ack in flush_acks {
        let _ = ack.send(());
    }
    if let Some(ack) = shutdown_ack {
        let _ = ack.send(());
        return true;
    }
    false
}

fn exec_upsert_session(tx: &Connection, r: &PersistedSessionRow) {
    let sub_i64 = r.meta.is_subagent.map(|b| if b { 1i64 } else { 0i64 });
    let _ = tx.execute(
        "INSERT INTO sessions (
            session_id, created_at, last_seen, status, resumable, tool_call_count,
            target_id, client_name, web_provider, web_chat_id, web_url, web_title,
            agent_role, is_subagent, parent_session_id
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
         ON CONFLICT(session_id) DO UPDATE SET
            created_at = MIN(sessions.created_at, excluded.created_at),
            last_seen = MAX(sessions.last_seen, excluded.last_seen),
            status = excluded.status,
            resumable = excluded.resumable,
            tool_call_count = MAX(sessions.tool_call_count, excluded.tool_call_count),
            target_id = excluded.target_id,
            client_name = COALESCE(excluded.client_name, sessions.client_name),
            web_provider = excluded.web_provider,
            web_chat_id = excluded.web_chat_id,
            web_url = excluded.web_url,
            web_title = excluded.web_title,
            agent_role = excluded.agent_role,
            is_subagent = excluded.is_subagent,
            parent_session_id = COALESCE(excluded.parent_session_id, sessions.parent_session_id)",
        params![
            r.session_id,
            r.created_at as i64,
            r.last_seen as i64,
            r.status,
            if r.resumable { 1i64 } else { 0i64 },
            r.tool_call_count as i64,
            r.target_id,
            r.client_name,
            r.meta.web_provider,
            r.meta.web_chat_id,
            r.meta.web_url,
            r.meta.web_title,
            r.meta.agent_role,
            sub_i64,
            r.meta.parent_session_id,
        ],
    );
}

fn exec_upsert_tool_call(tx: &Connection, r: &PersistedToolCallRow) {
    let src_str = match r.source {
        ToolCallSource::Builtin => "builtin",
        ToolCallSource::Upstream => "upstream",
    };
    let st_str = match r.status {
        ToolCallStatus::Running => "running",
        ToolCallStatus::Ok => "ok",
        ToolCallStatus::Error => "error",
    };
    let (capped_args, args_extra_trunc) = cap_utf8_text(&r.args, MAX_TOOL_ARGS_STORAGE_BYTES);
    let (args_enc, args_blob, args_raw_len) = encode_text(&capped_args);
    let (res_enc, res_blob, res_raw_len, res_trunc) = match r.result_preview {
        Some(ref p) => {
            let (capped_res, extra_trunc) = cap_utf8_text(p, MAX_TOOL_RESULT_STORAGE_BYTES);
            let (enc, blob, raw_len) = encode_text(&capped_res);
            (Some(enc), Some(blob), raw_len, r.result_truncated || extra_trunc)
        }
        None => (None, None, 0usize, r.result_truncated),
    };
    let _ = tx.execute(
        "INSERT INTO tool_calls (
            id, seq, session_id, sid, tool, source, upstream_id, target_id, status,
            started_at, ended_at, duration_ms, args_raw_len, args_encoding, args_blob,
            args_truncated, result_raw_len, result_encoding, result_blob, result_truncated, is_error
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)
         ON CONFLICT(id) DO UPDATE SET
            target_id = COALESCE(excluded.target_id, tool_calls.target_id),
            status = excluded.status,
            ended_at = COALESCE(excluded.ended_at, tool_calls.ended_at),
            duration_ms = COALESCE(excluded.duration_ms, tool_calls.duration_ms),
            result_raw_len = CASE WHEN excluded.result_blob IS NOT NULL THEN excluded.result_raw_len ELSE tool_calls.result_raw_len END,
            result_encoding = COALESCE(excluded.result_encoding, tool_calls.result_encoding),
            result_blob = COALESCE(excluded.result_blob, tool_calls.result_blob),
            result_truncated = MAX(tool_calls.result_truncated, excluded.result_truncated),
            is_error = excluded.is_error",
        params![
            r.id,
            r.seq as i64,
            r.session_id,
            r.sid,
            r.tool,
            src_str,
            r.upstream_id,
            r.target_id,
            st_str,
            r.started_at as i64,
            r.ended_at.map(|v| v as i64),
            r.duration_ms.map(|v| v as i64),
            args_raw_len as i64,
            args_enc,
            args_blob,
            if r.args_truncated || args_extra_trunc { 1i64 } else { 0i64 },
            res_raw_len as i64,
            res_enc,
            res_blob,
            if res_trunc { 1i64 } else { 0i64 },
            if r.is_error { 1i64 } else { 0i64 },
        ],
    );
    let _ = tx.execute(
        "INSERT INTO meta(key, val) VALUES ('tool_call_seq', ?1)
         ON CONFLICT(key) DO UPDATE SET val = CASE WHEN CAST(excluded.val AS INTEGER) > CAST(meta.val AS INTEGER) THEN excluded.val ELSE meta.val END",
        params![r.seq.to_string()],
    );
}

fn exec_upsert_job(tx: &Connection, r: &PersistedJobRow) {
    let (capped_cmd, _) = cap_utf8_text(&r.command, MAX_JOB_COMMAND_STORAGE_BYTES);
    let (cmd_enc, cmd_blob, cmd_raw_len) = encode_text(&capped_cmd);

    if let Some(ref out_txt) = r.output {
        let (capped_out, _) = cap_utf8_text(out_txt, MAX_JOB_OUTPUT_STORAGE_BYTES);
        let (out_enc, out_blob, out_raw_len) = encode_text(&capped_out);
        let _ = tx.execute(
            "INSERT INTO jobs_history (
                job_key, job_id, node_id, node_label, pid, origin, status, exit_code,
                terminated_reason, started_at_ms, updated_at_ms, elapsed_ms, total_bytes,
                omitted_bytes, spill_capped, cwd, scope, target_id, target_label, session_id,
                command_summary, command_raw_len, command_encoding, command_blob,
                output_raw_len, output_encoding, output_blob
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27
             )
             ON CONFLICT(job_key) DO UPDATE SET
                node_label = excluded.node_label,
                pid = COALESCE(excluded.pid, jobs_history.pid),
                status = excluded.status,
                exit_code = COALESCE(excluded.exit_code, jobs_history.exit_code),
                terminated_reason = CASE
                    WHEN excluded.terminated_reason IS NOT NULL THEN excluded.terminated_reason
                    WHEN excluded.status = 'running' OR excluded.exit_code IS NOT NULL THEN NULL
                    ELSE jobs_history.terminated_reason
                END,
                updated_at_ms = MAX(jobs_history.updated_at_ms, excluded.updated_at_ms),
                elapsed_ms = MAX(jobs_history.elapsed_ms, excluded.elapsed_ms),
                total_bytes = MAX(jobs_history.total_bytes, excluded.total_bytes),
                omitted_bytes = MAX(jobs_history.omitted_bytes, excluded.omitted_bytes),
                spill_capped = MAX(jobs_history.spill_capped, excluded.spill_capped),
                command_summary = CASE WHEN excluded.command_summary != '' THEN excluded.command_summary ELSE jobs_history.command_summary END,
                command_raw_len = CASE WHEN excluded.command_raw_len > 0 THEN excluded.command_raw_len ELSE jobs_history.command_raw_len END,
                command_encoding = CASE WHEN excluded.command_raw_len > 0 THEN excluded.command_encoding ELSE jobs_history.command_encoding END,
                command_blob = CASE WHEN excluded.command_raw_len > 0 THEN excluded.command_blob ELSE jobs_history.command_blob END,
                output_raw_len = CASE WHEN excluded.output_raw_len >= jobs_history.output_raw_len THEN excluded.output_raw_len ELSE jobs_history.output_raw_len END,
                output_encoding = CASE WHEN excluded.output_raw_len >= jobs_history.output_raw_len THEN excluded.output_encoding ELSE jobs_history.output_encoding END,
                output_blob = CASE WHEN excluded.output_raw_len >= jobs_history.output_raw_len THEN excluded.output_blob ELSE jobs_history.output_blob END",
            params![
                r.job_key,
                r.job_id,
                r.node_id,
                r.node_label,
                r.pid.map(|v| v as i64),
                r.origin,
                r.status,
                r.exit_code,
                r.terminated_reason,
                r.started_at_ms as i64,
                r.updated_at_ms as i64,
                r.elapsed_ms as i64,
                r.total_bytes as i64,
                r.omitted_bytes as i64,
                if r.spill_capped { 1i64 } else { 0i64 },
                r.cwd,
                r.scope,
                r.target_id,
                r.target_label,
                r.session_id,
                r.command_summary,
                cmd_raw_len as i64,
                cmd_enc,
                cmd_blob,
                out_raw_len as i64,
                out_enc,
                out_blob,
            ],
        );
    } else {
        let _ = tx.execute(
            "INSERT INTO jobs_history (
                job_key, job_id, node_id, node_label, pid, origin, status, exit_code,
                terminated_reason, started_at_ms, updated_at_ms, elapsed_ms, total_bytes,
                omitted_bytes, spill_capped, cwd, scope, target_id, target_label, session_id,
                command_summary, command_raw_len, command_encoding, command_blob,
                output_raw_len, output_encoding, output_blob
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                ?18, ?19, ?20, ?21, ?22, ?23, ?24, 0, 0, X''
             )
             ON CONFLICT(job_key) DO UPDATE SET
                node_label = excluded.node_label,
                pid = COALESCE(excluded.pid, jobs_history.pid),
                status = excluded.status,
                exit_code = COALESCE(excluded.exit_code, jobs_history.exit_code),
                terminated_reason = CASE
                    WHEN excluded.terminated_reason IS NOT NULL THEN excluded.terminated_reason
                    WHEN excluded.status = 'running' OR excluded.exit_code IS NOT NULL THEN NULL
                    ELSE jobs_history.terminated_reason
                END,
                updated_at_ms = MAX(jobs_history.updated_at_ms, excluded.updated_at_ms),
                elapsed_ms = MAX(jobs_history.elapsed_ms, excluded.elapsed_ms),
                total_bytes = MAX(jobs_history.total_bytes, excluded.total_bytes),
                omitted_bytes = MAX(jobs_history.omitted_bytes, excluded.omitted_bytes),
                spill_capped = MAX(jobs_history.spill_capped, excluded.spill_capped),
                command_summary = CASE WHEN excluded.command_summary != '' THEN excluded.command_summary ELSE jobs_history.command_summary END,
                command_raw_len = CASE WHEN excluded.command_raw_len > 0 THEN excluded.command_raw_len ELSE jobs_history.command_raw_len END,
                command_encoding = CASE WHEN excluded.command_raw_len > 0 THEN excluded.command_encoding ELSE jobs_history.command_encoding END,
                command_blob = CASE WHEN excluded.command_raw_len > 0 THEN excluded.command_blob ELSE jobs_history.command_blob END",
            params![
                r.job_key,
                r.job_id,
                r.node_id,
                r.node_label,
                r.pid.map(|v| v as i64),
                r.origin,
                r.status,
                r.exit_code,
                r.terminated_reason,
                r.started_at_ms as i64,
                r.updated_at_ms as i64,
                r.elapsed_ms as i64,
                r.total_bytes as i64,
                r.omitted_bytes as i64,
                if r.spill_capped { 1i64 } else { 0i64 },
                r.cwd,
                r.scope,
                r.target_id,
                r.target_label,
                r.session_id,
                r.command_summary,
                cmd_raw_len as i64,
                cmd_enc,
                cmd_blob,
            ],
        );
    }

    if r.node_id == "local"
        && let Some(seq) = r.job_id.strip_prefix("job-").and_then(|s| s.parse::<u64>().ok())
    {
        let _ = tx.execute(
            "INSERT INTO meta(key, val) VALUES ('job_seq', ?1)
             ON CONFLICT(key) DO UPDATE SET val = CASE WHEN CAST(excluded.val AS INTEGER) > CAST(meta.val AS INTEGER) THEN excluded.val ELSE meta.val END",
            params![seq.to_string()],
        );
    }
}

fn exec_append_log(tx: &Connection, r: &PersistedLogRow) {
    let (capped_line, _) = cap_utf8_text(&r.line, MAX_LOG_LINE_STORAGE_BYTES);
    let (enc, blob, raw_len) = encode_text(&capped_line);
    let _ = tx.execute(
        "INSERT INTO service_logs (ts_ms, level, sid, event, line_raw_len, line_encoding, line_blob)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            r.ts_ms as i64,
            r.level,
            r.sid,
            r.event,
            raw_len as i64,
            enc,
            blob
        ],
    );
}

fn exec_sweep_retention(tx: &Connection, retention_days: u32, now_ms: u64) -> PruneReport {
    let mut rep = PruneReport::default();
    if retention_days > 0 {
        let cutoff = now_ms.saturating_sub((retention_days as u64).saturating_mul(DAY_MS)) as i64;
        rep.deleted_logs += tx
            .execute("DELETE FROM service_logs WHERE ts_ms < ?1", params![cutoff])
            .unwrap_or(0);
        rep.deleted_tool_calls += tx
            .execute(
                "DELETE FROM tool_calls WHERE status != 'running' AND started_at < ?1",
                params![cutoff],
            )
            .unwrap_or(0);
        rep.deleted_jobs += tx
            .execute(
                "DELETE FROM jobs_history WHERE status != 'running' AND updated_at_ms < ?1",
                params![cutoff],
            )
            .unwrap_or(0);
        rep.deleted_sessions += tx
            .execute(
                "DELETE FROM sessions WHERE status != 'active' AND last_seen < ?1",
                params![cutoff],
            )
            .unwrap_or(0);
    }
    // 硬性容量护栏：防止 retentionDays=0 时无界膨胀，并把超限淘汰行数计入清理报告
    rep.deleted_logs += tx
        .execute(
            "DELETE FROM service_logs WHERE seq NOT IN (SELECT seq FROM service_logs ORDER BY seq DESC LIMIT 100000)",
            [],
        )
        .unwrap_or(0);
    rep.deleted_tool_calls += tx
        .execute(
            "DELETE FROM tool_calls WHERE status != 'running' AND id NOT IN (SELECT id FROM tool_calls ORDER BY started_at DESC LIMIT 30000)",
            [],
        )
        .unwrap_or(0);
    rep.deleted_jobs += tx
        .execute(
            "DELETE FROM jobs_history WHERE status != 'running' AND job_key NOT IN (SELECT job_key FROM jobs_history ORDER BY started_at_ms DESC LIMIT 5000)",
            [],
        )
        .unwrap_or(0);
    rep.deleted_sessions += tx
        .execute(
            "DELETE FROM sessions WHERE status != 'active' AND session_id NOT IN (SELECT session_id FROM sessions ORDER BY last_seen DESC LIMIT 5000)",
            [],
        )
        .unwrap_or(0);
    rep
}

fn exec_clear_category(tx: &Connection, category: ClearCategory, now_ms: u64) -> PruneReport {
    let mut rep = PruneReport::default();
    let recent_cutoff = now_ms.saturating_sub(RECENT_ACTIVE_MS) as i64;
    match category {
        ClearCategory::Logs => {
            rep.deleted_logs = tx.execute("DELETE FROM service_logs", []).unwrap_or(0);
        }
        ClearCategory::ToolCalls => {
            rep.deleted_tool_calls = tx
                .execute("DELETE FROM tool_calls WHERE status != 'running'", [])
                .unwrap_or(0);
        }
        ClearCategory::Jobs => {
            rep.deleted_jobs = tx
                .execute("DELETE FROM jobs_history WHERE status != 'running'", [])
                .unwrap_or(0);
        }
        ClearCategory::Sessions => {
            rep.deleted_sessions = tx
                .execute(
                    "DELETE FROM sessions WHERE status != 'active' AND NOT (resumable = 1 AND status != 'ended' AND last_seen >= ?1)",
                    params![recent_cutoff],
                )
                .unwrap_or(0);
        }
        ClearCategory::All => {
            rep.deleted_logs = tx.execute("DELETE FROM service_logs", []).unwrap_or(0);
            rep.deleted_tool_calls = tx
                .execute("DELETE FROM tool_calls WHERE status != 'running'", [])
                .unwrap_or(0);
            rep.deleted_jobs = tx
                .execute("DELETE FROM jobs_history WHERE status != 'running'", [])
                .unwrap_or(0);
            rep.deleted_sessions = tx
                .execute(
                    "DELETE FROM sessions WHERE status != 'active' AND NOT (resumable = 1 AND status != 'ended' AND last_seen >= ?1)",
                    params![recent_cutoff],
                )
                .unwrap_or(0);
        }
    }
    rep
}
