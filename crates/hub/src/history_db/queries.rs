//! `history.db` 并发只读查询接口（WAL 模式下零阻塞写线程）：启动种子加载、工具调用历史、后台任务历史回放、游标日志查询与存储压缩统计。

use std::fs;
use std::path::Path;

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::config::LogLevel;
use crate::log_store::redact_with_secrets;
use crate::sessions::SessionWebMeta;
use crate::tool_calls::{ToolCallRecord, ToolCallSource, ToolCallStatus};

use super::codec::{
    MAX_JOB_COMMAND_STORAGE_BYTES, MAX_JOB_OUTPUT_STORAGE_BYTES, MAX_LOG_LINE_STORAGE_BYTES,
    MAX_TOOL_ARGS_STORAGE_BYTES, MAX_TOOL_RESULT_STORAGE_BYTES, decode_text,
};
use super::schema::{HistoryStats, PersistedJobRow, PersistedSessionRow, open_read_connection};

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
    if let Ok(mut stmt) = conn.prepare(
        "SELECT session_id, created_at, last_seen, status, resumable, tool_call_count,
                target_id, client_name, web_provider, web_chat_id, web_url, web_title,
                agent_role, is_subagent, parent_session_id
         FROM sessions ORDER BY last_seen DESC LIMIT 1000",
    ) && let Ok(rows) = stmt.query_map([], |r| {
        Ok(PersistedSessionRow {
            session_id: r.get(0)?,
            created_at: r.get::<_, i64>(1)?.max(0) as u64,
            last_seen: r.get::<_, i64>(2)?.max(0) as u64,
            status: r.get(3)?,
            resumable: r.get::<_, i64>(4)? != 0,
            tool_call_count: r.get::<_, i64>(5)?.max(0) as u64,
            target_id: r.get(6)?,
            client_name: r.get(7)?,
            meta: SessionWebMeta {
                web_provider: r.get(8)?,
                web_chat_id: r.get(9)?,
                web_url: r.get(10)?,
                web_title: r.get(11)?,
                agent_role: r.get(12)?,
                is_subagent: r.get::<_, Option<i64>>(13)?.map(|v| v != 0),
                parent_session_id: r.get(14)?,
            },
        })
    }) {
        for item in rows.flatten() {
            sessions.push(item);
        }
    }

    let mut recent_tool_calls = query_tool_calls_inner(&conn, None, None, None, None, 300, &[]);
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
    let Ok(conn) = open_read_connection(db_path) else {
        return Vec::new();
    };
    query_tool_calls_inner(&conn, sid, sids, status, q, limit, secrets)
}

fn query_tool_calls_inner(
    conn: &Connection,
    sid: Option<&str>,
    sids: Option<&[String]>,
    status: Option<ToolCallStatus>,
    q: Option<&str>,
    limit: usize,
    secrets: &[String],
) -> Vec<ToolCallRecord> {
    let cap = limit.clamp(1, 2_000);
    let needle = q.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
    let scan_cap = if sid.is_some() || sids.is_some() || needle.is_some() || status.is_some() {
        10_000usize
    } else {
        cap
    };

    let Ok(mut stmt) = conn.prepare(
        "SELECT id, session_id, sid, tool, source, upstream_id, target_id, status,
                started_at, ended_at, duration_ms, args_encoding, args_blob, args_truncated,
                result_encoding, result_blob, result_truncated, is_error
         FROM tool_calls ORDER BY started_at DESC, seq DESC LIMIT ?1",
    ) else {
        return Vec::new();
    };

    let Ok(rows) = stmt.query_map(params![scan_cap as i64], |r| {
        let src_s: String = r.get(4)?;
        let st_s: String = r.get(7)?;
        let args_enc: i64 = r.get(11)?;
        let args_blob: Vec<u8> = r.get(12)?;
        let args_trunc: i64 = r.get(13)?;
        let res_enc: Option<i64> = r.get(14)?;
        let res_blob: Option<Vec<u8>> = r.get(15)?;
        let res_trunc: i64 = r.get(16)?;
        let is_err: i64 = r.get(17)?;
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            src_s,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<String>>(6)?,
            st_s,
            r.get::<_, i64>(8)?.max(0) as u64,
            r.get::<_, Option<i64>>(9)?.map(|v| v.max(0) as u64),
            r.get::<_, Option<i64>>(10)?.map(|v| v.max(0) as u64),
            args_enc,
            args_blob,
            args_trunc != 0,
            res_enc,
            res_blob,
            res_trunc != 0,
            is_err != 0,
        ))
    }) else {
        return Vec::new();
    };

    let mut out = Vec::with_capacity(cap.min(256));
    for item in rows.flatten() {
        let (
            id,
            session_id,
            short_sid,
            tool,
            src_s,
            upstream_id,
            target_id,
            st_s,
            started_at,
            ended_at,
            duration_ms,
            args_enc,
            args_blob,
            args_trunc,
            res_enc,
            res_blob,
            res_trunc,
            is_err,
        ) = item;

        let rec_status = ToolCallStatus::parse_str(&st_s).unwrap_or(ToolCallStatus::Ok);
        if let Some(st) = status
            && rec_status != st
        {
            continue;
        }
        if let Some(single) = sid
            && session_id != single
            && short_sid != single
        {
            continue;
        }
        if let Some(list) = sids
            && !list.is_empty()
            && !list.iter().any(|s| session_id == *s || short_sid == *s)
        {
            continue;
        }

        let raw_args = decode_text(args_enc, &args_blob, MAX_TOOL_ARGS_STORAGE_BYTES);
        let safe_args = redact_with_secrets(&raw_args, secrets);
        let safe_res = match (res_enc, res_blob) {
            (Some(enc), Some(blob)) => {
                let txt = decode_text(enc, &blob, MAX_TOOL_RESULT_STORAGE_BYTES);
                Some(redact_with_secrets(&txt, secrets))
            }
            _ => None,
        };

        if let Some(ref n) = needle {
            let hit = tool.to_lowercase().contains(n)
                || safe_args.to_lowercase().contains(n)
                || safe_res.as_ref().is_some_and(|p| p.to_lowercase().contains(n));
            if !hit {
                continue;
            }
        }

        out.push(ToolCallRecord {
            id,
            session_id,
            sid: short_sid,
            tool,
            source: if src_s == "upstream" {
                ToolCallSource::Upstream
            } else {
                ToolCallSource::Builtin
            },
            upstream_id,
            target_id,
            status: rec_status,
            started_at,
            ended_at,
            duration_ms,
            args: safe_args,
            args_truncated: args_trunc.then_some(true),
            result_preview: safe_res,
            result_truncated: res_trunc.then_some(true),
            is_error: Some(is_err),
        });
        if out.len() >= cap {
            break;
        }
    }
    out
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
                command_summary, command_encoding, command_blob
         FROM jobs_history ORDER BY started_at_ms DESC LIMIT ?1"
    } else {
        "SELECT job_key, job_id, node_id, node_label, pid, origin, status, exit_code,
                terminated_reason, started_at_ms, updated_at_ms, elapsed_ms, total_bytes,
                omitted_bytes, spill_capped, cwd, scope, target_id, target_label, session_id,
                command_summary, command_encoding, command_blob
         FROM jobs_history WHERE origin != 'output_archive' ORDER BY started_at_ms DESC LIMIT ?1"
    };
    let Ok(mut stmt) = conn.prepare(sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(params![cap as i64], |r| {
        let cmd_enc: i64 = r.get(21)?;
        let cmd_blob: Vec<u8> = r.get(22)?;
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
        let cmd_enc: i64 = r.get(21)?;
        let cmd_blob: Vec<u8> = r.get(22)?;
        let out_enc: i64 = r.get(23)?;
        let out_blob: Vec<u8> = r.get(24)?;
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
            output: Some(decode_text(out_enc, &out_blob, MAX_JOB_OUTPUT_STORAGE_BYTES)),
        })
    };

    if let Some(k) = job_key {
        conn.query_row(
            "SELECT job_key, job_id, node_id, node_label, pid, origin, status, exit_code,
                    terminated_reason, started_at_ms, updated_at_ms, elapsed_ms, total_bytes,
                    omitted_bytes, spill_capped, cwd, scope, target_id, target_label, session_id,
                    command_summary, command_encoding, command_blob, output_encoding, output_blob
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
                    command_summary, command_encoding, command_blob, output_encoding, output_blob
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
    let short_sids: Option<Vec<String>> = sids.map(|list| {
        list.iter()
            .map(|s| s.chars().take(8).collect::<String>())
            .collect()
    });

    let scan_cap = if min_level.is_some() || short_sids.is_some() || needle.is_some() {
        15_000usize
    } else {
        cap
    };

    let sql = if effective_after.is_some() {
        "SELECT seq, level, sid, line_encoding, line_blob
         FROM service_logs WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2"
    } else {
        "SELECT seq, level, sid, line_encoding, line_blob
         FROM service_logs ORDER BY seq DESC LIMIT ?1"
    };
    let Ok(mut stmt) = conn.prepare(sql) else {
        return LogQueryOutput {
            lines: Vec::new(),
            next_seq: current_max_seq,
            cursor_reset,
        };
    };

    type RawLogRow = (u64, String, Option<String>, i64, Vec<u8>);
    fn map_log_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawLogRow> {
        Ok((
            r.get::<_, i64>(0)?.max(0) as u64,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, Vec<u8>>(4)?,
        ))
    }

    let after_param = effective_after.unwrap_or(0) as i64;
    let map_fn: fn(&rusqlite::Row<'_>) -> rusqlite::Result<RawLogRow> = map_log_row;
    let rows_res = if effective_after.is_some() {
        stmt.query_map(params![after_param, scan_cap as i64], map_fn)
    } else {
        stmt.query_map(params![scan_cap as i64], map_fn)
    };

    let Ok(rows) = rows_res else {
        return LogQueryOutput {
            lines: Vec::new(),
            next_seq: current_max_seq,
            cursor_reset,
        };
    };

    let mut max_seen_seq = effective_after.unwrap_or(current_max_seq);
    let mut lines = Vec::with_capacity(cap.min(512));
    for item in rows.flatten() {
        let (seq, lvl_str, row_sid, enc, blob) = item;
        if seq > max_seen_seq {
            max_seen_seq = seq;
        }
        let lvl = LogLevel::parse_str(&lvl_str).unwrap_or(LogLevel::Info);
        if let Some(min_l) = min_level
            && lvl < min_l
        {
            continue;
        }
        if let Some(ref shorts) = short_sids
            && !shorts.is_empty()
        {
            let matched_sid = row_sid.as_ref().is_some_and(|rs| shorts.iter().any(|s| s == rs));
            if !matched_sid {
                continue;
            }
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

    stats.sessions_count = conn
        .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get::<_, i64>(0))
        .unwrap_or(0)
        .max(0) as u64;
    stats.tool_calls_count = conn
        .query_row("SELECT COUNT(*) FROM tool_calls", [], |r| r.get::<_, i64>(0))
        .unwrap_or(0)
        .max(0) as u64;
    stats.jobs_count = conn
        .query_row("SELECT COUNT(*) FROM jobs_history", [], |r| r.get::<_, i64>(0))
        .unwrap_or(0)
        .max(0) as u64;
    stats.logs_count = conn
        .query_row("SELECT COUNT(*) FROM service_logs", [], |r| r.get::<_, i64>(0))
        .unwrap_or(0)
        .max(0) as u64;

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
