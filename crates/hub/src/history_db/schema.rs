//! SQLite `history.db` 表结构、WAL / INCREMENTAL auto_vacuum 初始化与异常重启自愈。

use std::fs;
use std::path::Path;

use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};

use crate::sessions::SessionWebMeta;
use crate::tool_calls::{ToolCallSource, ToolCallStatus};

pub const SCHEMA_VERSION: i64 = 1;

#[derive(Debug, Clone)]
pub struct PersistedSessionRow {
    pub session_id: String,
    pub created_at: u64,
    pub last_seen: u64,
    pub status: String,
    pub resumable: bool,
    pub tool_call_count: u64,
    pub target_id: Option<String>,
    pub client_name: Option<String>,
    pub meta: SessionWebMeta,
}

#[derive(Debug, Clone)]
pub struct PersistedToolCallRow {
    pub id: String,
    pub seq: u64,
    pub session_id: String,
    pub sid: String,
    pub tool: String,
    pub source: ToolCallSource,
    pub upstream_id: Option<String>,
    pub target_id: Option<String>,
    pub status: ToolCallStatus,
    pub started_at: u64,
    pub ended_at: Option<u64>,
    pub duration_ms: Option<u64>,
    pub args: String,
    pub args_truncated: bool,
    pub result_preview: Option<String>,
    pub result_truncated: bool,
    pub is_error: bool,
}

#[derive(Debug, Clone)]
pub struct PersistedJobRow {
    pub job_key: String,
    pub job_id: String,
    pub node_id: String,
    pub node_label: String,
    pub pid: Option<u64>,
    pub origin: String,
    pub status: String,
    pub exit_code: Option<i64>,
    pub terminated_reason: Option<String>,
    pub started_at_ms: u64,
    pub updated_at_ms: u64,
    pub elapsed_ms: u64,
    pub total_bytes: u64,
    pub omitted_bytes: u64,
    pub spill_capped: bool,
    pub cwd: Option<String>,
    pub scope: Option<String>,
    pub target_id: Option<String>,
    pub target_label: Option<String>,
    pub session_id: Option<String>,
    pub command_summary: String,
    pub command: String,
    pub output: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PersistedLogRow {
    pub ts_ms: u64,
    pub level: String,
    pub sid: Option<String>,
    pub event: String,
    pub line: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClearCategory {
    Logs,
    ToolCalls,
    Jobs,
    Sessions,
    All,
}

impl ClearCategory {
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "logs" => Some(Self::Logs),
            "tool_calls" | "toolcalls" | "tools" => Some(Self::ToolCalls),
            "jobs" => Some(Self::Jobs),
            "sessions" => Some(Self::Sessions),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PruneReport {
    pub deleted_sessions: usize,
    pub deleted_tool_calls: usize,
    pub deleted_jobs: usize,
    pub deleted_logs: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryStats {
    pub db_bytes: u64,
    pub wal_bytes: u64,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub uncompressed_payload_bytes: u64,
    pub compressed_blob_bytes: u64,
    pub saved_bytes: u64,
    pub sessions_count: u64,
    pub tool_calls_count: u64,
    pub jobs_count: u64,
    pub logs_count: u64,
    pub retention_days: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_ts_ms: Option<u64>,
}

pub fn open_write_connection(db_path: &Path, now_ms: u64) -> Result<Connection, String> {
    if let Some(parent) = db_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建数据目录失败 ({}): {e}", parent.display()))?;
    }

    let conn = Connection::open(db_path)
        .map_err(|e| format!("打开历史数据库失败 ({}): {e}", db_path.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(db_path) {
            let mut perms = meta.permissions();
            perms.set_mode(0o600);
            let _ = fs::set_permissions(db_path, perms);
        }
    }

    let page_count: i64 = conn
        .query_row("PRAGMA page_count;", [], |r| r.get(0))
        .unwrap_or(0);
    if page_count == 0 {
        let _ = conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL;");
    }

    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 5000;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -4000;
         PRAGMA foreign_keys = OFF;

         CREATE TABLE IF NOT EXISTS meta (
             key TEXT PRIMARY KEY,
             val TEXT NOT NULL
         );

         CREATE TABLE IF NOT EXISTS sessions (
             session_id TEXT PRIMARY KEY,
             created_at INTEGER NOT NULL,
             last_seen INTEGER NOT NULL,
             status TEXT NOT NULL DEFAULT 'active',
             resumable INTEGER NOT NULL DEFAULT 1,
             tool_call_count INTEGER NOT NULL DEFAULT 0,
             target_id TEXT,
             client_name TEXT,
             web_provider TEXT,
             web_chat_id TEXT,
             web_url TEXT,
             web_title TEXT,
             agent_role TEXT,
             is_subagent INTEGER,
             parent_session_id TEXT
         );
         CREATE INDEX IF NOT EXISTS idx_sessions_last_seen ON sessions(last_seen DESC);

         CREATE TABLE IF NOT EXISTS tool_calls (
             id TEXT PRIMARY KEY,
             seq INTEGER NOT NULL,
             session_id TEXT NOT NULL,
             sid TEXT NOT NULL,
             tool TEXT NOT NULL,
             source TEXT NOT NULL,
             upstream_id TEXT,
             target_id TEXT,
             status TEXT NOT NULL,
             started_at INTEGER NOT NULL,
             ended_at INTEGER,
             duration_ms INTEGER,
             args_raw_len INTEGER NOT NULL DEFAULT 0,
             args_encoding INTEGER NOT NULL,
             args_blob BLOB NOT NULL,
             args_truncated INTEGER NOT NULL DEFAULT 0,
             result_raw_len INTEGER NOT NULL DEFAULT 0,
             result_encoding INTEGER,
             result_blob BLOB,
             result_truncated INTEGER NOT NULL DEFAULT 0,
             is_error INTEGER NOT NULL DEFAULT 0
         );
         CREATE INDEX IF NOT EXISTS idx_tool_calls_started ON tool_calls(started_at DESC);
         CREATE INDEX IF NOT EXISTS idx_tool_calls_session ON tool_calls(session_id, started_at DESC);
         CREATE INDEX IF NOT EXISTS idx_tool_calls_sid ON tool_calls(sid, started_at DESC);

         CREATE TABLE IF NOT EXISTS jobs_history (
             job_key TEXT PRIMARY KEY,
             job_id TEXT NOT NULL,
             node_id TEXT NOT NULL,
             node_label TEXT NOT NULL,
             pid INTEGER,
             origin TEXT NOT NULL,
             status TEXT NOT NULL,
             exit_code INTEGER,
             terminated_reason TEXT,
             started_at_ms INTEGER NOT NULL,
             updated_at_ms INTEGER NOT NULL,
             elapsed_ms INTEGER NOT NULL DEFAULT 0,
             total_bytes INTEGER NOT NULL DEFAULT 0,
             omitted_bytes INTEGER NOT NULL DEFAULT 0,
             spill_capped INTEGER NOT NULL DEFAULT 0,
             cwd TEXT,
             scope TEXT,
             target_id TEXT,
             target_label TEXT,
             session_id TEXT,
             command_summary TEXT NOT NULL,
             command_raw_len INTEGER NOT NULL DEFAULT 0,
             command_encoding INTEGER NOT NULL,
             command_blob BLOB NOT NULL,
             output_raw_len INTEGER NOT NULL DEFAULT 0,
             output_encoding INTEGER NOT NULL DEFAULT 0,
             output_blob BLOB NOT NULL DEFAULT X''
         );
         CREATE INDEX IF NOT EXISTS idx_jobs_started ON jobs_history(started_at_ms DESC);
         CREATE INDEX IF NOT EXISTS idx_jobs_node_id ON jobs_history(node_id, job_id, started_at_ms DESC);
         CREATE INDEX IF NOT EXISTS idx_jobs_session ON jobs_history(session_id, started_at_ms DESC);

         CREATE TABLE IF NOT EXISTS service_logs (
             seq INTEGER PRIMARY KEY AUTOINCREMENT,
             ts_ms INTEGER NOT NULL,
             level TEXT NOT NULL,
             sid TEXT,
             event TEXT NOT NULL,
             line_raw_len INTEGER NOT NULL DEFAULT 0,
             line_encoding INTEGER NOT NULL,
             line_blob BLOB NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_logs_ts ON service_logs(ts_ms DESC);
         CREATE INDEX IF NOT EXISTS idx_logs_sid_seq ON service_logs(sid, seq DESC);",
    )
    .map_err(|e| format!("初始化历史数据库表结构失败: {e}"))?;

    let _ = conn.execute(
        "INSERT OR REPLACE INTO meta(key, val) VALUES ('schema_version', ?1)",
        params![SCHEMA_VERSION.to_string()],
    );

    // 启动自愈：将本机上一次进程中断残留的 running 记录统一标记为中断终态，杜绝幽灵运行态（远端独立节点进程不受本机重启影响）
    let now_i64 = now_ms as i64;
    let _ = conn.execute(
        "UPDATE jobs_history
         SET status = 'exited',
             terminated_reason = COALESCE(terminated_reason, 'server_restarted'),
             updated_at_ms = ?1
         WHERE status = 'running' AND node_id = 'local'",
        params![now_i64],
    );
    let _ = conn.execute(
        "UPDATE tool_calls
         SET status = 'error',
             is_error = 1,
             ended_at = COALESCE(ended_at, ?1),
             duration_ms = COALESCE(duration_ms, MAX(0, ?1 - started_at))
         WHERE status = 'running'",
        params![now_i64],
    );
    let _ = conn.execute(
        "UPDATE sessions SET status = 'dormant' WHERE status = 'active'",
        [],
    );

    Ok(conn)
}

pub fn open_read_connection(db_path: &Path) -> Result<Connection, String> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags)
        .map_err(|e| format!("打开只读历史连接失败: {e}"))?;
    let _ = conn.execute_batch("PRAGMA busy_timeout = 3000; PRAGMA temp_store = MEMORY;");
    Ok(conn)
}
