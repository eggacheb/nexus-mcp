//! `HistoryWriter` 单条写操作的 SQL 执行辅助（会话生命周期更新、置顶继承与簇级联、工具调用压缩落盘、任务快照合并与日志追加）。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::{Connection, Params, params};

static WRITE_ERROR_COUNT: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
pub(crate) fn write_error_count() -> u64 {
    WRITE_ERROR_COUNT.load(Ordering::Relaxed)
}

fn exec_logged<P: Params>(tx: &Connection, op: &str, sql: &str, params: P) -> usize {
    match tx.execute(sql, params) {
        Ok(changed) => changed,
        Err(err) => {
            WRITE_ERROR_COUNT.fetch_add(1, Ordering::Relaxed);
            eprintln!("[nexus-hub][history_db] {op} 写入失败: {err}");
            0
        }
    }
}

use crate::tool_calls::{ToolCallSource, ToolCallStatus};

use super::codec::{
    MAX_JOB_COMMAND_STORAGE_BYTES, MAX_JOB_OUTPUT_STORAGE_BYTES, MAX_LOG_LINE_STORAGE_BYTES,
    MAX_TOOL_ARGS_STORAGE_BYTES, MAX_TOOL_RESULT_STORAGE_BYTES, encode_text,
    sanitize_and_cap_for_storage,
};
use super::queries::read_session_row_from_conn;
use super::schema::{
    PersistedJobRow, PersistedLogRow, PersistedSessionRow, PersistedToolCallRow,
};

fn trim_non_empty(opt: Option<&str>) -> Option<&str> {
    opt.map(str::trim).filter(|s| !s.is_empty())
}

/// 判定会话在 `UpsertSession` 时是否应保留或自动继承父会话 / 同网页对话的 `pinned = 1` 状态。
fn resolve_inherited_pinned(tx: &Connection, r: &PersistedSessionRow) -> bool {
    if r.pinned {
        return true;
    }

    type ExistingPinRow = (i64, Option<String>, Option<String>, Option<String>);
    let existing: Option<ExistingPinRow> = tx
        .query_row(
            "SELECT pinned, parent_session_id, web_chat_id, web_url
             FROM sessions WHERE session_id = ?1",
            params![r.session_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .ok();

    if let Some((pin_val, _, _, _)) = &existing
        && *pin_val != 0
    {
        return true;
    }

    let existing_parent = existing.as_ref().and_then(|t| t.1.as_deref());
    let existing_chat = existing.as_ref().and_then(|t| t.2.as_deref());
    let existing_url = existing.as_ref().and_then(|t| t.3.as_deref());

    if let Some(pid) =
        trim_non_empty(r.meta.parent_session_id.as_deref()).or_else(|| trim_non_empty(existing_parent))
    {
        let hit = if pid.chars().count() == 8 {
            tx.query_row(
                "SELECT 1 FROM sessions
                 WHERE (session_id = ?1 OR SUBSTR(session_id, 1, 8) = ?1) AND pinned != 0
                 LIMIT 1",
                params![pid],
                |_| Ok(()),
            )
            .is_ok()
        } else {
            tx.query_row(
                "SELECT 1 FROM sessions WHERE session_id = ?1 AND pinned != 0 LIMIT 1",
                params![pid],
                |_| Ok(()),
            )
            .is_ok()
        };
        if hit {
            return true;
        }
    }

    if let Some(cid) =
        trim_non_empty(r.meta.web_chat_id.as_deref()).or_else(|| trim_non_empty(existing_chat))
        && tx
            .query_row(
                "SELECT 1 FROM sessions WHERE web_chat_id = ?1 AND pinned != 0 LIMIT 1",
                params![cid],
                |_| Ok(()),
            )
            .is_ok()
    {
        return true;
    }

    if let Some(url) =
        trim_non_empty(r.meta.web_url.as_deref()).or_else(|| trim_non_empty(existing_url))
        && tx
            .query_row(
                "SELECT 1 FROM sessions WHERE web_url = ?1 AND pinned != 0 LIMIT 1",
                params![url],
                |_| Ok(()),
            )
            .is_ok()
    {
        return true;
    }

    false
}

pub(super) fn exec_upsert_session(tx: &Connection, r: &PersistedSessionRow) {
    let sub_i64 = r.meta.is_subagent.map(|b| if b { 1i64 } else { 0i64 });
    let title_auto_i64 = r.meta.web_title_auto.map(|b| if b { 1i64 } else { 0i64 });
    let safe_web_chat_id = r
        .meta
        .web_chat_id
        .as_deref()
        .map(nexus_executor::redact_command_summary);
    let safe_web_url = r
        .meta
        .web_url
        .as_deref()
        .map(nexus_executor::redact_command_summary);
    let safe_web_title = r
        .meta
        .web_title
        .as_deref()
        .map(nexus_executor::redact_command_summary);
    let safe_agent_role = r
        .meta
        .agent_role
        .as_deref()
        .map(nexus_executor::redact_command_summary);
    let effective_pinned = resolve_inherited_pinned(tx, r);
    let _ = exec_logged(
        tx,
        "upsert_session",
        "INSERT INTO sessions (
            session_id, created_at, last_seen, status, resumable, tool_call_count,
            target_id, client_name, web_provider, web_chat_id, web_url, web_title, web_title_auto,
            agent_role, is_subagent, parent_session_id, archived_at, pinned
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
         ON CONFLICT(session_id) DO UPDATE SET
            created_at = MIN(sessions.created_at, excluded.created_at),
            last_seen = MAX(sessions.last_seen, excluded.last_seen),
            status = excluded.status,
            resumable = excluded.resumable,
            tool_call_count = MAX(sessions.tool_call_count, excluded.tool_call_count),
            target_id = COALESCE(NULLIF(excluded.target_id, ''), sessions.target_id),
            client_name = COALESCE(NULLIF(excluded.client_name, ''), sessions.client_name),
            web_provider = COALESCE(NULLIF(excluded.web_provider, ''), sessions.web_provider),
            web_chat_id = COALESCE(NULLIF(excluded.web_chat_id, ''), sessions.web_chat_id),
            web_url = COALESCE(NULLIF(excluded.web_url, ''), sessions.web_url),
            web_title = COALESCE(NULLIF(excluded.web_title, ''), sessions.web_title),
            web_title_auto = CASE
                WHEN NULLIF(excluded.web_title, '') IS NOT NULL THEN excluded.web_title_auto
                ELSE sessions.web_title_auto
            END,
            agent_role = COALESCE(NULLIF(excluded.agent_role, ''), sessions.agent_role),
            is_subagent = COALESCE(excluded.is_subagent, sessions.is_subagent),
            parent_session_id = COALESCE(NULLIF(excluded.parent_session_id, ''), sessions.parent_session_id),
            archived_at = excluded.archived_at,
            pinned = MAX(sessions.pinned, excluded.pinned)",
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
            safe_web_chat_id,
            safe_web_url,
            safe_web_title,
            title_auto_i64,
            safe_agent_role,
            sub_i64,
            r.meta.parent_session_id,
            r.archived_at.map(|v| v as i64),
            if effective_pinned { 1i64 } else { 0i64 },
        ],
    );
}

pub(super) fn exec_archive_sessions(
    tx: &Connection,
    session_ids: &[String],
    archived_at: u64,
) -> Vec<String> {
    let mut archived = Vec::with_capacity(session_ids.len());
    let ts = archived_at as i64;
    for sid in session_ids {
        if exec_logged(
            tx,
            "archive_session",
            "UPDATE sessions
                 SET status = 'archived',
                     resumable = 0,
                     archived_at = COALESCE(archived_at, ?1)
                 WHERE session_id = ?2",
            params![ts, sid],
        ) > 0
        {
            archived.push(sid.clone());
        }
    }
    archived
}

pub(super) fn exec_restore_sessions(
    tx: &Connection,
    session_ids: &[String],
) -> Vec<PersistedSessionRow> {
    let mut restored = Vec::with_capacity(session_ids.len());
    for sid in session_ids {
        let changed = exec_logged(
            tx,
            "restore_session",
            "UPDATE sessions
                 SET status = CASE
                        WHEN COALESCE(is_subagent, 0) != 0
                          OR (agent_role IS NOT NULL AND agent_role != '')
                          OR (parent_session_id IS NOT NULL AND parent_session_id != '')
                        THEN 'ended'
                        ELSE 'dormant'
                     END,
                     resumable = CASE
                        WHEN COALESCE(is_subagent, 0) != 0
                          OR (agent_role IS NOT NULL AND agent_role != '')
                          OR (parent_session_id IS NOT NULL AND parent_session_id != '')
                        THEN 0
                        ELSE 1
                     END,
                     archived_at = NULL
                 WHERE session_id = ?1 AND status = 'archived'",
            params![sid],
        );
        if changed > 0
            && let Some(row) = read_session_row_from_conn(tx, sid)
        {
            restored.push(row);
        }
    }
    restored
}

struct PinGraphRow {
    session_id: String,
    short_sid: String,
    parent_session_id: Option<String>,
    web_chat_id: Option<String>,
    web_url: Option<String>,
}

/// 在写事务内按父子链（含 8 位短 ID）及相同 `web_chat_id` / `web_url` 双向级联更新 `pinned` 列。
pub(super) fn exec_set_sessions_pinned(
    tx: &Connection,
    session_ids: &[String],
    pinned: bool,
) -> usize {
    let mut expanded: HashSet<String> = session_ids
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    if expanded.is_empty() {
        return 0;
    }

    let mut all_rows = Vec::new();
    if let Ok(mut stmt) = tx.prepare(
        "SELECT session_id, parent_session_id, web_chat_id, web_url FROM sessions",
    ) && let Ok(rows) = stmt.query_map([], |r| {
        let sid: String = r.get(0)?;
        let short_sid: String = sid.chars().take(8).collect();
        let clean = |v: Option<String>| v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        Ok(PinGraphRow {
            session_id: sid,
            short_sid,
            parent_session_id: clean(r.get(1)?),
            web_chat_id: clean(r.get(2)?),
            web_url: clean(r.get(3)?),
        })
    }) {
        for item in rows.flatten() {
            all_rows.push(item);
        }
    }

    if !all_rows.is_empty() {
        let mut short_map: HashMap<&str, Vec<&str>> = HashMap::new();
        for r in &all_rows {
            short_map
                .entry(r.short_sid.as_str())
                .or_default()
                .push(r.session_id.as_str());
        }
        loop {
            let mut changed = false;
            for r in &all_rows {
                if !expanded.contains(&r.session_id) {
                    continue;
                }
                if let Some(ref pid) = r.parent_session_id {
                    changed |= expanded.insert(pid.clone());
                    if pid.chars().count() == 8 {
                        for &f in short_map.get(pid.as_str()).into_iter().flatten() {
                            changed |= expanded.insert(f.to_string());
                        }
                    }
                }
            }
            let exp_shorts: HashSet<String> =
                expanded.iter().map(|s| s.chars().take(8).collect()).collect();
            let mut chats: HashSet<&str> = HashSet::new();
            let mut urls: HashSet<&str> = HashSet::new();
            for r in &all_rows {
                if expanded.contains(&r.session_id) {
                    if let Some(ref c) = r.web_chat_id {
                        chats.insert(c.as_str());
                    }
                    if let Some(ref u) = r.web_url {
                        urls.insert(u.as_str());
                    }
                }
            }
            for r in &all_rows {
                if expanded.contains(&r.session_id) {
                    continue;
                }
                let child_hit = r.parent_session_id.as_deref().is_some_and(|pid| {
                    expanded.contains(pid) || (pid.chars().count() == 8 && exp_shorts.contains(pid))
                });
                let chat_hit = r.web_chat_id.as_deref().is_some_and(|c| chats.contains(c));
                let url_hit = r.web_url.as_deref().is_some_and(|u| urls.contains(u));
                if (child_hit || chat_hit || url_hit) && expanded.insert(r.session_id.clone()) {
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    let pin_val = if pinned { 1i64 } else { 0i64 };
    let mut updated = 0usize;
    for sid in expanded {
        updated += exec_logged(
            tx,
            "set_session_pinned",
            "UPDATE sessions SET pinned = ?1 WHERE session_id = ?2",
            params![pin_val, sid],
        );
    }
    updated
}

/// 物理删除会话：同步抹除关联 `tool_calls` 与非 running `jobs_history`（运行中任务解绑 `session_id`），杜绝重启孤儿回填僵尸复活。
pub(super) fn exec_purge_sessions(
    tx: &Connection,
    session_ids: &[String],
    _delete_tool_calls: bool,
) -> usize {
    let mut deleted = 0usize;
    for raw_sid in session_ids {
        let sid = raw_sid.trim();
        if sid.is_empty() {
            continue;
        }
        deleted += exec_logged(
            tx,
            "purge_session",
            "DELETE FROM sessions WHERE session_id = ?1",
            params![sid],
        );
        let _ = exec_logged(
            tx,
            "purge_session_tool_calls",
            "DELETE FROM tool_calls WHERE session_id = ?1",
            params![sid],
        );
        let _ = exec_logged(
            tx,
            "purge_session_jobs",
            "DELETE FROM jobs_history WHERE session_id = ?1 AND status != 'running'",
            params![sid],
        );
        let _ = exec_logged(
            tx,
            "unbind_running_jobs",
            "UPDATE jobs_history SET session_id = NULL WHERE session_id = ?1 AND status = 'running'",
            params![sid],
        );
    }
    deleted
}

pub(super) fn exec_upsert_tool_call(tx: &Connection, r: &PersistedToolCallRow) {
    let src_str = match r.source {
        ToolCallSource::Builtin => "builtin",
        ToolCallSource::Upstream => "upstream",
    };
    let st_str = match r.status {
        ToolCallStatus::Running => "running",
        ToolCallStatus::Ok => "ok",
        ToolCallStatus::Error => "error",
    };
    let (capped_args, args_extra_trunc) =
        sanitize_and_cap_for_storage(&r.args, MAX_TOOL_ARGS_STORAGE_BYTES, &[]);
    let (args_enc, args_blob, args_raw_len) = encode_text(&capped_args);
    let (res_enc, res_blob, res_raw_len, res_trunc) = match r.result_preview {
        Some(ref p) => {
            let (capped_res, extra_trunc) =
                sanitize_and_cap_for_storage(p, MAX_TOOL_RESULT_STORAGE_BYTES, &[]);
            let (enc, blob, raw_len) = encode_text(&capped_res);
            (Some(enc), Some(blob), raw_len, r.result_truncated || extra_trunc)
        }
        None => (None, None, 0usize, r.result_truncated),
    };
    let _ = exec_logged(
        tx,
        "upsert_tool_call",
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
    let _ = exec_logged(
        tx,
        "upsert_tool_call_seq",
        "INSERT INTO meta(key, val) VALUES ('tool_call_seq', ?1)
         ON CONFLICT(key) DO UPDATE SET val = CASE WHEN CAST(excluded.val AS INTEGER) > CAST(meta.val AS INTEGER) THEN excluded.val ELSE meta.val END",
        params![r.seq.to_string()],
    );
}

pub(super) fn exec_upsert_job(tx: &Connection, r: &PersistedJobRow) {
    let (capped_cmd, _) =
        sanitize_and_cap_for_storage(&r.command, MAX_JOB_COMMAND_STORAGE_BYTES, &[]);
    let (cmd_enc, cmd_blob, cmd_raw_len) = encode_text(&capped_cmd);
    let (out_enc, out_blob, out_raw_len) = match r.output {
        Some(ref out_txt) => {
            let (capped_out, _) =
                sanitize_and_cap_for_storage(out_txt, MAX_JOB_OUTPUT_STORAGE_BYTES, &[]);
            encode_text(&capped_out)
        }
        None => (0i64, Vec::new(), 0usize),
    };

    let _ = exec_logged(
        tx,
        "upsert_job",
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
            output_raw_len = CASE WHEN ?28 != 0 AND (jobs_history.output_raw_len = 0 OR excluded.output_raw_len > jobs_history.output_raw_len) THEN excluded.output_raw_len ELSE jobs_history.output_raw_len END,
            output_encoding = CASE WHEN ?28 != 0 AND (jobs_history.output_raw_len = 0 OR excluded.output_raw_len > jobs_history.output_raw_len) THEN excluded.output_encoding ELSE jobs_history.output_encoding END,
            output_blob = CASE WHEN ?28 != 0 AND (jobs_history.output_raw_len = 0 OR excluded.output_raw_len > jobs_history.output_raw_len) THEN excluded.output_blob ELSE jobs_history.output_blob END",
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
            if r.output.is_some() { 1i64 } else { 0i64 },
        ],
    );

    if r.node_id == "local"
        && let Some(seq) = r.job_id.strip_prefix("job-").and_then(|s| s.parse::<u64>().ok())
    {
        let _ = exec_logged(
            tx,
            "upsert_job_seq",
            "INSERT INTO meta(key, val) VALUES ('job_seq', ?1)
             ON CONFLICT(key) DO UPDATE SET val = CASE WHEN CAST(excluded.val AS INTEGER) > CAST(meta.val AS INTEGER) THEN excluded.val ELSE meta.val END",
            params![seq.to_string()],
        );
    }
}

pub(super) fn exec_append_log(tx: &Connection, r: &PersistedLogRow) {
    let (capped_line, _) =
        sanitize_and_cap_for_storage(&r.line, MAX_LOG_LINE_STORAGE_BYTES, &[]);
    let (enc, blob, raw_len) = encode_text(&capped_line);
    let _ = exec_logged(
        tx,
        "append_log",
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_logged_records_sql_write_errors_instead_of_silently_ignoring() {
        let conn = Connection::open_in_memory().unwrap();
        let before = write_error_count();
        let changed = exec_logged(
            &conn,
            "test_missing_table",
            "INSERT INTO nonexistent_table (id) VALUES (?1)",
            params!["x"],
        );
        assert_eq!(changed, 0);
        assert!(
            write_error_count() > before,
            "SQL 写入报错必须记录错误计数与日志，不得静默丢弃"
        );
    }
}
