//! SQLite `history.db` Schema v2 表结构、幂等列迁移、孤儿会话自动回填救援与异常重启自愈。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::log_maintenance::DiskLogStats;
use crate::sessions::web_meta::{GEMINI_APP_PREFIX, normalize_stored_gemini_hex};
use crate::sessions::{
    ExplicitParentAnchor, SessionWebMeta, SubagentTargetScope, WebSessionPatch,
    merge_web_session_meta, parse_file_transfer_target_handles, parse_optional_target_arg,
};
use crate::tool_calls::{ToolCallSource, ToolCallStatus};

use super::archive_queries::{has_explicit_web_title, is_subagent_meta};
use super::codec::{MAX_TOOL_ARGS_STORAGE_BYTES, decode_text};

pub const SCHEMA_VERSION: i64 = 2;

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
    pub archived_at: Option<u64>,
    pub pinned: bool,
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
    /// 已持久化输出快照的未压缩 UTF-8 字节长度（读库时由 `jobs_history.output_raw_len` 填充；写库时由 `exec_upsert_job` 按 `output` 实际编码长度重算）。
    pub output_raw_len: usize,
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
    DiskLogs,
    ToolCalls,
    Jobs,
    Sessions,
    ArchivedSessions,
    All,
}

impl ClearCategory {
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "logs" => Some(Self::Logs),
            "disk_logs" | "disklogs" => Some(Self::DiskLogs),
            "tool_calls" | "toolcalls" | "tools" => Some(Self::ToolCalls),
            "jobs" => Some(Self::Jobs),
            "sessions" => Some(Self::Sessions),
            "archived_sessions" | "archivedsessions" | "archived" => Some(Self::ArchivedSessions),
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
    pub archived_sessions_count: u64,
    pub subagents_count: u64,
    pub pinned_sessions_count: u64,
    pub tool_calls_count: u64,
    pub jobs_count: u64,
    pub logs_count: u64,
    pub retention_days: u32,
    pub log_retention_days: u32,
    pub auto_archive_idle_hours: u32,
    pub disk_logs: DiskLogStats,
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

    init_schema(&conn, now_ms)?;
    Ok(conn)
}

pub fn init_schema(conn: &Connection, now_ms: u64) -> Result<(), String> {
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
         PRAGMA foreign_keys = OFF;",
    )
    .map_err(|e| format!("初始化历史数据库 PRAGMA 失败: {e}"))?;

    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
        .map_err(|e| format!("开启历史数据库初始化事务失败: {e}"))?;

    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, val TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS sessions (
             session_id TEXT PRIMARY KEY, created_at INTEGER NOT NULL, last_seen INTEGER NOT NULL,
             status TEXT NOT NULL DEFAULT 'active', resumable INTEGER NOT NULL DEFAULT 1,
             tool_call_count INTEGER NOT NULL DEFAULT 0, target_id TEXT, client_name TEXT,
             web_provider TEXT, web_chat_id TEXT, web_url TEXT, web_title TEXT,
             web_title_auto INTEGER,
             agent_role TEXT, is_subagent INTEGER, parent_session_id TEXT,
             archived_at INTEGER, pinned INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS tool_calls (
             id TEXT PRIMARY KEY, seq INTEGER NOT NULL, session_id TEXT NOT NULL, sid TEXT NOT NULL,
             tool TEXT NOT NULL, source TEXT NOT NULL, upstream_id TEXT, target_id TEXT,
             status TEXT NOT NULL, started_at INTEGER NOT NULL, ended_at INTEGER, duration_ms INTEGER,
             args_raw_len INTEGER NOT NULL DEFAULT 0, args_encoding INTEGER NOT NULL, args_blob BLOB NOT NULL,
             args_truncated INTEGER NOT NULL DEFAULT 0, result_raw_len INTEGER NOT NULL DEFAULT 0,
             result_encoding INTEGER, result_blob BLOB, result_truncated INTEGER NOT NULL DEFAULT 0,
             is_error INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS jobs_history (
             job_key TEXT PRIMARY KEY, job_id TEXT NOT NULL, node_id TEXT NOT NULL, node_label TEXT NOT NULL,
             pid INTEGER, origin TEXT NOT NULL, status TEXT NOT NULL, exit_code INTEGER, terminated_reason TEXT,
             started_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL, elapsed_ms INTEGER NOT NULL DEFAULT 0,
             total_bytes INTEGER NOT NULL DEFAULT 0, omitted_bytes INTEGER NOT NULL DEFAULT 0,
             spill_capped INTEGER NOT NULL DEFAULT 0, cwd TEXT, scope TEXT, target_id TEXT, target_label TEXT,
             session_id TEXT, command_summary TEXT NOT NULL,
             command_raw_len INTEGER NOT NULL DEFAULT 0, command_encoding INTEGER NOT NULL, command_blob BLOB NOT NULL,
             output_raw_len INTEGER NOT NULL DEFAULT 0, output_encoding INTEGER NOT NULL DEFAULT 0,
             output_blob BLOB NOT NULL DEFAULT X''
         );
         CREATE TABLE IF NOT EXISTS service_logs (
             seq INTEGER PRIMARY KEY AUTOINCREMENT, ts_ms INTEGER NOT NULL, level TEXT NOT NULL,
             sid TEXT, event TEXT NOT NULL, line_raw_len INTEGER NOT NULL DEFAULT 0,
             line_encoding INTEGER NOT NULL, line_blob BLOB NOT NULL
         );",
    )
    .map_err(|e| format!("初始化历史数据库表结构失败: {e}"))?;

    let prev_version: i64 = tx
        .query_row("SELECT val FROM meta WHERE key = 'schema_version'", [], |r| r.get::<_, String>(0))
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);

    migrate_sessions_v2_columns(&tx)?;

    let stale_status_idx = prev_version < 2
        || tx
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = 'idx_sessions_status_seen'",
                [],
                |r| r.get::<_, Option<String>>(0),
            )
            .ok()
            .flatten()
            .is_some_and(|sql| !sql.to_ascii_lowercase().contains("pinned desc"));
    if stale_status_idx {
        tx.execute_batch("DROP INDEX IF EXISTS idx_sessions_status_seen;")
            .map_err(|e| format!("清理旧版 idx_sessions_status_seen 索引失败: {e}"))?;
    }

    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_sessions_last_seen ON sessions(last_seen DESC);
         CREATE INDEX IF NOT EXISTS idx_sessions_pinned_seen ON sessions(pinned DESC, last_seen DESC);
         CREATE INDEX IF NOT EXISTS idx_sessions_status_seen ON sessions(status, pinned DESC, last_seen DESC);
         CREATE INDEX IF NOT EXISTS idx_sessions_parent ON sessions(parent_session_id);
         CREATE INDEX IF NOT EXISTS idx_sessions_web_chat ON sessions(web_chat_id);
         CREATE INDEX IF NOT EXISTS idx_tool_calls_started ON tool_calls(started_at DESC);
         CREATE INDEX IF NOT EXISTS idx_tool_calls_session ON tool_calls(session_id, started_at DESC);
         CREATE INDEX IF NOT EXISTS idx_tool_calls_session_agg ON tool_calls(session_id, status, is_error, started_at, ended_at);
         CREATE INDEX IF NOT EXISTS idx_tool_calls_sid ON tool_calls(sid, started_at DESC);
         CREATE INDEX IF NOT EXISTS idx_tool_calls_seq ON tool_calls(seq DESC);
         CREATE INDEX IF NOT EXISTS idx_tool_calls_tool_seq ON tool_calls(tool, seq DESC);
         CREATE INDEX IF NOT EXISTS idx_tool_calls_status_seq ON tool_calls(status, seq DESC);
         CREATE INDEX IF NOT EXISTS idx_tool_calls_target_seq ON tool_calls(target_id, seq DESC);
         CREATE INDEX IF NOT EXISTS idx_jobs_started ON jobs_history(started_at_ms DESC);
         CREATE INDEX IF NOT EXISTS idx_jobs_node_id ON jobs_history(node_id, job_id, started_at_ms DESC);
         CREATE INDEX IF NOT EXISTS idx_jobs_session ON jobs_history(session_id, started_at_ms DESC);
         CREATE INDEX IF NOT EXISTS idx_logs_ts ON service_logs(ts_ms DESC);
         CREATE INDEX IF NOT EXISTS idx_logs_sid_seq ON service_logs(sid, seq DESC);",
    )
    .map_err(|e| format!("初始化历史数据库索引失败: {e}"))?;

    // 启动自愈：将本机上一次进程中断残留的 running 记录统一标记为中断终态
    let now_i64 = now_ms as i64;
    tx.execute(
        "UPDATE jobs_history SET status = 'exited',
             terminated_reason = COALESCE(terminated_reason, 'server_restarted'), updated_at_ms = ?1
         WHERE status = 'running' AND node_id = 'local'",
        params![now_i64],
    )
    .map_err(|e| format!("自愈残留本地任务状态失败: {e}"))?;
    tx.execute(
        "UPDATE tool_calls SET status = 'error', is_error = 1,
             ended_at = COALESCE(ended_at, ?1), duration_ms = COALESCE(duration_ms, MAX(0, ?1 - started_at))
         WHERE status = 'running'",
        params![now_i64],
    )
    .map_err(|e| format!("自愈残留工具调用状态失败: {e}"))?;
    tx.execute("UPDATE sessions SET status = 'dormant' WHERE status = 'active'", [])
        .map_err(|e| format!("自愈残留活跃会话状态失败: {e}"))?;

    backfill_orphan_sessions_in_tx(&tx)?;
    backfill_unbound_session_targets_in_tx(&tx)?;
    backfill_scoped_subagent_sessions_in_tx(&tx)?;

    tx.execute(
        "INSERT OR REPLACE INTO meta(key, val) VALUES ('schema_version', ?1)",
        params![SCHEMA_VERSION.to_string()],
    )
    .map_err(|e| format!("写入历史数据库 schema_version 失败: {e}"))?;

    tx.commit().map_err(|e| format!("提交历史数据库初始化事务失败: {e}"))?;
    Ok(())
}

fn migrate_sessions_v2_columns(conn: &Connection) -> Result<(), String> {
    let mut existing = HashSet::new();
    let mut stmt = conn
        .prepare("PRAGMA table_info(sessions);")
        .map_err(|e| format!("读取 sessions 表结构失败: {e}"))?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(|e| format!("查询 sessions 列信息失败: {e}"))?;
    for col in rows {
        let name = col.map_err(|e| format!("解析 sessions 列名失败: {e}"))?;
        existing.insert(name.to_ascii_lowercase());
    }
    if !existing.contains("archived_at") {
        conn.execute("ALTER TABLE sessions ADD COLUMN archived_at INTEGER;", [])
            .map_err(|e| format!("迁移 sessions.archived_at 列失败: {e}"))?;
    }
    if !existing.contains("pinned") {
        conn.execute("ALTER TABLE sessions ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;", [])
            .map_err(|e| format!("迁移 sessions.pinned 列失败: {e}"))?;
    }
    if !existing.contains("web_title_auto") {
        conn.execute("ALTER TABLE sessions ADD COLUMN web_title_auto INTEGER;", [])
            .map_err(|e| format!("迁移 sessions.web_title_auto 列失败: {e}"))?;
    }
    Ok(())
}

fn apply_target_bind_call(
    enc: i64,
    blob: &[u8],
    bind_target_id: &mut Option<String>,
    saw_bind_op: &mut bool,
    meta: &mut SessionWebMeta,
) {
    let raw_json = decode_text(enc, blob, MAX_TOOL_ARGS_STORAGE_BYTES);
    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&raw_json) else {
        return;
    };
    let get_str = |k1: &str, k2: &str| -> Option<String> {
        obj.get(k1)
            .or_else(|| obj.get(k2))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    if obj.get("clear").and_then(Value::as_bool) == Some(true) {
        *bind_target_id = None;
        *saw_bind_op = true;
    }
    let raw_tid_opt = obj
        .get("target_id")
        .or_else(|| obj.get("targetId"))
        .and_then(Value::as_str);
    let mut scoped_from_tid: Option<SubagentTargetScope> = None;
    if let Ok(Some(parsed_tid)) = parse_optional_target_arg(raw_tid_opt) {
        if crate::config::is_reserved_default_target_id(&parsed_tid.base_target) {
            *bind_target_id = None;
        } else {
            *bind_target_id = Some(parsed_tid.base_target);
        }
        *saw_bind_op = true;
        scoped_from_tid = parsed_tid.subagent_scope;
    }

    let mut patch = WebSessionPatch::default();
    let mut has_patch = false;
    if let Some(role) = get_str("agent_role", "agentRole") {
        patch.agent_role = Some(Some(role));
        has_patch = true;
    }
    if let Some(sub) = obj.get("is_subagent").or_else(|| obj.get("isSubagent")).and_then(Value::as_bool) {
        patch.is_subagent = Some(Some(sub));
        has_patch = true;
    }
    if let Some(pid) = get_str("parent_session_id", "parentSessionId") {
        patch.parent_session_id = Some(Some(pid));
        has_patch = true;
    }
    if let Some(prov) = get_str("web_provider", "webProvider") {
        patch.web_provider = Some(Some(prov));
        has_patch = true;
    }
    if let Some(url) = get_str("web_url", "webUrl") {
        patch.web_url = Some(Some(url));
        has_patch = true;
    }
    if let Some(cid) = get_str("web_chat_id", "webChatId") {
        patch.web_chat_id = Some(Some(cid));
        has_patch = true;
    }
    if let Some(title) = get_str("web_title", "webTitle") {
        patch.web_title = Some(Some(title));
        has_patch = true;
    }
    if let Some(scope) = scoped_from_tid
        && patch.is_subagent != Some(Some(false))
        && patch.web_chat_id.is_none()
        && patch.web_title.is_none()
        && meta.is_subagent != Some(false)
        && meta
            .web_chat_id
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
        && !has_explicit_web_title(meta)
    {
        if patch.is_subagent.is_none() {
            patch.is_subagent = Some(Some(true));
        }
        if patch.agent_role.is_none() {
            patch.agent_role = Some(Some(scope.agent_role));
        }
        has_patch = true;
    }

    if !has_patch {
        return;
    }
    if let Ok(merged) = merge_web_session_meta(meta, Some(&patch)) {
        *meta = merged;
        return;
    }
    // 逐字段独立委托 merge_web_session_meta 容错回退：剔除单个畸形字段的同时保留完整校验与子代理顶层 URL 清理规则
    let mut apply_one = |sp: WebSessionPatch| {
        if let Ok(m) = merge_web_session_meta(meta, Some(&sp)) {
            *meta = m;
        }
    };
    if patch.is_subagent.is_some() {
        apply_one(WebSessionPatch { is_subagent: patch.is_subagent, ..Default::default() });
    }
    if patch.agent_role.is_some() {
        apply_one(WebSessionPatch { agent_role: patch.agent_role, ..Default::default() });
    }
    if patch.parent_session_id.is_some() {
        apply_one(WebSessionPatch { parent_session_id: patch.parent_session_id, ..Default::default() });
    }
    if patch.web_provider.is_some() {
        apply_one(WebSessionPatch { web_provider: patch.web_provider, ..Default::default() });
    }
    if patch.web_url.is_some() {
        apply_one(WebSessionPatch { web_url: patch.web_url, ..Default::default() });
    }
    if patch.web_chat_id.is_some() {
        apply_one(WebSessionPatch { web_chat_id: patch.web_chat_id, ..Default::default() });
    }
    if patch.web_title.is_some() {
        apply_one(WebSessionPatch { web_title: patch.web_title, ..Default::default() });
    }
}

fn extract_scoped_subagent_from_tool_args(
    tool: &str,
    enc: i64,
    blob: &[u8],
) -> Option<SubagentTargetScope> {
    if tool == "target_bind" {
        return None;
    }
    let raw_json = decode_text(enc, blob, MAX_TOOL_ARGS_STORAGE_BYTES);
    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&raw_json) else {
        return None;
    };
    let read_opt_str_strict = |k1: &str, k2: &str| -> Result<Option<&str>, ()> {
        match obj.get(k1).or_else(|| obj.get(k2)) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.as_str())),
            Some(_) => Err(()),
        }
    };
    if tool == "file_transfer" {
        let src_raw = read_opt_str_strict("src_target_id", "srcTargetId").ok()?;
        let dst_raw = read_opt_str_strict("dst_target_id", "dstTargetId").ok()?;
        return parse_file_transfer_target_handles(src_raw, dst_raw)
            .ok()
            .and_then(|ft| ft.subagent_scope);
    }
    let tid_raw = read_opt_str_strict("target_id", "targetId").ok()?;
    parse_optional_target_arg(tid_raw)
        .ok()
        .flatten()
        .and_then(|h| h.subagent_scope)
}

fn is_eligible_for_scoped_subagent_backfill(meta: &SessionWebMeta) -> bool {
    meta.is_subagent.is_none()
        && meta.agent_role.is_none()
        && meta
            .web_chat_id
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
        && !has_explicit_web_title(meta)
}

fn apply_scoped_subagent_to_meta(meta: &mut SessionWebMeta, scope: SubagentTargetScope) {
    meta.is_subagent = Some(true);
    meta.agent_role = Some(scope.agent_role);
    if meta
        .web_url
        .as_deref()
        .is_some_and(|u| u.starts_with(GEMINI_APP_PREFIX))
    {
        meta.web_url = None;
    }
    if meta.web_title_auto == Some(true) {
        meta.web_title = None;
        meta.web_title_auto = None;
    }
}

/// 从 `tool_calls` 的成功 `target_bind` 调用链（及常规工具的 `<base_target>#<Role>` 复合句柄）中解压解析 `args_blob`，提取最终绑定的目标与网页会话/子代理元数据。
pub(super) fn extract_target_bind_metadata(
    conn: &Connection,
    session_id: &str,
) -> (Option<String>, SessionWebMeta) {
    let mut bind_target_id: Option<String> = None;
    let mut saw_bind_op = false;
    let mut meta = SessionWebMeta::default();

    if let Ok(mut stmt) = conn.prepare(
        "SELECT args_encoding, args_blob FROM tool_calls
         WHERE session_id = ?1 AND tool = 'target_bind' AND is_error = 0 AND status != 'error'
         ORDER BY started_at ASC, seq ASC",
    ) && let Ok(rows) =
        stmt.query_map(params![session_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)))
    {
        for (enc, blob) in rows.flatten() {
            apply_target_bind_call(enc, &blob, &mut bind_target_id, &mut saw_bind_op, &mut meta);
        }
    }

    if is_eligible_for_scoped_subagent_backfill(&meta)
        && let Ok(mut stmt) = conn.prepare(
            "SELECT tool, args_encoding, args_blob FROM tool_calls
             WHERE session_id = ?1
               AND tool != 'target_bind'
               AND ((is_error = 0 AND status != 'error')
                    OR (target_id IS NOT NULL AND TRIM(target_id) != ''))
             ORDER BY started_at ASC, seq ASC",
        )
        && let Ok(rows) = stmt.query_map(params![session_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Vec<u8>>(2)?,
            ))
        })
    {
        for (tool, enc, blob) in rows.flatten() {
            if let Some(scope) = extract_scoped_subagent_from_tool_args(&tool, enc, &blob) {
                apply_scoped_subagent_to_meta(&mut meta, scope);
                break;
            }
        }
    }

    (bind_target_id, meta)
}

fn backfill_orphan_sessions_in_tx(conn: &Connection) -> Result<usize, String> {
    let has_orphans: bool = conn
        .query_row(
            "SELECT EXISTS(
                SELECT 1 FROM tool_calls tc
                WHERE tc.session_id != '' AND tc.session_id != 'stdio'
                  AND NOT EXISTS (SELECT 1 FROM sessions s WHERE s.session_id = tc.session_id)
             )",
            [],
            |r| r.get::<_, i64>(0),
        )
        .map(|v| v != 0)
        .map_err(|e| format!("探测孤儿会话失败: {e}"))?;
    if !has_orphans {
        return Ok(0);
    }

    let mut orphans: Vec<(String, i64, i64, i64)> = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT tc.session_id, MIN(tc.started_at), MAX(COALESCE(tc.ended_at, tc.started_at)), COUNT(*)
                 FROM tool_calls tc
                 WHERE tc.session_id != '' AND tc.session_id != 'stdio'
                   AND NOT EXISTS (SELECT 1 FROM sessions s WHERE s.session_id = tc.session_id)
                 GROUP BY tc.session_id",
            )
            .map_err(|e| format!("准备孤儿会话聚合查询失败: {e}"))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .map_err(|e| format!("执行孤儿会话聚合查询失败: {e}"))?;
        for row in rows {
            orphans.push(row.map_err(|e| format!("读取孤儿会话聚合行失败: {e}"))?);
        }
    }
    if orphans.is_empty() {
        return Ok(0);
    }

    type RawBindCall = (i64, i64, i64, Vec<u8>);
    let orphan_sids: HashSet<&str> = orphans.iter().map(|(s, _, _, _)| s.as_str()).collect();
    let mut bind_calls_by_sid: HashMap<String, Vec<RawBindCall>> = HashMap::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT session_id, started_at, seq, args_encoding, args_blob FROM tool_calls
                 WHERE tool = 'target_bind' AND is_error = 0 AND status != 'error'",
            )
            .map_err(|e| format!("准备 target_bind 批量扫描失败: {e}"))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .map_err(|e| format!("执行 target_bind 批量扫描失败: {e}"))?;
        for row in rows {
            let (sid, started_at, seq, enc, blob) = row.map_err(|e| format!("读取 target_bind 参数行失败: {e}"))?;
            if orphan_sids.contains(sid.as_str()) {
                bind_calls_by_sid.entry(sid).or_default().push((started_at, seq, enc, blob));
            }
        }
    }

    let mut replayed: HashMap<String, (Option<String>, bool, SessionWebMeta)> =
        HashMap::with_capacity(orphans.len());
    let mut unbound_sids: HashSet<String> = HashSet::new();
    let mut need_scoped_sids: HashSet<String> = HashSet::new();
    for (sid, _, _, _) in &orphans {
        let mut bind_target_id = None;
        let mut saw_bind_op = false;
        let mut meta = SessionWebMeta::default();
        if let Some(mut calls) = bind_calls_by_sid.remove(sid) {
            calls.sort_by_key(|(started_at, seq, _, _)| (*started_at, *seq));
            for (_, _, enc, blob) in &calls {
                apply_target_bind_call(*enc, blob, &mut bind_target_id, &mut saw_bind_op, &mut meta);
            }
        }
        if !saw_bind_op {
            unbound_sids.insert(sid.clone());
        }
        if is_eligible_for_scoped_subagent_backfill(&meta) {
            need_scoped_sids.insert(sid.clone());
        }
        replayed.insert(sid.clone(), (bind_target_id, saw_bind_op, meta));
    }
    drop(orphan_sids);

    let mut pending_anchors: HashMap<String, ExplicitParentAnchor> = HashMap::new();
    if !need_scoped_sids.is_empty() {
        let mut stmt = conn
            .prepare(
                "SELECT session_id, tool, args_encoding, args_blob FROM tool_calls
                 WHERE tool != 'target_bind'
                   AND ((is_error = 0 AND status != 'error')
                        OR (target_id IS NOT NULL AND TRIM(target_id) != ''))
                 ORDER BY started_at ASC, seq ASC",
            )
            .map_err(|e| format!("准备孤儿复合句柄子代理扫描失败: {e}"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Vec<u8>>(3)?,
                ))
            })
            .map_err(|e| format!("执行孤儿复合句柄子代理扫描失败: {e}"))?;
        for row in rows {
            let (sid, tool, enc, blob) =
                row.map_err(|e| format!("读取孤儿复合句柄子代理扫描行失败: {e}"))?;
            if !need_scoped_sids.contains(&sid) {
                continue;
            }
            if let Some(scope) = extract_scoped_subagent_from_tool_args(&tool, enc, &blob) {
                if let Some(ref anchor) = scope.parent_anchor {
                    pending_anchors.insert(sid.clone(), anchor.clone());
                }
                if let Some((_, _, meta)) = replayed.get_mut(&sid) {
                    apply_scoped_subagent_to_meta(meta, scope);
                }
                need_scoped_sids.remove(&sid);
                if need_scoped_sids.is_empty() {
                    break;
                }
            }
        }
    }

    let mut fallback_targets: HashMap<String, ((i64, i64), String)> = HashMap::new();
    if !unbound_sids.is_empty() {
        let mut stmt = conn
            .prepare(
                "SELECT session_id, started_at, seq, target_id FROM tool_calls
                 WHERE target_id IS NOT NULL AND target_id != ''",
            )
            .map_err(|e| format!("准备孤儿 target_id 回退扫描失败: {e}"))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?)))
            .map_err(|e| format!("执行孤儿 target_id 回退扫描失败: {e}"))?;
        for row in rows {
            let (sid, started_at, seq, raw_tid) = row.map_err(|e| format!("读取孤儿 target_id 回退行失败: {e}"))?;
            if unbound_sids.contains(&sid) {
                let tid = parse_optional_target_arg(Some(&raw_tid))
                    .ok()
                    .flatten()
                    .map(|h| h.base_target)
                    .unwrap_or(raw_tid);
                if crate::config::is_reserved_default_target_id(&tid) || tid.trim().is_empty() {
                    continue;
                }
                let key = (started_at, seq);
                match fallback_targets.get_mut(&sid) {
                    Some((best_key, best_tid)) if key >= *best_key => {
                        *best_key = key;
                        *best_tid = tid;
                    }
                    None => {
                        fallback_targets.insert(sid, (key, tid));
                    }
                    _ => {}
                }
            }
        }
    }

    if !pending_anchors.is_empty() {
        let mut main_cands: Vec<(String, Option<String>, Option<String>, i64)> = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT session_id, target_id, web_chat_id, last_seen, is_subagent, agent_role, parent_session_id, web_title, web_title_auto
             FROM sessions",
        ) && let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<i64>>(8)?,
            ))
        }) {
            for (csid, ctid, cchat, cseen, csub, crole, cpid, ctitle, cauto) in rows.flatten() {
                let cm = SessionWebMeta {
                    web_chat_id: cchat.clone(),
                    web_title: ctitle,
                    web_title_auto: cauto.map(|v| v != 0),
                    agent_role: crole,
                    is_subagent: csub.map(|v| v != 0),
                    parent_session_id: cpid,
                    ..Default::default()
                };
                if !is_subagent_meta(&cm) && cm.agent_role.is_none() && cm.parent_session_id.is_none() {
                    main_cands.push((csid, ctid, cchat, cseen));
                }
            }
        }
        for (osid, _, oseen, _) in &orphans {
            if let Some((btid, saw_bind, ometa)) = replayed.get(osid)
                && !is_subagent_meta(ometa)
                && ometa.agent_role.is_none()
                && ometa.parent_session_id.is_none()
            {
                let otid = if *saw_bind {
                    btid.clone()
                } else {
                    fallback_targets.get(osid).map(|(_, t)| t.clone())
                };
                main_cands.push((osid.clone(), otid, ometa.web_chat_id.clone(), *oseen));
            }
        }
        for (child_sid, anchor) in pending_anchors {
            let child_tid = replayed.get(&child_sid).and_then(|(btid, saw_bind, _)| {
                if *saw_bind {
                    btid.clone()
                } else {
                    fallback_targets.get(&child_sid).map(|(_, t)| t.clone())
                }
            });
            let mut best: Option<(bool, i64, String)> = None;
            for (csid, ctid, cchat, cseen) in &main_cands {
                if csid == &child_sid {
                    continue;
                }
                let matched = match &anchor {
                    ExplicitParentAnchor::WebChatHex(hex) => cchat
                        .as_deref()
                        .and_then(normalize_stored_gemini_hex)
                        .as_deref()
                        == Some(hex.as_str()),
                    ExplicitParentAnchor::SessionIdPrefix(pfx) => csid.starts_with(pfx.as_str()),
                };
                if !matched {
                    continue;
                }
                let same_tid = ctid.as_deref() == child_tid.as_deref();
                let score = (same_tid, *cseen);
                if best.as_ref().is_none_or(|(bs, bt, _)| score > (*bs, *bt)) {
                    best = Some((same_tid, *cseen, csid.clone()));
                }
            }
            if let Some((_, _, pid)) = best
                && let Some((_, _, meta)) = replayed.get_mut(&child_sid)
                && meta.parent_session_id.is_none()
            {
                meta.parent_session_id = Some(pid);
            }
        }
    }

    let mut ins = conn
        .prepare(
            "INSERT OR IGNORE INTO sessions (
                session_id, created_at, last_seen, status, resumable, tool_call_count,
                target_id, client_name, web_provider, web_chat_id, web_url, web_title, web_title_auto,
                agent_role, is_subagent, parent_session_id, archived_at, pinned
             ) VALUES (?1, ?2, ?3, 'archived', 0, ?4, ?5, NULL, ?6, ?7, ?8, ?9, 0, ?10, ?11, ?12, ?3, 0)",
        )
        .map_err(|e| format!("准备孤儿会话 INSERT 失败: {e}"))?;

    let mut rescued = 0usize;
    for (sid, created_at, last_seen, tool_call_count) in orphans {
        let (bind_target, saw_bind_op, meta) = replayed.remove(&sid).unwrap_or_default();
        let effective_target = if saw_bind_op {
            bind_target
        } else {
            fallback_targets.remove(&sid).map(|(_, tid)| tid)
        };
        let sub_i64 = meta.is_subagent.map(|b| if b { 1i64 } else { 0i64 });
        let safe_chat_id = meta
            .web_chat_id
            .as_deref()
            .map(nexus_executor::redact_command_summary);
        let safe_url = meta
            .web_url
            .as_deref()
            .map(nexus_executor::redact_command_summary);
        let safe_title = meta
            .web_title
            .as_deref()
            .map(nexus_executor::redact_command_summary);
        let safe_role = meta
            .agent_role
            .as_deref()
            .map(nexus_executor::redact_command_summary);
        rescued += ins
            .execute(params![
                sid, created_at.max(0), last_seen.max(created_at).max(0), tool_call_count.max(0),
                effective_target, meta.web_provider, safe_chat_id, safe_url,
                safe_title, safe_role, sub_i64, meta.parent_session_id,
            ])
            .map_err(|e| format!("写入回填孤儿会话失败 ({sid}): {e}"))?;
    }

    Ok(rescued)
}

/// 历史无状态目标会话回填：为 `sessions` 中已存在但 `target_id` 为空、且从未显式执行过
/// `target_bind(target_id / clear)` 的会话，按首次成功的非 `target_bind` 工具调用回填 `target_id`。
fn backfill_unbound_session_targets_in_tx(conn: &Connection) -> Result<usize, String> {
    let mut candidate_sids: HashSet<String> = HashSet::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT s.session_id
                 FROM sessions s
                 WHERE (s.target_id IS NULL OR TRIM(s.target_id) = '')
                   AND s.session_id != '' AND s.session_id != 'stdio'
                   AND EXISTS (
                       SELECT 1 FROM tool_calls tc
                       WHERE tc.session_id = s.session_id
                         AND tc.tool != 'target_bind'
                         AND tc.is_error = 0
                         AND tc.status != 'error'
                         AND tc.target_id IS NOT NULL
                         AND TRIM(tc.target_id) != ''
                   )",
            )
            .map_err(|e| format!("准备历史未绑定会话候选查询失败: {e}"))?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| format!("执行历史未绑定会话候选查询失败: {e}"))?;
        for row in rows {
            candidate_sids.insert(row.map_err(|e| format!("读取候选会话 ID 失败: {e}"))?);
        }
    }
    if candidate_sids.is_empty() {
        return Ok(0);
    }

    type RawBindCall = (i64, i64, i64, Vec<u8>);
    let mut bind_calls_by_sid: HashMap<String, Vec<RawBindCall>> = HashMap::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT session_id, started_at, seq, args_encoding, args_blob FROM tool_calls
                 WHERE tool = 'target_bind' AND is_error = 0 AND status != 'error'",
            )
            .map_err(|e| format!("准备历史 target_bind 扫描失败: {e}"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .map_err(|e| format!("执行历史 target_bind 扫描失败: {e}"))?;
        for row in rows {
            let (sid, started_at, seq, enc, blob) =
                row.map_err(|e| format!("读取历史 target_bind 行失败: {e}"))?;
            if candidate_sids.contains(&sid) {
                bind_calls_by_sid
                    .entry(sid)
                    .or_default()
                    .push((started_at, seq, enc, blob));
            }
        }
    }

    let mut eligible_sids: HashSet<String> = HashSet::with_capacity(candidate_sids.len());
    for sid in candidate_sids {
        let mut bind_target_id = None;
        let mut saw_bind_op = false;
        let mut meta = SessionWebMeta::default();
        if let Some(mut calls) = bind_calls_by_sid.remove(&sid) {
            calls.sort_by_key(|(started_at, seq, _, _)| (*started_at, *seq));
            for (_, _, enc, blob) in &calls {
                apply_target_bind_call(*enc, blob, &mut bind_target_id, &mut saw_bind_op, &mut meta);
            }
        }
        if !saw_bind_op {
            eligible_sids.insert(sid);
        }
    }
    if eligible_sids.is_empty() {
        return Ok(0);
    }

    let mut earliest_targets: HashMap<String, ((i64, i64), String)> = HashMap::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT session_id, started_at, seq, target_id FROM tool_calls
                 WHERE tool != 'target_bind'
                   AND is_error = 0
                   AND status != 'error'
                   AND target_id IS NOT NULL
                   AND TRIM(target_id) != ''",
            )
            .map_err(|e| format!("准备历史无状态 target_id 扫描失败: {e}"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?))
            })
            .map_err(|e| format!("执行历史无状态 target_id 扫描失败: {e}"))?;
        for row in rows {
            let (sid, started_at, seq, raw_tid) =
                row.map_err(|e| format!("读取历史无状态 target_id 行失败: {e}"))?;
            let tid = raw_tid.trim();
            if tid.is_empty() || !eligible_sids.contains(&sid) {
                continue;
            }
            let key = (started_at, seq);
            match earliest_targets.get_mut(&sid) {
                Some((best_key, best_tid)) if key < *best_key => {
                    *best_key = key;
                    *best_tid = tid.to_string();
                }
                None => {
                    earliest_targets.insert(sid, (key, tid.to_string()));
                }
                _ => {}
            }
        }
    }

    let mut upd = conn
        .prepare(
            "UPDATE sessions SET target_id = ?2
             WHERE session_id = ?1 AND (target_id IS NULL OR TRIM(target_id) = '')",
        )
        .map_err(|e| format!("准备历史会话 target_id 回填 UPDATE 失败: {e}"))?;
    let mut updated = 0usize;
    for (sid, (_, tid)) in earliest_targets {
        updated += upd
            .execute(params![sid, tid])
            .map_err(|e| format!("回填历史会话 target_id 失败 ({sid}): {e}"))?;
    }
    Ok(updated)
}

/// 复合目标句柄子代理历史回填（ADR-0024）：
/// 不限定 `sessions.target_id IS NULL`，筛选 `is_subagent IS NULL AND agent_role IS NULL`、
/// 无主窗口 `web_chat_id` 且无显式非自动 `web_title` 的会话，按时间序从非 `target_bind` 工具调用
/// （`is_error = 0` 或 `target_id IS NOT NULL`）的 `args_blob` 提取有效 `#<subagent_scope>` 恢复子代理角色。
fn backfill_scoped_subagent_sessions_in_tx(conn: &Connection) -> Result<usize, String> {
    let mut candidate_sids: HashSet<String> = HashSet::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT s.session_id
                 FROM sessions s
                 WHERE s.is_subagent IS NULL
                   AND (s.agent_role IS NULL OR TRIM(s.agent_role) = '')
                   AND (s.web_chat_id IS NULL OR TRIM(s.web_chat_id) = '')
                   AND (s.web_title IS NULL OR TRIM(s.web_title) = '' OR COALESCE(s.web_title_auto, 0) != 0)
                   AND s.session_id != '' AND s.session_id != 'stdio'
                   AND EXISTS (
                       SELECT 1 FROM tool_calls tc
                       WHERE tc.session_id = s.session_id
                         AND tc.tool != 'target_bind'
                         AND ((tc.is_error = 0 AND tc.status != 'error')
                              OR (tc.target_id IS NOT NULL AND TRIM(tc.target_id) != ''))
                   )",
            )
            .map_err(|e| format!("准备复合句柄子代理候选会话查询失败: {e}"))?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| format!("执行复合句柄子代理候选会话查询失败: {e}"))?;
        for row in rows {
            candidate_sids.insert(row.map_err(|e| format!("读取复合句柄候选会话 ID 失败: {e}"))?);
        }
    }
    if candidate_sids.is_empty() {
        return Ok(0);
    }

    let mut resolved_roles: HashMap<String, String> = HashMap::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT session_id, tool, args_encoding, args_blob
                 FROM tool_calls
                 WHERE tool != 'target_bind'
                   AND ((is_error = 0 AND status != 'error')
                        OR (target_id IS NOT NULL AND TRIM(target_id) != ''))
                 ORDER BY started_at ASC, seq ASC",
            )
            .map_err(|e| format!("准备复合句柄子代理 args_blob 扫描失败: {e}"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Vec<u8>>(3)?,
                ))
            })
            .map_err(|e| format!("执行复合句柄子代理 args_blob 扫描失败: {e}"))?;
        for row in rows {
            let (sid, tool, enc, blob) =
                row.map_err(|e| format!("读取复合句柄子代理 args_blob 行失败: {e}"))?;
            if !candidate_sids.contains(&sid) {
                continue;
            }
            if let Some(scope) = extract_scoped_subagent_from_tool_args(&tool, enc, &blob) {
                let safe_role = nexus_executor::redact_command_summary(&scope.agent_role);
                if !safe_role.trim().is_empty() {
                    resolved_roles.insert(sid.clone(), safe_role);
                    candidate_sids.remove(&sid);
                    if candidate_sids.is_empty() {
                        break;
                    }
                }
            }
        }
    }
    if resolved_roles.is_empty() {
        return Ok(0);
    }

    let mut upd = conn
        .prepare(
            "UPDATE sessions
             SET is_subagent = 1,
                 agent_role = ?2,
                 web_url = CASE
                     WHEN web_url LIKE 'https://gemini.google.com/app/%' THEN NULL
                     ELSE web_url
                 END,
                 web_title = CASE
                     WHEN COALESCE(web_title_auto, 0) != 0 THEN NULL
                     ELSE web_title
                 END,
                 web_title_auto = CASE
                     WHEN COALESCE(web_title_auto, 0) != 0 THEN NULL
                     ELSE web_title_auto
                 END
             WHERE session_id = ?1
               AND is_subagent IS NULL
               AND (agent_role IS NULL OR TRIM(agent_role) = '')",
        )
        .map_err(|e| format!("准备复合句柄子代理会话 UPDATE 失败: {e}"))?;
    let mut updated = 0usize;
    for (sid, role) in resolved_roles {
        updated += upd
            .execute(params![sid, role])
            .map_err(|e| format!("回填复合句柄子代理会话失败 ({sid}): {e}"))?;
    }
    Ok(updated)
}

/// 孤儿会话自动回填救援：从 `tool_calls` 中找回此前因 `DELETE FROM sessions` 丢失的历史归档会话与子代理。
pub fn backfill_orphan_sessions_from_tool_calls(conn: &Connection) -> usize {
    if conn.is_autocommit() {
        let Ok(tx) = Transaction::new_unchecked(conn, TransactionBehavior::Immediate) else {
            return 0;
        };
        let Ok(rescued) = backfill_orphan_sessions_in_tx(&tx) else {
            return 0;
        };
        if tx.commit().is_ok() { rescued } else { 0 }
    } else {
        backfill_orphan_sessions_in_tx(conn).unwrap_or(0)
    }
}

pub fn open_read_connection(db_path: &Path) -> Result<Connection, String> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags)
        .map_err(|e| format!("打开只读历史连接失败: {e}"))?;
    let _ = conn.execute_batch("PRAGMA busy_timeout = 3000; PRAGMA temp_store = MEMORY;");
    Ok(conn)
}
