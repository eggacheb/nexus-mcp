//! `history.db` 并发只读查询接口（WAL 模式下零阻塞写线程）：启动种子加载、单会话读取、后台任务回放、游标日志查询与存储统计。

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, params, params_from_iter};
use serde::{Deserialize, Serialize};

use crate::config::LogLevel;
use crate::log_store::redact_with_secrets;
use crate::sessions::SessionWebMeta;
use crate::tool_calls::{ToolCallRecord, ToolCallStatus};

use super::archive_queries::{GlobalToolCallsQuery, query_global_tool_calls};
use super::codec::{
    MAX_JOB_COMMAND_STORAGE_BYTES, MAX_JOB_OUTPUT_STORAGE_BYTES, MAX_LOG_LINE_STORAGE_BYTES,
    decode_text,
};
use super::schema::{HistoryStats, PersistedJobRow, PersistedSessionRow, open_read_connection};

pub(super) const SELECT_SESSION_COLS: &str = "session_id, created_at, last_seen, status, resumable, tool_call_count, \
    target_id, client_name, web_provider, web_chat_id, web_url, web_title, web_title_auto, \
    agent_role, is_subagent, parent_session_id, archived_at, pinned";

pub struct StartupSeed {
    pub max_local_job_seq: u64,
    pub max_tool_call_seq: u64,
    pub sessions: Vec<PersistedSessionRow>,
    pub recent_tool_calls: Vec<ToolCallRecord>,
    pub recent_logs: Vec<(LogLevel, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogQueryOutput {
    pub lines: Vec<String>,
    pub next_seq: u64,
    pub cursor_reset: bool,
}

fn opt_trimmed_col(r: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<Option<String>> {
    Ok(r.get::<_, Option<String>>(idx)?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty()))
}

pub(super) fn map_session_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<PersistedSessionRow> {
    Ok(PersistedSessionRow {
        session_id: r.get(0)?,
        created_at: r.get::<_, i64>(1)?.max(0) as u64,
        last_seen: r.get::<_, i64>(2)?.max(0) as u64,
        status: r.get(3)?,
        resumable: r.get::<_, i64>(4)? != 0,
        tool_call_count: r.get::<_, i64>(5)?.max(0) as u64,
        target_id: opt_trimmed_col(r, 6)?,
        client_name: opt_trimmed_col(r, 7)?,
        meta: SessionWebMeta {
            web_provider: opt_trimmed_col(r, 8)?,
            web_chat_id: opt_trimmed_col(r, 9)?,
            web_url: opt_trimmed_col(r, 10)?,
            web_title: opt_trimmed_col(r, 11)?,
            web_title_auto: r.get::<_, Option<i64>>(12)?.map(|v| v != 0),
            agent_role: opt_trimmed_col(r, 13)?,
            is_subagent: r.get::<_, Option<i64>>(14)?.map(|v| v != 0),
            parent_session_id: opt_trimmed_col(r, 15)?,
        },
        archived_at: r.get::<_, Option<i64>>(16)?.map(|v| v.max(0) as u64),
        pinned: r.get::<_, i64>(17).unwrap_or(0) != 0,
    })
}

pub(super) fn read_session_row_from_conn(
    conn: &Connection,
    sid: &str,
) -> Option<PersistedSessionRow> {
    let sql = format!("SELECT {SELECT_SESSION_COLS} FROM sessions WHERE session_id = ?1");
    conn.query_row(&sql, params![sid], map_session_row).ok()
}

pub fn get_session_by_id(db_path: &Path, sid: &str) -> Option<PersistedSessionRow> {
    let conn = open_read_connection(db_path).ok()?;
    read_session_row_from_conn(&conn, sid)
}

fn parse_meta_u64(conn: &Connection, key: &str) -> u64 {
    conn.query_row("SELECT val FROM meta WHERE key = ?1", params![key], |r| {
        r.get::<_, String>(0)
    })
    .ok()
    .and_then(|s| s.parse::<u64>().ok())
    .unwrap_or(0)
}

pub fn load_startup_seed(db_path: &Path) -> Result<StartupSeed, String> {
    let conn = open_read_connection(db_path)?;

    let meta_job_seq = parse_meta_u64(&conn, "job_seq");
    let table_job_seq: u64 = conn
        .query_row(
            "SELECT COALESCE(MAX(CAST(SUBSTR(job_id, 5) AS INTEGER)), 0)
             FROM jobs_history WHERE node_id = 'local' AND job_id LIKE 'job-%'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
        .max(0) as u64;
    let max_local_job_seq = meta_job_seq.max(table_job_seq);

    let meta_tc_seq = parse_meta_u64(&conn, "tool_call_seq");
    let table_tc_seq: u64 = conn
        .query_row("SELECT COALESCE(MAX(seq), 0) FROM tool_calls", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap_or(0)
        .max(0) as u64;
    let max_tool_call_seq = meta_tc_seq.max(table_tc_seq);

    let mut sessions = Vec::new();
    let sess_sql = format!(
        "SELECT {SELECT_SESSION_COLS} FROM sessions
         WHERE status != 'archived'
         ORDER BY pinned DESC, last_seen DESC LIMIT 1500"
    );
    if let Ok(mut stmt) = conn.prepare(&sess_sql)
        && let Ok(rows) = stmt.query_map([], map_session_row)
    {
        for item in rows.flatten() {
            sessions.push(item);
        }
    }

    let mut recent_tool_calls = query_global_tool_calls(
        db_path,
        &GlobalToolCallsQuery {
            limit: 400,
            ..Default::default()
        },
    )
    .calls;
    recent_tool_calls.reverse();

    let mut recent_logs = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT level, line_encoding, line_blob FROM service_logs ORDER BY seq DESC LIMIT 2000",
    ) && let Ok(rows) = stmt.query_map([], |r| {
        let lvl_str: String = r.get(0)?;
        let enc: i64 = r.get(1)?;
        let blob: Vec<u8> = r.get(2)?;
        let lvl = LogLevel::parse_str(&lvl_str).unwrap_or(LogLevel::Info);
        let line = decode_text(enc, &blob, MAX_LOG_LINE_STORAGE_BYTES);
        Ok((lvl, line))
    }) {
        for item in rows.flatten() {
            recent_logs.push(item);
        }
    }
    recent_logs.reverse();

    Ok(StartupSeed {
        max_local_job_seq,
        max_tool_call_seq,
        sessions,
        recent_tool_calls,
        recent_logs,
    })
}

pub fn query_tool_calls(
    db_path: &Path,
    sid: Option<&str>,
    sids: Option<&[String]>,
    status: Option<ToolCallStatus>,
    q: Option<&str>,
    limit: usize,
    secrets: &[String],
) -> Vec<ToolCallRecord> {
    let mut merged_sids = Vec::new();
    if let Some(single) = sid.map(str::trim).filter(|s| !s.is_empty()) {
        merged_sids.push(single.to_string());
    }
    if let Some(list) = sids {
        for item in list {
            let t = item.trim();
            if !t.is_empty() && !merged_sids.iter().any(|x| x == t) {
                merged_sids.push(t.to_string());
            }
        }
    }
    let status_str = status.map(|st| match st {
        ToolCallStatus::Running => "running".to_string(),
        ToolCallStatus::Ok => "ok".to_string(),
        ToolCallStatus::Error => "error".to_string(),
    });
    query_global_tool_calls(
        db_path,
        &GlobalToolCallsQuery {
            sids: merged_sids,
            before_seq: None,
            tools: Vec::new(),
            category: None,
            source: None,
            status: status_str,
            target_id: None,
            q: q.map(String::from),
            limit: limit.clamp(1, 2_000),
            include_attribution: false,
            secrets: secrets.to_vec(),
            live_active_sids: HashSet::new(),
        },
    )
    .calls
}

pub fn query_jobs_history(
    db_path: &Path,
    include_archives: bool,
    limit: usize,
) -> Vec<PersistedJobRow> {
    let Ok(conn) = open_read_connection(db_path) else {
        return Vec::new();
    };
    let cap = limit.clamp(1, 1_000);
    let sql = if include_archives {
        "SELECT job_key, job_id, node_id, node_label, pid, origin, status, exit_code,
                terminated_reason, started_at_ms, updated_at_ms, elapsed_ms, total_bytes,
                omitted_bytes, spill_capped, cwd, scope, target_id, target_label, session_id,
                command_summary, output_raw_len, command_encoding, command_blob
         FROM jobs_history ORDER BY started_at_ms DESC LIMIT ?1"
    } else {
        "SELECT job_key, job_id, node_id, node_label, pid, origin, status, exit_code,
                terminated_reason, started_at_ms, updated_at_ms, elapsed_ms, total_bytes,
                omitted_bytes, spill_capped, cwd, scope, target_id, target_label, session_id,
                command_summary, output_raw_len, command_encoding, command_blob
         FROM jobs_history WHERE origin != 'output_archive' ORDER BY started_at_ms DESC LIMIT ?1"
    };
    let Ok(mut stmt) = conn.prepare(sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(params![cap as i64], |r| {
        let out_raw_len = r.get::<_, i64>(21)?.max(0) as usize;
        let cmd_enc: i64 = r.get(22)?;
        let cmd_blob: Vec<u8> = r.get(23)?;
        Ok(PersistedJobRow {
            job_key: r.get(0)?,
            job_id: r.get(1)?,
            node_id: r.get(2)?,
            node_label: r.get(3)?,
            pid: r.get::<_, Option<i64>>(4)?.map(|v| v.max(0) as u64),
            origin: r.get(5)?,
            status: r.get(6)?,
            exit_code: r.get(7)?,
            terminated_reason: r.get(8)?,
            started_at_ms: r.get::<_, i64>(9)?.max(0) as u64,
            updated_at_ms: r.get::<_, i64>(10)?.max(0) as u64,
            elapsed_ms: r.get::<_, i64>(11)?.max(0) as u64,
            total_bytes: r.get::<_, i64>(12)?.max(0) as u64,
            omitted_bytes: r.get::<_, i64>(13)?.max(0) as u64,
            spill_capped: r.get::<_, i64>(14)? != 0,
            cwd: r.get(15)?,
            scope: r.get(16)?,
            target_id: r.get(17)?,
            target_label: r.get(18)?,
            session_id: r.get(19)?,
            command_summary: r.get(20)?,
            command: decode_text(cmd_enc, &cmd_blob, MAX_JOB_COMMAND_STORAGE_BYTES),
            output_raw_len: out_raw_len,
            output: None,
        })
    }) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

pub fn get_job_with_output(
    db_path: &Path,
    job_key: Option<&str>,
    node_id: &str,
    inner_job_id: &str,
) -> Option<PersistedJobRow> {
    let conn = open_read_connection(db_path).ok()?;
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<PersistedJobRow> {
        let out_raw_len = r.get::<_, i64>(21)?.max(0) as usize;
        let cmd_enc: i64 = r.get(22)?;
        let cmd_blob: Vec<u8> = r.get(23)?;
        let out_enc: i64 = r.get(24)?;
        let out_blob: Vec<u8> = r.get(25)?;
        Ok(PersistedJobRow {
            job_key: r.get(0)?,
            job_id: r.get(1)?,
            node_id: r.get(2)?,
            node_label: r.get(3)?,
            pid: r.get::<_, Option<i64>>(4)?.map(|v| v.max(0) as u64),
            origin: r.get(5)?,
            status: r.get(6)?,
            exit_code: r.get(7)?,
            terminated_reason: r.get(8)?,
            started_at_ms: r.get::<_, i64>(9)?.max(0) as u64,
            updated_at_ms: r.get::<_, i64>(10)?.max(0) as u64,
            elapsed_ms: r.get::<_, i64>(11)?.max(0) as u64,
            total_bytes: r.get::<_, i64>(12)?.max(0) as u64,
            omitted_bytes: r.get::<_, i64>(13)?.max(0) as u64,
            spill_capped: r.get::<_, i64>(14)? != 0,
            cwd: r.get(15)?,
            scope: r.get(16)?,
            target_id: r.get(17)?,
            target_label: r.get(18)?,
            session_id: r.get(19)?,
            command_summary: r.get(20)?,
            command: decode_text(cmd_enc, &cmd_blob, MAX_JOB_COMMAND_STORAGE_BYTES),
            output_raw_len: out_raw_len,
            output: Some(decode_text(out_enc, &out_blob, MAX_JOB_OUTPUT_STORAGE_BYTES)),
        })
    };

    if let Some(k) = job_key {
        conn.query_row(
            "SELECT job_key, job_id, node_id, node_label, pid, origin, status, exit_code,
                    terminated_reason, started_at_ms, updated_at_ms, elapsed_ms, total_bytes,
                    omitted_bytes, spill_capped, cwd, scope, target_id, target_label, session_id,
                    command_summary, output_raw_len, command_encoding, command_blob, output_encoding, output_blob
             FROM jobs_history WHERE job_key = ?1",
            params![k],
            map_row,
        )
        .ok()
    } else {
        conn.query_row(
            "SELECT job_key, job_id, node_id, node_label, pid, origin, status, exit_code,
                    terminated_reason, started_at_ms, updated_at_ms, elapsed_ms, total_bytes,
                    omitted_bytes, spill_capped, cwd, scope, target_id, target_label, session_id,
                    command_summary, output_raw_len, command_encoding, command_blob, output_encoding, output_blob
             FROM jobs_history WHERE node_id = ?1 AND job_id = ?2
             ORDER BY started_at_ms DESC LIMIT 1",
            params![node_id, inner_job_id],
            map_row,
        )
        .ok()
    }
}

pub fn query_logs(
    db_path: &Path,
    min_level: Option<LogLevel>,
    sids: Option<&[String]>,
    q: Option<&str>,
    after_seq: Option<u64>,
    limit: usize,
    secrets: &[String],
) -> LogQueryOutput {
    let Ok(conn) = open_read_connection(db_path) else {
        return LogQueryOutput {
            lines: Vec::new(),
            next_seq: 0,
            cursor_reset: false,
        };
    };

    let current_max_seq: u64 = conn
        .query_row("SELECT COALESCE(MAX(seq), 0) FROM service_logs", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap_or(0)
        .max(0) as u64;

    let mut cursor_reset = false;
    let effective_after = match after_seq {
        Some(a) if a > current_max_seq => {
            cursor_reset = true;
            None
        }
        other => other,
    };

    let cap = limit.clamp(1, 3_000);
    let needle = q.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
    let mut sid_filters: Vec<String> = Vec::new();
    if let Some(list) = sids {
        for raw in list {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let short: String = trimmed.chars().take(8).collect();
            if !sid_filters.contains(&short) {
                sid_filters.push(short.clone());
            }
            if trimmed != short && !sid_filters.iter().any(|x| x == trimmed) {
                sid_filters.push(trimmed.to_string());
            }
        }
    }

    let scan_cap = if min_level.is_some() || needle.is_some() {
        15_000usize
    } else {
        cap
    };

    let mut clauses: Vec<String> = Vec::new();
    let mut bind_vals: Vec<SqlValue> = Vec::new();
    if let Some(after) = effective_after {
        clauses.push("seq > ?".to_string());
        bind_vals.push(SqlValue::Integer(after as i64));
    }
    if !sid_filters.is_empty() {
        let ph = std::iter::repeat_n("?", sid_filters.len())
            .collect::<Vec<_>>()
            .join(",");
        clauses.push(format!("sid IN ({ph})"));
        for s in &sid_filters {
            bind_vals.push(SqlValue::Text(s.clone()));
        }
    }
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let order_sql = if effective_after.is_some() {
        "ORDER BY seq ASC"
    } else {
        "ORDER BY seq DESC"
    };
    let sql = format!(
        "SELECT seq, level, line_encoding, line_blob
         FROM service_logs {where_sql} {order_sql} LIMIT ?"
    );
    bind_vals.push(SqlValue::Integer(scan_cap as i64));

    let Ok(mut stmt) = conn.prepare(&sql) else {
        return LogQueryOutput {
            lines: Vec::new(),
            next_seq: current_max_seq,
            cursor_reset,
        };
    };

    let Ok(rows) = stmt.query_map(params_from_iter(bind_vals), |r| {
        Ok((
            r.get::<_, i64>(0)?.max(0) as u64,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, Vec<u8>>(3)?,
        ))
    }) else {
        return LogQueryOutput {
            lines: Vec::new(),
            next_seq: current_max_seq,
            cursor_reset,
        };
    };

    let mut max_seen_seq = effective_after.unwrap_or(current_max_seq);
    let mut lines = Vec::with_capacity(cap.min(512));
    for item in rows.flatten() {
        let (seq, lvl_str, enc, blob) = item;
        if seq > max_seen_seq {
            max_seen_seq = seq;
        }
        let lvl = LogLevel::parse_str(&lvl_str).unwrap_or(LogLevel::Info);
        if let Some(min_l) = min_level
            && lvl < min_l
        {
            continue;
        }
        let raw_line = decode_text(enc, &blob, MAX_LOG_LINE_STORAGE_BYTES);
        let redacted = redact_with_secrets(&raw_line, secrets);
        if let Some(ref n) = needle
            && !redacted.to_lowercase().contains(n)
        {
            continue;
        }
        lines.push(redacted);
        if lines.len() >= cap {
            break;
        }
    }
    if effective_after.is_none() {
        lines.reverse();
    }

    LogQueryOutput {
        lines,
        next_seq: if effective_after.is_some() {
            max_seen_seq
        } else {
            max_seen_seq.max(current_max_seq)
        },
        cursor_reset,
    }
}

pub fn compute_storage_stats(db_path: &Path, retention_days: u32) -> HistoryStats {
    let db_bytes = fs::metadata(db_path).map(|m| m.len()).unwrap_or(0);
    let wal_path = db_path.with_extension("db-wal");
    let wal_bytes = fs::metadata(wal_path).map(|m| m.len()).unwrap_or(0);
    let mut stats = HistoryStats {
        db_bytes,
        wal_bytes,
        total_bytes: db_bytes.saturating_add(wal_bytes),
        retention_days,
        ..Default::default()
    };

    let Ok(conn) = open_read_connection(db_path) else {
        return stats;
    };

    let page_size: u64 = conn
        .query_row("PRAGMA page_size;", [], |r| r.get::<_, i64>(0))
        .unwrap_or(4096)
        .max(0) as u64;
    let freelist: u64 = conn
        .query_row("PRAGMA freelist_count;", [], |r| r.get::<_, i64>(0))
        .unwrap_or(0)
        .max(0) as u64;
    stats.free_bytes = page_size.saturating_mul(freelist);

    let count_u64 = |sql: &str| -> u64 {
        conn.query_row(sql, [], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
            .max(0) as u64
    };

    if let Ok((total_s, arch_s, sub_s, pin_s)) = conn.query_row(
        "SELECT COUNT(*),
                COALESCE(SUM(CASE WHEN status = 'archived' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE
                    WHEN COALESCE(is_subagent, 0) != 0
                      OR (agent_role IS NOT NULL AND TRIM(agent_role) != '')
                      OR (parent_session_id IS NOT NULL AND TRIM(parent_session_id) != '')
                    THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN pinned != 0 THEN 1 ELSE 0 END), 0)
         FROM sessions",
        [],
        |r| {
            Ok((
                r.get::<_, i64>(0).unwrap_or(0).max(0) as u64,
                r.get::<_, i64>(1).unwrap_or(0).max(0) as u64,
                r.get::<_, i64>(2).unwrap_or(0).max(0) as u64,
                r.get::<_, i64>(3).unwrap_or(0).max(0) as u64,
            ))
        },
    ) {
        stats.sessions_count = total_s;
        stats.archived_sessions_count = arch_s;
        stats.subagents_count = sub_s;
        stats.pinned_sessions_count = pin_s;
    }
    stats.tool_calls_count = count_u64("SELECT COUNT(*) FROM tool_calls");
    stats.jobs_count = count_u64("SELECT COUNT(*) FROM jobs_history");
    stats.logs_count = count_u64("SELECT COUNT(*) FROM service_logs");

    let sum_pair = |sql: &str| -> (u64, u64) {
        conn.query_row(sql, [], |r| {
            Ok((
                r.get::<_, i64>(0).unwrap_or(0).max(0) as u64,
                r.get::<_, i64>(1).unwrap_or(0).max(0) as u64,
            ))
        })
        .unwrap_or((0, 0))
    };

    let (tc_raw, tc_blob) = sum_pair(
        "SELECT COALESCE(SUM(args_raw_len + result_raw_len), 0),
                COALESCE(SUM(LENGTH(args_blob) + COALESCE(LENGTH(result_blob), 0)), 0)
         FROM tool_calls",
    );
    let (jb_raw, jb_blob) = sum_pair(
        "SELECT COALESCE(SUM(command_raw_len + output_raw_len), 0),
                COALESCE(SUM(LENGTH(command_blob) + LENGTH(output_blob)), 0)
         FROM jobs_history",
    );
    let (lg_raw, lg_blob) = sum_pair(
        "SELECT COALESCE(SUM(line_raw_len), 0),
                COALESCE(SUM(LENGTH(line_blob)), 0)
         FROM service_logs",
    );

    stats.uncompressed_payload_bytes = tc_raw.saturating_add(jb_raw).saturating_add(lg_raw);
    stats.compressed_blob_bytes = tc_blob.saturating_add(jb_blob).saturating_add(lg_blob);
    stats.saved_bytes = stats
        .uncompressed_payload_bytes
        .saturating_sub(stats.compressed_blob_bytes);

    let oldest: Option<i64> = conn
        .query_row(
            "SELECT MIN(ts) FROM (
                SELECT MIN(created_at) AS ts FROM sessions
                UNION ALL SELECT MIN(started_at) FROM tool_calls
                UNION ALL SELECT MIN(started_at_ms) FROM jobs_history
                UNION ALL SELECT MIN(ts_ms) FROM service_logs
             ) WHERE ts IS NOT NULL AND ts > 0",
            [],
            |r| r.get(0),
        )
        .ok()
        .flatten();
    stats.oldest_ts_ms = oldest.map(|v| v.max(0) as u64);

    stats
}
