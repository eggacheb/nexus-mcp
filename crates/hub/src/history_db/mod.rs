//! 统一嵌入式 SQLite 历史存储引擎（`data_dir/history.db`）：
//! 承载会话历史与真归档、孤儿会话回填救援、工具调用轨迹与 3 级归属解析、后台任务快照及结构化服务日志。

pub mod archive_queries;
pub mod codec;
pub mod global_calls_queries;
pub mod queries;
pub mod retention;
pub mod schema;
mod writer;
mod writer_ops;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::Value;

use crate::config::LogLevel;
use crate::oauth::now_ms;
use crate::sessions::SessionWebMeta;
use crate::tool_calls::{ToolCallRecord, ToolCallStatus};

pub use archive_queries::{
    GlobalToolCallsPage, GlobalToolCallsQuery, HistorySessionCounts, HistorySessionItem,
    HistorySessionQuery, HistorySessionStateFilter, HistorySessionsResult, category_matches_tool,
    has_explicit_web_title, is_subagent_meta,
};
pub use queries::{LogQueryOutput, StartupSeed};
pub use schema::{
    ClearCategory, HistoryStats, PersistedJobRow, PersistedLogRow, PersistedSessionRow,
    PersistedToolCallRow, PruneReport, SCHEMA_VERSION,
};
pub type PersistedSessionRecord = PersistedSessionRow;

use schema::open_write_connection;
use writer::{
    WriteOp, drop_writer, enqueue_op, send_sync_op, shutdown_writer, spawn_writer,
};

const DAY_MS: u64 = 86_400_000;
const SYNC_OP_TIMEOUT: Duration = Duration::from_secs(5);

pub struct HistoryDb {
    db_path: PathBuf,
    /// 写操作有界通道发送端（置于 `Mutex` 之外，长耗时 Vacuum 期间高频 `enqueue` 完全零锁无阻塞）。
    writer_tx: SyncSender<WriteOp>,
    writer_closed: Arc<AtomicBool>,
    /// 仅后台写线程 `JoinHandle` 由 `Mutex` 保护，供优雅关停或 `Drop` 回收线程句柄。
    writer_join: Mutex<Option<JoinHandle<()>>>,
    /// 已知敏感密钥快照，用于 `upsert_session` 写库前统一脱敏。
    secrets: Mutex<Vec<String>>,
}

impl Drop for HistoryDb {
    fn drop(&mut self) {
        drop_writer(&self.writer_tx, &self.writer_closed, &self.writer_join);
    }
}

impl HistoryDb {
    pub fn open(
        data_dir: &Path,
        initial_retention_days: u32,
    ) -> Result<(Arc<Self>, StartupSeed), String> {
        Self::open_with_policies(
            data_dir,
            initial_retention_days,
            initial_retention_days.clamp(1, 365),
        )
    }

    pub fn open_with_policies(
        data_dir: &Path,
        initial_history_retention_days: u32,
        initial_log_retention_days: u32,
    ) -> Result<(Arc<Self>, StartupSeed), String> {
        let db_path = data_dir.join("history.db");
        let now = now_ms();
        let conn = open_write_connection(&db_path, now)?;
        let (writer_tx, writer_closed, join) = spawn_writer(conn);

        let db = Arc::new(Self {
            db_path: db_path.clone(),
            writer_tx,
            writer_closed,
            writer_join: Mutex::new(Some(join)),
            secrets: Mutex::new(Vec::new()),
        });

        db.migrate_legacy_sessions_json_once(data_dir, now);
        let history_cutoff = (initial_history_retention_days > 0).then(|| {
            now.saturating_sub((initial_history_retention_days as u64).saturating_mul(DAY_MS))
        });
        let log_days = initial_log_retention_days.clamp(1, 365);
        let log_cutoff = now.saturating_sub((log_days as u64).saturating_mul(DAY_MS));
        db.enqueue_prune_expired(history_cutoff, log_cutoff, HashSet::new());
        db.flush_sync(Duration::from_millis(400));

        let seed = queries::load_startup_seed(&db_path)?;
        Ok((db, seed))
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn set_secrets(&self, secrets: Vec<String>) {
        if let Ok(mut guard) = self.secrets.lock() {
            *guard = secrets;
        }
    }

    pub fn upsert_session(&self, mut row: PersistedSessionRow) {
        let secrets = self
            .secrets
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let sanitize_opt = |opt: &mut Option<String>| {
            if let Some(raw) = opt.as_deref() {
                let r1 = nexus_executor::redact_command_summary(raw);
                let r2 = nexus_executor::redact_text_with_secrets(&r1, &secrets);
                *opt = Some(r2);
            }
        };
        sanitize_opt(&mut row.meta.web_title);
        sanitize_opt(&mut row.meta.agent_role);
        sanitize_opt(&mut row.meta.web_url);
        sanitize_opt(&mut row.meta.web_chat_id);
        enqueue_op(&self.writer_tx, &self.writer_closed, WriteOp::UpsertSession(row));
    }

    pub fn delete_session(&self, session_id: &str) {
        enqueue_op(
            &self.writer_tx,
            &self.writer_closed,
            WriteOp::DeleteSession(session_id.to_string()),
        );
    }

    pub fn delete_all_sessions(&self) {
        enqueue_op(&self.writer_tx, &self.writer_closed, WriteOp::DeleteAllSessions);
    }

    pub fn archive_sessions_sync(&self, session_ids: &[String], archived_at: u64) -> Vec<String> {
        if session_ids.is_empty() {
            return Vec::new();
        }
        send_sync_op(
            &self.writer_tx,
            &self.writer_closed,
            SYNC_OP_TIMEOUT,
            |ack| WriteOp::ArchiveSessions {
                session_ids: session_ids.to_vec(),
                archived_at,
                ack: Some(ack),
            },
        )
    }

    pub fn restore_sessions_sync(&self, session_ids: &[String]) -> Vec<PersistedSessionRow> {
        if session_ids.is_empty() {
            return Vec::new();
        }
        send_sync_op(
            &self.writer_tx,
            &self.writer_closed,
            SYNC_OP_TIMEOUT,
            |ack| WriteOp::RestoreSessions {
                session_ids: session_ids.to_vec(),
                ack: Some(ack),
            },
        )
    }

    pub fn set_sessions_pinned_sync(&self, session_ids: &[String], pinned: bool) -> usize {
        if session_ids.is_empty() {
            return 0;
        }
        send_sync_op(
            &self.writer_tx,
            &self.writer_closed,
            SYNC_OP_TIMEOUT,
            |ack| WriteOp::SetSessionsPinned {
                session_ids: session_ids.to_vec(),
                pinned,
                ack: Some(ack),
            },
        )
    }

    pub fn purge_sessions_sync(&self, session_ids: &[String], delete_tool_calls: bool) -> usize {
        if session_ids.is_empty() {
            return 0;
        }
        send_sync_op(
            &self.writer_tx,
            &self.writer_closed,
            SYNC_OP_TIMEOUT,
            |ack| WriteOp::PurgeSessions {
                session_ids: session_ids.to_vec(),
                delete_tool_calls,
                ack: Some(ack),
            },
        )
    }

    pub fn auto_archive_idle_now(
        &self,
        idle_cutoff_ms: u64,
        now_ms: u64,
        protected_sids: &HashSet<String>,
    ) -> Vec<String> {
        send_sync_op(
            &self.writer_tx,
            &self.writer_closed,
            SYNC_OP_TIMEOUT,
            |ack| WriteOp::AutoArchiveIdle {
                idle_cutoff_ms,
                now_ms,
                protected_sids: protected_sids.clone(),
                ack: Some(ack),
            },
        )
    }

    pub fn enqueue_prune_expired(
        &self,
        history_cutoff_ms: Option<u64>,
        log_cutoff_ms: u64,
        active_session_ids: HashSet<String>,
    ) {
        enqueue_op(
            &self.writer_tx,
            &self.writer_closed,
            WriteOp::PruneExpired {
                history_cutoff_ms,
                log_cutoff_ms,
                active_session_ids,
                ack: None,
            },
        );
    }

    pub fn enqueue_retention_sweep(&self, retention_days: u32) {
        let now = now_ms();
        let history_cutoff = (retention_days > 0)
            .then(|| now.saturating_sub((retention_days as u64).saturating_mul(DAY_MS)));
        let log_days = retention_days.clamp(1, 365);
        let log_cutoff = now.saturating_sub((log_days as u64).saturating_mul(DAY_MS));
        self.enqueue_prune_expired(history_cutoff, log_cutoff, HashSet::new());
    }

    pub fn prune_expired_now(
        &self,
        history_cutoff_ms: Option<u64>,
        log_cutoff_ms: u64,
        active_session_ids: &HashSet<String>,
    ) -> PruneReport {
        send_sync_op(
            &self.writer_tx,
            &self.writer_closed,
            SYNC_OP_TIMEOUT,
            |ack| WriteOp::PruneExpired {
                history_cutoff_ms,
                log_cutoff_ms,
                active_session_ids: active_session_ids.clone(),
                ack: Some(ack),
            },
        )
    }

    pub fn sweep_retention_now(&self, retention_days: u32) -> PruneReport {
        let now = now_ms();
        let history_cutoff = (retention_days > 0)
            .then(|| now.saturating_sub((retention_days as u64).saturating_mul(DAY_MS)));
        let log_days = retention_days.clamp(1, 365);
        let log_cutoff = now.saturating_sub((log_days as u64).saturating_mul(DAY_MS));
        self.prune_expired_now(history_cutoff, log_cutoff, &HashSet::new())
    }

    pub fn clear_category_now(
        &self,
        category: ClearCategory,
        active_session_ids: &HashSet<String>,
    ) -> PruneReport {
        let now = now_ms();
        send_sync_op(
            &self.writer_tx,
            &self.writer_closed,
            SYNC_OP_TIMEOUT,
            |ack| WriteOp::ClearCategory {
                category,
                active_session_ids: active_session_ids.clone(),
                now_ms: now,
                ack,
            },
        )
    }

    fn redact_with_current_secrets(&self, raw: &str) -> String {
        let secrets = self
            .secrets
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let r1 = nexus_executor::redact_command_summary(raw);
        if secrets.is_empty() {
            r1
        } else {
            nexus_executor::redact_text_with_secrets(&r1, &secrets)
        }
    }

    pub fn upsert_tool_call(&self, mut row: PersistedToolCallRow) {
        let secrets = self
            .secrets
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        if !secrets.is_empty() {
            row.args = nexus_executor::redact_text_with_secrets(&row.args, &secrets);
            if let Some(prev) = row.result_preview.as_deref() {
                row.result_preview = Some(nexus_executor::redact_text_with_secrets(prev, &secrets));
            }
        }
        enqueue_op(&self.writer_tx, &self.writer_closed, WriteOp::UpsertToolCall(row));
    }

    pub fn abort_session_tool_calls(&self, session_id: &str, ended_at: u64, reason: &str) {
        enqueue_op(
            &self.writer_tx,
            &self.writer_closed,
            WriteOp::AbortSessionToolCalls {
                session_id: session_id.to_string(),
                ended_at,
                reason: reason.to_string(),
            },
        );
    }

    pub fn abort_all_tool_calls(&self, ended_at: u64, reason: &str) {
        enqueue_op(
            &self.writer_tx,
            &self.writer_closed,
            WriteOp::AbortAllToolCalls {
                ended_at,
                reason: reason.to_string(),
            },
        );
    }

    pub fn upsert_job(&self, mut row: PersistedJobRow) {
        row.command_summary = self.redact_with_current_secrets(&row.command_summary);
        let secrets = self
            .secrets
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        if !secrets.is_empty() {
            row.command = nexus_executor::redact_text_with_secrets(&row.command, &secrets);
            if let Some(out) = row.output.as_deref() {
                row.output = Some(nexus_executor::redact_text_with_secrets(out, &secrets));
            }
        }
        enqueue_op(&self.writer_tx, &self.writer_closed, WriteOp::UpsertJob(row));
    }

    pub fn append_log(&self, mut row: PersistedLogRow) {
        let secrets = self
            .secrets
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        if !secrets.is_empty() {
            row.line = nexus_executor::redact_text_with_secrets(&row.line, &secrets);
        }
        enqueue_op(&self.writer_tx, &self.writer_closed, WriteOp::AppendLog(row));
    }

    pub fn flush_sync(&self, timeout: Duration) {
        send_sync_op(&self.writer_tx, &self.writer_closed, timeout, WriteOp::Flush);
    }

    pub fn shutdown_flush(&self, timeout: Duration) {
        shutdown_writer(
            &self.writer_tx,
            &self.writer_closed,
            &self.writer_join,
            timeout,
        );
    }

    pub fn get_session_by_id(&self, sid: &str) -> Option<PersistedSessionRow> {
        queries::get_session_by_id(&self.db_path, sid)
    }

    pub fn expand_session_cluster_ids(
        &self,
        seed_ids: &[String],
        cascade_subagents: bool,
        include_parent: bool,
    ) -> Vec<String> {
        archive_queries::expand_session_cluster_ids(
            &self.db_path,
            seed_ids,
            cascade_subagents,
            include_parent,
        )
    }

    pub fn query_history_sessions(&self, params: &HistorySessionQuery) -> HistorySessionsResult {
        archive_queries::query_history_sessions(&self.db_path, params)
    }

    pub fn query_global_tool_calls(&self, params: &GlobalToolCallsQuery) -> GlobalToolCallsPage {
        archive_queries::query_global_tool_calls(&self.db_path, params)
    }

    pub fn attach_attributions_for_records(
        &self,
        records: &mut [ToolCallRecord],
        secrets: &[String],
        live_active_sids: &HashSet<String>,
    ) {
        archive_queries::attach_attributions_for_records(
            &self.db_path,
            records,
            secrets,
            live_active_sids,
        );
    }

    pub fn query_tool_calls(
        &self,
        sid: Option<&str>,
        sids: Option<&[String]>,
        status: Option<ToolCallStatus>,
        q: Option<&str>,
        limit: usize,
        secrets: &[String],
    ) -> Vec<ToolCallRecord> {
        queries::query_tool_calls(&self.db_path, sid, sids, status, q, limit, secrets)
    }

    pub fn query_jobs_history(&self, include_archives: bool, limit: usize) -> Vec<PersistedJobRow> {
        queries::query_jobs_history(&self.db_path, include_archives, limit)
    }

    pub fn get_job_with_output(
        &self,
        job_key: Option<&str>,
        node_id: &str,
        inner_job_id: &str,
    ) -> Option<PersistedJobRow> {
        queries::get_job_with_output(&self.db_path, job_key, node_id, inner_job_id)
    }

    pub fn query_logs(
        &self,
        min_level: Option<LogLevel>,
        sids: Option<&[String]>,
        q: Option<&str>,
        after_seq: Option<u64>,
        limit: usize,
        secrets: &[String],
    ) -> LogQueryOutput {
        queries::query_logs(&self.db_path, min_level, sids, q, after_seq, limit, secrets)
    }

    pub fn storage_stats(&self, retention_days: u32) -> HistoryStats {
        queries::compute_storage_stats(&self.db_path, retention_days)
    }

    fn migrate_legacy_sessions_json_once(&self, data_dir: &Path, now: u64) {
        let legacy_path = data_dir.join("sessions-store.json");
        if !legacy_path.is_file() {
            return;
        }
        if let Ok(text) = fs::read_to_string(&legacy_path)
            && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text)
        {
            for (sid, val) in map {
                let Some(obj) = val.as_object() else {
                    continue;
                };
                let last_seen = obj.get("lastSeen").and_then(Value::as_u64).unwrap_or(now);
                let created_at = obj
                    .get("createdAt")
                    .and_then(Value::as_u64)
                    .unwrap_or(last_seen);
                let opt_s = |k: &str| {
                    obj.get(k)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                };
                self.upsert_session(PersistedSessionRow {
                    session_id: sid,
                    created_at,
                    last_seen,
                    status: "dormant".to_string(),
                    resumable: true,
                    tool_call_count: 0,
                    target_id: opt_s("targetId"),
                    client_name: opt_s("clientName"),
                    meta: SessionWebMeta {
                        web_provider: opt_s("webProvider"),
                        web_chat_id: opt_s("webChatId"),
                        web_url: opt_s("webUrl"),
                        web_title: opt_s("webTitle"),
                        web_title_auto: obj.get("webTitleAuto").and_then(Value::as_bool),
                        agent_role: opt_s("agentRole"),
                        is_subagent: obj.get("isSubagent").and_then(Value::as_bool),
                        parent_session_id: opt_s("parentSessionId"),
                    },
                    archived_at: None,
                    pinned: obj.get("pinned").and_then(Value::as_bool).unwrap_or(false),
                });
            }
            self.flush_sync(Duration::from_millis(500));
        }
        let migrated_backup = data_dir.join("sessions-store.json.migrated");
        let _ = fs::rename(&legacy_path, &migrated_backup);
    }
}

pub fn make_job_history_key(node_id: &str, inner_job_id: &str, started_at_ms: u64) -> String {
    format!("{node_id}::{inner_job_id}::{started_at_ms}")
}
