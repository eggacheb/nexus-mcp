//! 统一嵌入式 SQLite 历史存储引擎（`data_dir/history.db`）：
//! 承载会话历史、工具调用轨迹、后台任务命令/输出快照与结构化服务日志；
//! 配合纯 JSON `config.json` + `oauth-store.json`，实现低延迟批量 WAL 写入、按需 Zlib 压缩与默认 7 天自动清理。

pub mod codec;
pub mod queries;
pub mod schema;
mod writer;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

use crate::config::LogLevel;
use crate::oauth::now_ms;
use crate::sessions::SessionWebMeta;
use crate::tool_calls::{ToolCallRecord, ToolCallStatus};

pub use queries::{LogQueryOutput, StartupSeed};
pub use schema::{
    ClearCategory, HistoryStats, PersistedJobRow, PersistedLogRow, PersistedSessionRow,
    PersistedToolCallRow, PruneReport,
};
use schema::open_write_connection;
use writer::{HistoryWriter, WriteOp};

pub struct HistoryDb {
    db_path: PathBuf,
    writer: Mutex<HistoryWriter>,
}

impl HistoryDb {
    pub fn open(data_dir: &Path, initial_retention_days: u32) -> Result<(Arc<Self>, StartupSeed), String> {
        let db_path = data_dir.join("history.db");
        let now = now_ms();
        let conn = open_write_connection(&db_path, now)?;
        let writer = HistoryWriter::spawn(conn);

        let db = Arc::new(Self {
            db_path: db_path.clone(),
            writer: Mutex::new(writer),
        });

        db.migrate_legacy_sessions_json_once(data_dir, now);
        db.enqueue_retention_sweep(initial_retention_days);
        db.flush_sync(Duration::from_millis(400));

        let seed = queries::load_startup_seed(&db_path)?;
        Ok((db, seed))
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn upsert_session(&self, row: PersistedSessionRow) {
        if let Ok(w) = self.writer.lock() {
            w.enqueue(WriteOp::UpsertSession(row));
        }
    }

    pub fn delete_session(&self, session_id: &str) {
        if let Ok(w) = self.writer.lock() {
            w.enqueue(WriteOp::DeleteSession(session_id.to_string()));
        }
    }

    pub fn delete_all_sessions(&self) {
        if let Ok(w) = self.writer.lock() {
            w.enqueue(WriteOp::DeleteAllSessions);
        }
    }

    pub fn upsert_tool_call(&self, row: PersistedToolCallRow) {
        if let Ok(w) = self.writer.lock() {
            w.enqueue(WriteOp::UpsertToolCall(row));
        }
    }

    pub fn abort_session_tool_calls(&self, session_id: &str, ended_at: u64, reason: &str) {
        if let Ok(w) = self.writer.lock() {
            w.enqueue(WriteOp::AbortSessionToolCalls {
                session_id: session_id.to_string(),
                ended_at,
                reason: reason.to_string(),
            });
        }
    }

    pub fn abort_all_tool_calls(&self, ended_at: u64, reason: &str) {
        if let Ok(w) = self.writer.lock() {
            w.enqueue(WriteOp::AbortAllToolCalls {
                ended_at,
                reason: reason.to_string(),
            });
        }
    }

    pub fn upsert_job(&self, row: PersistedJobRow) {
        if let Ok(w) = self.writer.lock() {
            w.enqueue(WriteOp::UpsertJob(row));
        }
    }

    pub fn append_log(&self, row: PersistedLogRow) {
        if let Ok(w) = self.writer.lock() {
            w.enqueue(WriteOp::AppendLog(row));
        }
    }

    pub fn enqueue_retention_sweep(&self, retention_days: u32) {
        if let Ok(w) = self.writer.lock() {
            w.enqueue(WriteOp::SweepRetention {
                retention_days,
                now_ms: now_ms(),
                ack: None,
            });
        }
    }

    pub fn sweep_retention_now(&self, retention_days: u32) -> PruneReport {
        self.writer
            .lock()
            .map(|w| w.sweep_retention_sync(retention_days, now_ms()))
            .unwrap_or_default()
    }

    pub fn clear_category_now(&self, category: ClearCategory) -> PruneReport {
        self.writer
            .lock()
            .map(|w| w.clear_category_sync(category, now_ms()))
            .unwrap_or_default()
    }

    pub fn flush_sync(&self, timeout: Duration) {
        if let Ok(w) = self.writer.lock() {
            w.flush_sync(timeout);
        }
    }

    pub fn shutdown_flush(&self, timeout: Duration) {
        if let Ok(mut w) = self.writer.lock() {
            w.shutdown_sync(timeout);
        }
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
                let last_seen = obj
                    .get("lastSeen")
                    .and_then(Value::as_u64)
                    .unwrap_or(now);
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
                        agent_role: opt_s("agentRole"),
                        is_subagent: obj.get("isSubagent").and_then(Value::as_bool),
                        parent_session_id: opt_s("parentSessionId"),
                    },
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_db_persists_compresses_self_heals_and_prunes_by_retention() {
        let dir = std::env::temp_dir().join(format!(
            "nexus-history-db-test-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = fs::create_dir_all(&dir);

        let (db, seed0) = HistoryDb::open(&dir, 7).expect("open fresh history.db");
        assert_eq!(seed0.max_local_job_seq, 0);

        let now = now_ms();
        let big_output = "Build step succeeded with zero warnings.\n".repeat(120);
        db.upsert_job(PersistedJobRow {
            job_key: make_job_history_key("local", "job-12", now),
            job_id: "job-12".into(),
            node_id: "local".into(),
            node_label: "本机主控".into(),
            pid: Some(4321),
            origin: "job_start".into(),
            status: "running".into(),
            exit_code: None,
            terminated_reason: None,
            started_at_ms: now,
            updated_at_ms: now,
            elapsed_ms: 500,
            total_bytes: big_output.len() as u64,
            omitted_bytes: 0,
            spill_capped: false,
            cwd: Some("D:/repo".into()),
            scope: None,
            target_id: None,
            target_label: None,
            session_id: Some("sid-12345678".into()),
            command_summary: "cargo build --workspace".into(),
            command: "cargo build --workspace --all-targets --release".into(),
            output: Some(big_output.clone()),
        });

        let old_ts = now.saturating_sub(10 * 86_400_000);
        db.append_log(PersistedLogRow {
            ts_ms: old_ts,
            level: "info".into(),
            sid: Some("12345678".into()),
            event: "old.evt".into(),
            line: "old log line".into(),
        });
        db.append_log(PersistedLogRow {
            ts_ms: now,
            level: "info".into(),
            sid: Some("12345678".into()),
            event: "new.evt".into(),
            line: "fresh log line".into(),
        });
        db.shutdown_flush(Duration::from_secs(2));

        // 模拟进程重启：10 天前旧日志应在 7 天自动清理中被淘汰，running 任务应自愈为 server_restarted
        let (db2, seed1) = HistoryDb::open(&dir, 7).expect("reopen history.db");
        assert_eq!(seed1.max_local_job_seq, 12);
        let job = db2
            .get_job_with_output(None, "local", "job-12")
            .expect("job-12 persisted");
        assert_eq!(job.status, "exited");
        assert_eq!(job.terminated_reason.as_deref(), Some("server_restarted"));
        assert_eq!(job.command, "cargo build --workspace --all-targets --release");
        assert_eq!(job.output.as_deref(), Some(big_output.as_str()));

        let logs_q = db2.query_logs(None, None, None, None, 50, &[]);
        assert_eq!(logs_q.lines.len(), 1);
        assert!(logs_q.lines[0].contains("fresh log line"));

        let stats = db2.storage_stats(7);
        assert!(stats.saved_bytes > 0, "大输出应产生压缩节省字节: {stats:?}");
        db2.shutdown_flush(Duration::from_secs(2));

        let _ = fs::remove_dir_all(&dir);
    }
}
