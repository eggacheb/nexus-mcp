//! 跨会话全局工具调用游标分页检索与 3 级总代理/子代理归属解析引擎。

use std::collections::{HashMap, HashSet};
use std::path::Path;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, params_from_iter};
use serde::{Deserialize, Serialize};

use crate::log_store::redact_with_secrets;
use crate::sessions::{SessionWebMeta, extract_gemini_chat_hex};
use crate::tool_calls::{ToolCallAttribution, ToolCallRecord, ToolCallSource, ToolCallStatus};

use super::archive_queries::{
    ADJACENT_CLUSTER_WINDOW_MS, MAX_CONVEX_HULL_SPAN_MS, is_subagent_meta, load_all_sessions,
    norm_target_id, parent_ref_matches,
};
use super::codec::{MAX_TOOL_ARGS_STORAGE_BYTES, MAX_TOOL_RESULT_STORAGE_BYTES, decode_text};
use super::schema::{PersistedSessionRow, extract_target_bind_metadata, open_read_connection};

const MAX_KEYWORD_SCAN_ROWS: usize = 25_000;
const GEMINI_APP_PREFIX: &str = concat!("https:", "//gemini.google.com/app/");

#[derive(Debug, Clone, Default)]
pub struct GlobalToolCallsQuery {
    pub sids: Vec<String>,
    pub before_seq: Option<i64>,
    pub tools: Vec<String>,
    pub category: Option<String>,
    pub source: Option<String>,
    pub status: Option<String>,
    pub target_id: Option<String>,
    pub q: Option<String>,
    pub limit: usize,
    pub include_attribution: bool,
    pub secrets: Vec<String>,
    pub live_active_sids: HashSet<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalToolCallCounts {
    pub all: u64,
    pub shell: u64,
    pub write: u64,
    pub read: u64,
    pub upstream: u64,
    pub status_all: u64,
    pub error: u64,
    pub ok: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalToolCallsPage {
    pub calls: Vec<ToolCallRecord>,
    pub has_more: bool,
    pub next_before_seq: Option<i64>,
    pub scanned_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counts: Option<GlobalToolCallCounts>,
}

pub fn category_matches_tool(cat: &str, tool: &str, source: ToolCallSource) -> bool {
    match cat.trim().to_ascii_lowercase().as_str() {
        "" | "all" => true,
        "shell" => matches!(tool, "bash" | "job_start" | "job_output" | "job_kill"),
        "write" => matches!(tool, "write" | "edit" | "file_transfer"),
        "read" => matches!(tool, "read" | "glob" | "grep" | "target_bind"),
        "upstream" => source == ToolCallSource::Upstream || tool.contains("__"),
        _ => true,
    }
}

pub fn query_global_tool_calls(db_path: &Path, params: &GlobalToolCallsQuery) -> GlobalToolCallsPage {
    let Ok(conn) = open_read_connection(db_path) else { return GlobalToolCallsPage::default() };

    let cap = if params.limit == 0 { 80 } else { params.limit.clamp(1, 5_000) };
    let needle = params.q.as_deref().map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());

    let mut clauses: Vec<String> = Vec::new();
    let mut bind_vals: Vec<SqlValue> = Vec::new();

    if !params.sids.is_empty() {
        let clean_sids: Vec<String> = params.sids.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        if !clean_sids.is_empty() {
            let has_short = clean_sids.iter().any(|s| s.len() == 8 && !s.contains('-'));
            let ph = std::iter::repeat_n("?", clean_sids.len()).collect::<Vec<_>>().join(",");
            if has_short {
                clauses.push(format!("(session_id IN ({ph}) OR sid IN ({ph}))"));
                for s in &clean_sids { bind_vals.push(SqlValue::Text(s.clone())); }
                for s in &clean_sids { bind_vals.push(SqlValue::Text(s.clone())); }
            } else {
                clauses.push(format!("session_id IN ({ph})"));
                for s in clean_sids { bind_vals.push(SqlValue::Text(s)); }
            }
        }
    }

    if let Some(bseq) = params.before_seq {
        clauses.push("seq < ?".to_string());
        bind_vals.push(SqlValue::Integer(bseq));
    }

    let clean_tools: Vec<String> = params.tools.iter().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
    if !clean_tools.is_empty() {
        let ph = std::iter::repeat_n("?", clean_tools.len()).collect::<Vec<_>>().join(",");
        clauses.push(format!("tool IN ({ph})"));
        for t in clean_tools { bind_vals.push(SqlValue::Text(t)); }
    }

    if let Some(ref cat) = params.category {
        match cat.trim().to_ascii_lowercase().as_str() {
            "shell" => clauses.push("tool IN ('bash', 'job_start', 'job_output', 'job_kill')".into()),
            "write" => clauses.push("tool IN ('write', 'edit', 'file_transfer')".into()),
            "read" => clauses.push("tool IN ('read', 'glob', 'grep', 'target_bind')".into()),
            "upstream" => clauses.push("(tool LIKE '%__%' OR source = 'upstream')".into()),
            _ => {}
        }
    }

    if let Some(src) = params.source.as_deref().map(str::trim).filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all")) {
        clauses.push("source = ?".to_string());
        bind_vals.push(SqlValue::Text(src.to_ascii_lowercase()));
    }

    if let Some(st) = params.status.as_deref().map(str::trim).filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all")) {
        clauses.push("status = ?".to_string());
        bind_vals.push(SqlValue::Text(st.to_ascii_lowercase()));
    }

    if let Some(tid) = params.target_id.as_deref().map(str::trim).filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all")) {
        if tid == "__default__" {
            clauses.push("(target_id IS NULL OR target_id = '')".to_string());
        } else {
            clauses.push("target_id = ?".to_string());
            bind_vals.push(SqlValue::Text(tid.to_string()));
        }
    }

    let session_text_lookup = if needle.is_some() {
        load_session_titles_for_search(&conn, &params.secrets)
    } else {
        HashMap::new()
    };

    let sql_limit = if needle.is_some() { MAX_KEYWORD_SCAN_ROWS } else { cap + 1 };
    let where_sql = if clauses.is_empty() { String::new() } else { format!("WHERE {}", clauses.join(" AND ")) };
    let order_sql = if !params.sids.is_empty() && !params.include_attribution && params.before_seq.is_none() {
        "ORDER BY started_at DESC, seq DESC"
    } else {
        "ORDER BY seq DESC"
    };
    let sql = format!(
        "SELECT id, seq, session_id, sid, tool, source, upstream_id, target_id, status,
                started_at, ended_at, duration_ms, args_encoding, args_blob, args_truncated,
                result_encoding, result_blob, result_truncated, is_error
         FROM tool_calls {where_sql} {order_sql} LIMIT ?"
    );
    bind_vals.push(SqlValue::Integer(sql_limit as i64));

    let Ok(mut stmt) = conn.prepare(&sql) else { return GlobalToolCallsPage::default() };
    let Ok(rows) = stmt.query_map(params_from_iter(bind_vals), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?.max(0) as u64,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, Option<String>>(7)?,
            r.get::<_, String>(8)?,
            r.get::<_, i64>(9)?.max(0) as u64,
            r.get::<_, Option<i64>>(10)?.map(|v| v.max(0) as u64),
            r.get::<_, Option<i64>>(11)?.map(|v| v.max(0) as u64),
            r.get::<_, i64>(12)?,
            r.get::<_, Vec<u8>>(13)?,
            r.get::<_, i64>(14)? != 0,
            r.get::<_, Option<i64>>(15)?,
            r.get::<_, Option<Vec<u8>>>(16)?,
            r.get::<_, i64>(17)? != 0,
            r.get::<_, i64>(18)? != 0,
        ))
    }) else {
        return GlobalToolCallsPage::default();
    };

    let mut calls: Vec<ToolCallRecord> = Vec::with_capacity(cap.min(256) + 1);
    let mut scanned_count = 0usize;
    let mut last_scanned_seq: Option<i64> = None;

    for row in rows.flatten() {
        scanned_count += 1;
        let (
            id, seq, session_id, short_sid, tool, src_s, upstream_id, target_id, st_s,
            started_at, ended_at, duration_ms, args_enc, args_blob, args_trunc,
            res_enc, res_blob, res_trunc, is_err,
        ) = row;
        last_scanned_seq = Some(seq as i64);

        let raw_args = decode_text(args_enc, &args_blob, MAX_TOOL_ARGS_STORAGE_BYTES);
        let safe_args = redact_with_secrets(&raw_args, &params.secrets);
        let safe_res = match (res_enc, res_blob) {
            (Some(enc), Some(blob)) => {
                let txt = decode_text(enc, &blob, MAX_TOOL_RESULT_STORAGE_BYTES);
                Some(redact_with_secrets(&txt, &params.secrets))
            }
            _ => None,
        };
        let safe_target_id = target_id
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .map(|t| redact_with_secrets(&t, &params.secrets));

        if let Some(ref n) = needle {
            let sess_hit = session_text_lookup.get(&session_id).is_some_and(|(role, title)| {
                role.as_ref().is_some_and(|r| r.contains(n)) || title.as_ref().is_some_and(|t| t.contains(n))
            });
            let hit = sess_hit
                || tool.to_lowercase().contains(n)
                || id.to_lowercase().contains(n)
                || session_id.to_lowercase().contains(n)
                || short_sid.to_lowercase().contains(n)
                || safe_target_id.as_ref().is_some_and(|t| t.to_lowercase().contains(n))
                || safe_args.to_lowercase().contains(n)
                || safe_res.as_ref().is_some_and(|p| p.to_lowercase().contains(n));
            if !hit {
                continue;
            }
        }

        calls.push(ToolCallRecord {
            id,
            seq: Some(seq),
            session_id,
            sid: short_sid,
            tool,
            source: if src_s == "upstream" { ToolCallSource::Upstream } else { ToolCallSource::Builtin },
            upstream_id,
            target_id: safe_target_id,
            status: ToolCallStatus::parse_str(&st_s).unwrap_or(ToolCallStatus::Ok),
            started_at,
            ended_at,
            duration_ms,
            args: safe_args,
            args_truncated: args_trunc.then_some(true),
            result_preview: safe_res,
            result_truncated: res_trunc.then_some(true),
            is_error: Some(is_err),
            attribution: None,
        });

        if calls.len() > cap {
            break;
        }
    }

    let hit_scan_ceiling = needle.is_some() && scanned_count >= MAX_KEYWORD_SCAN_ROWS && calls.len() <= cap;
    let has_more = calls.len() > cap || hit_scan_ceiling;
    if calls.len() > cap {
        calls.truncate(cap);
    }
    let tail_call_seq = calls.last().and_then(|c| c.seq).map(|s| s as i64);
    let next_before_seq = if !has_more {
        None
    } else if hit_scan_ceiling {
        match (tail_call_seq, last_scanned_seq) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    } else {
        tail_call_seq
    };

    if params.include_attribution && !calls.is_empty() {
        resolve_attributions_on_conn(&conn, &mut calls, &params.secrets, &params.live_active_sids);
    }

    let counts = if params.before_seq.is_none() && params.sids.is_empty() && needle.is_none() {
        query_tool_call_counts(&conn, params)
    } else {
        None
    };

    GlobalToolCallsPage { calls, has_more, next_before_seq, scanned_count, counts }
}

fn query_tool_call_counts(
    conn: &Connection,
    params: &GlobalToolCallsQuery,
) -> Option<GlobalToolCallCounts> {
    let mut base_clauses: Vec<String> = Vec::new();
    let mut base_vals: Vec<SqlValue> = Vec::new();

    let clean_tools: Vec<String> = params
        .tools
        .iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    if !clean_tools.is_empty() {
        let ph = std::iter::repeat_n("?", clean_tools.len())
            .collect::<Vec<_>>()
            .join(",");
        base_clauses.push(format!("tool IN ({ph})"));
        for t in clean_tools {
            base_vals.push(SqlValue::Text(t));
        }
    }

    if let Some(src) = params
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
    {
        base_clauses.push("source = ?".to_string());
        base_vals.push(SqlValue::Text(src.to_ascii_lowercase()));
    }

    if let Some(tid) = params
        .target_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
    {
        if tid == "__default__" {
            base_clauses.push("(target_id IS NULL OR target_id = '')".to_string());
        } else {
            base_clauses.push("target_id = ?".to_string());
            base_vals.push(SqlValue::Text(tid.to_string()));
        }
    }

    // 1. 分类计数（受当前状态与工作区筛选约束）
    let mut cat_clauses = base_clauses.clone();
    let mut cat_vals = base_vals.clone();
    if let Some(st) = params
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
    {
        cat_clauses.push("status = ?".to_string());
        cat_vals.push(SqlValue::Text(st.to_ascii_lowercase()));
    }
    let cat_where = if cat_clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", cat_clauses.join(" AND "))
    };
    let cat_sql = format!(
        "SELECT COUNT(*),
                COALESCE(SUM(CASE WHEN tool IN ('bash', 'job_start', 'job_output', 'job_kill') THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN tool IN ('write', 'edit', 'file_transfer') THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN tool IN ('read', 'glob', 'grep', 'target_bind') THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN (tool LIKE '%__%' OR source = 'upstream') THEN 1 ELSE 0 END), 0)
         FROM tool_calls {cat_where}"
    );
    let (all, shell, write, read, upstream) = conn
        .query_row(&cat_sql, params_from_iter(cat_vals), |r| {
            Ok((
                r.get::<_, i64>(0)?.max(0) as u64,
                r.get::<_, i64>(1)?.max(0) as u64,
                r.get::<_, i64>(2)?.max(0) as u64,
                r.get::<_, i64>(3)?.max(0) as u64,
                r.get::<_, i64>(4)?.max(0) as u64,
            ))
        })
        .ok()?;

    // 2. 状态计数（受当前分类与工作区筛选约束）
    let mut st_clauses = base_clauses;
    if let Some(ref cat) = params.category {
        match cat.trim().to_ascii_lowercase().as_str() {
            "shell" => st_clauses.push("tool IN ('bash', 'job_start', 'job_output', 'job_kill')".into()),
            "write" => st_clauses.push("tool IN ('write', 'edit', 'file_transfer')".into()),
            "read" => st_clauses.push("tool IN ('read', 'glob', 'grep', 'target_bind')".into()),
            "upstream" => st_clauses.push("(tool LIKE '%__%' OR source = 'upstream')".into()),
            _ => {}
        }
    }
    let st_where = if st_clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", st_clauses.join(" AND "))
    };
    let st_sql = format!(
        "SELECT COUNT(*),
                COALESCE(SUM(CASE WHEN status = 'error' OR is_error != 0 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN status = 'ok' AND is_error = 0 THEN 1 ELSE 0 END), 0)
         FROM tool_calls {st_where}"
    );
    let (status_all, error, ok) = conn
        .query_row(&st_sql, params_from_iter(base_vals), |r| {
            Ok((
                r.get::<_, i64>(0)?.max(0) as u64,
                r.get::<_, i64>(1)?.max(0) as u64,
                r.get::<_, i64>(2)?.max(0) as u64,
            ))
        })
        .ok()?;

    Some(GlobalToolCallCounts {
        all,
        shell,
        write,
        read,
        upstream,
        status_all,
        error,
        ok,
    })
}

pub fn attach_attributions_for_records(
    db_path: &Path,
    records: &mut [ToolCallRecord],
    secrets: &[String],
    live_active_sids: &HashSet<String>,
) {
    if !records.is_empty() && let Ok(conn) = open_read_connection(db_path) {
        resolve_attributions_on_conn(&conn, records, secrets, live_active_sids);
    }
}

fn load_session_titles_for_search(
    conn: &Connection,
    secrets: &[String],
) -> HashMap<String, (Option<String>, Option<String>)> {
    let mut map = HashMap::new();
    let redact_lower = |opt: Option<String>| -> Option<String> {
        opt.map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(|s| redact_with_secrets(&s, secrets).to_lowercase())
    };
    if let Ok(mut stmt) = conn.prepare("SELECT session_id, agent_role, web_title FROM sessions")
        && let Ok(rows) = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?))
        })
    {
        for (sid, role, title) in rows.flatten() {
            map.insert(sid, (redact_lower(role), redact_lower(title)));
        }
    }
    map
}

fn synthesize_url_if_missing(meta: &SessionWebMeta, is_sub: bool) -> Option<String> {
    if let Some(ref u) = meta.web_url {
        return Some(u.clone());
    }
    if !is_sub && let Some(ref cid) = meta.web_chat_id && let Some(hex) = extract_gemini_chat_hex(cid) {
        return Some(format!("{GEMINI_APP_PREFIX}{hex}"));
    }
    None
}

fn has_web_metadata(meta: &SessionWebMeta) -> bool {
    meta.web_url.is_some() || meta.web_chat_id.is_some() || meta.web_title.is_some()
}

/// 3 级总代理/子代理归属解析链：① `sessions` 表 -> ② `target_bind` `args_blob` -> ③ 父会话/同目标凸包时间窗总代理回溯。
fn resolve_attributions_on_conn(
    conn: &Connection,
    calls: &mut [ToolCallRecord],
    secrets: &[String],
    live_active_sids: &HashSet<String>,
) {
    let all_sessions = load_all_sessions(conn);
    let sess_by_id: HashMap<&str, &PersistedSessionRow> =
        all_sessions.iter().map(|r| (r.session_id.as_str(), r)).collect();
    let mains: Vec<&PersistedSessionRow> = all_sessions
        .iter()
        .filter(|r| !is_subagent_meta(&r.meta) && (r.tool_call_count > 0 || has_web_metadata(&r.meta)))
        .collect();

    let find_parent_row = |pid: &str, self_sid: &str| -> Option<&PersistedSessionRow> {
        if let Some(prow) = sess_by_id.get(pid).copied() && prow.session_id != self_sid {
            return Some(prow);
        }
        if pid.chars().count() < 8 {
            return None;
        }
        all_sessions
            .iter()
            .filter(|r| r.session_id != self_sid && parent_ref_matches(pid, &r.session_id))
            .max_by_key(|r| (!is_subagent_meta(&r.meta), r.last_seen))
    };

    let mut cache: HashMap<String, ToolCallAttribution> = HashMap::new();

    for call in calls.iter_mut() {
        let sid = call.session_id.as_str();
        if sid.is_empty() || sid == "stdio" {
            call.attribution = Some(ToolCallAttribution {
                session_status: "stdio".to_string(),
                is_subagent: false,
                ..Default::default()
            });
            continue;
        }
        if let Some(cached) = cache.get(sid) {
            call.attribution = Some(cached.clone());
            continue;
        }

        let (status_str, eff_target, meta, sub_created_at) = if let Some(srow) = sess_by_id.get(sid) {
            let st = if srow.status != "archived" && live_active_sids.contains(sid) {
                "active".to_string()
            } else {
                srow.status.clone()
            };
            let need_bind_fallback =
                srow.meta.agent_role.is_none() && srow.meta.web_title.is_none() && srow.meta.web_chat_id.is_none();
            if need_bind_fallback {
                let (btid, bmeta) = extract_target_bind_metadata(conn, sid);
                let merged_meta = SessionWebMeta {
                    web_provider: srow.meta.web_provider.clone().or(bmeta.web_provider),
                    web_chat_id: srow.meta.web_chat_id.clone().or(bmeta.web_chat_id),
                    web_url: srow.meta.web_url.clone().or(bmeta.web_url),
                    web_title: srow.meta.web_title.clone().or(bmeta.web_title),
                    web_title_auto: srow.meta.web_title_auto.or(bmeta.web_title_auto),
                    agent_role: srow.meta.agent_role.clone().or(bmeta.agent_role),
                    is_subagent: srow.meta.is_subagent.or(bmeta.is_subagent),
                    parent_session_id: srow.meta.parent_session_id.clone().or(bmeta.parent_session_id),
                };
                (st, srow.target_id.clone().or(btid), merged_meta, Some(srow.created_at))
            } else {
                (st, srow.target_id.clone(), srow.meta.clone(), Some(srow.created_at))
            }
        } else {
            let (btid, bmeta) = extract_target_bind_metadata(conn, sid);
            ("archived".to_string(), call.target_id.clone().or(btid), bmeta, None)
        };

        let is_sub = is_subagent_meta(&meta);
        let redact_opt = |opt: Option<String>| -> Option<String> { opt.map(|s| redact_with_secrets(&s, secrets)) };

        let attr = if !is_sub {
            let web_url = synthesize_url_if_missing(&meta, false);
            ToolCallAttribution {
                session_status: status_str,
                is_subagent: false,
                agent_role: redact_opt(meta.agent_role),
                parent_session_id: None,
                orchestrator_sid: redact_opt(Some(sid.to_string())),
                orchestrator_title: redact_opt(meta.web_title),
                web_chat_id: redact_opt(meta.web_chat_id),
                web_url: redact_opt(web_url),
            }
        } else {
            let mut orch_row: Option<&PersistedSessionRow> = None;
            let mut cur_pid = meta.parent_session_id.as_deref();
            let mut cur_self = sid;
            for _ in 0..4 {
                let Some(pid) = cur_pid else { break };
                if let Some(prow) = find_parent_row(pid, cur_self) {
                    orch_row = Some(prow);
                    if !is_subagent_meta(&prow.meta) {
                        break;
                    }
                    cur_self = prow.session_id.as_str();
                    cur_pid = prow.meta.parent_session_id.as_deref();
                } else {
                    break;
                }
            }

            if orch_row.is_none() {
                let dispatch_ts = sub_created_at.filter(|&t| t > 0).unwrap_or(call.started_at);
                let search_tid = norm_target_id(eff_target.as_deref())
                    .or_else(|| norm_target_id(call.target_id.as_deref()));
                let is_sub_arch = status_str == "archived";
                let mut best: Option<(bool, bool, u64, &PersistedSessionRow)> = None;

                for cand in &mains {
                    if norm_target_id(cand.target_id.as_deref()) != search_tid {
                        continue;
                    }
                    let c_start = cand.created_at;
                    let c_end = cand.last_seen.max(cand.created_at);
                    let span = c_end.saturating_sub(c_start);
                    let in_bounded_hull =
                        span <= MAX_CONVEX_HULL_SPAN_MS && dispatch_ts >= c_start && dispatch_ts <= c_end;
                    let near_endpoint = dispatch_ts.abs_diff(c_start) <= ADJACENT_CLUSTER_WINDOW_MS
                        || dispatch_ts.abs_diff(c_end) <= ADJACENT_CLUSTER_WINDOW_MS;
                    if !(in_bounded_hull || near_endpoint) {
                        continue;
                    }
                    let same_arch = (cand.status == "archived") == is_sub_arch;
                    let dist = dispatch_ts.abs_diff(c_end).min(dispatch_ts.abs_diff(c_start));
                    let rank = (!same_arch, !in_bounded_hull, dist);
                    if best.as_ref().is_none_or(|&(ba, bh, bd, _)| rank < (ba, bh, bd)) {
                        best = Some((!same_arch, !in_bounded_hull, dist, *cand));
                    }
                }
                orch_row = best.map(|(_, _, _, r)| r);
            }

            let (orch_sid, orch_title, orch_chat_id, orch_url) = if let Some(orch) = orch_row {
                let url = synthesize_url_if_missing(&orch.meta, false);
                (
                    Some(orch.session_id.clone()),
                    orch.meta.web_title.clone(),
                    orch.meta.web_chat_id.clone(),
                    url,
                )
            } else if let Some(ref pid) = meta.parent_session_id {
                let (_, pmeta) = extract_target_bind_metadata(conn, pid);
                let url = synthesize_url_if_missing(&pmeta, false);
                (Some(pid.clone()), pmeta.web_title, pmeta.web_chat_id, url)
            } else {
                (None, None, None, None)
            };

            ToolCallAttribution {
                session_status: status_str,
                is_subagent: true,
                agent_role: redact_opt(meta.agent_role),
                parent_session_id: redact_opt(meta.parent_session_id),
                orchestrator_sid: redact_opt(orch_sid),
                orchestrator_title: redact_opt(orch_title),
                web_chat_id: redact_opt(meta.web_chat_id.or(orch_chat_id)),
                web_url: redact_opt(meta.web_url.or(orch_url)),
            }
        };

        cache.insert(sid.to_string(), attr.clone());
        call.attribution = Some(attr);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;
    use crate::history_db::{
        GlobalToolCallsQuery, HistoryDb, HistorySessionQuery, HistorySessionStateFilter,
        PersistedSessionRow, PersistedToolCallRow,
    };
    use crate::oauth::now_ms;
    use crate::sessions::SessionWebMeta;
    use crate::tool_calls::{ToolCallSource, ToolCallStatus};

    #[test]
    fn cluster_closure_default_target_non_inversion_and_convex_hull_attribution() {
        let dir = std::env::temp_dir().join(format!("nexus-w304-{}-{}", std::process::id(), now_ms()));
        let (db, _) = HistoryDb::open(&dir, 7).unwrap();
        let t0 = now_ms();

        // 跨天长跨度主会话（12h，不覆盖中间远离端点的子代理）与最近主会话 + 空连接池主会话（0 调用无元数据）
        let mk_sess = |sid: &str, c: u64, l: u64, tc: u64, tid: Option<&str>, meta: SessionWebMeta| {
            db.upsert_session(PersistedSessionRow {
                session_id: sid.into(), created_at: c, last_seen: l, status: "archived".into(),
                resumable: false, tool_call_count: tc, target_id: tid.map(String::from),
                client_name: Some("  ".into()), meta, archived_at: Some(l), pinned: false,
            });
        };
        mk_sess("crossday-main", t0 - 12 * 3_600_000, t0, 5, None, SessionWebMeta {
            web_title: Some("跨天旧主控".into()), ..Default::default()
        });
        mk_sess("near-main-a1b2c3d4", t0 - 6 * 3_600_000, t0 - 6 * 3_600_000 + 60_000, 3, None, SessionWebMeta {
            web_title: Some("真实派发主控 SECRET_TOK".into()), ..Default::default()
        });
        mk_sess("empty-pool-main", t0 - 6 * 3_600_000 + 5_000, t0 - 6 * 3_600_000 + 10_000, 0, None, SessionWebMeta::default());
        mk_sess("unparented-sub", t0 - 6 * 3_600_000 + 8_000, t0 - 6 * 3_600_000 + 30_000, 1, Some("   "), SessionWebMeta {
            is_subagent: Some(true), agent_role: Some("默认根子代理".into()), ..Default::default()
        });
        mk_sess("shortpid-sub", t0 - 50_000, t0 - 40_000, 1, None, SessionWebMeta {
            is_subagent: Some(true), agent_role: Some("短前缀子代理".into()),
            parent_session_id: Some("near-mai".into()), ..Default::default()
        });
        db.upsert_tool_call(PersistedToolCallRow {
            id: "tc-w304-1".into(), seq: 1, session_id: "unparented-sub".into(), sid: "unparent".into(),
            tool: "read".into(), source: ToolCallSource::Builtin, upstream_id: None, target_id: None,
            status: ToolCallStatus::Ok, started_at: t0 - 6 * 3_600_000 + 9_000, ended_at: None,
            duration_ms: Some(5), args: "{}".into(), args_truncated: false, result_preview: None,
            result_truncated: false, is_error: false,
        });
        db.flush_sync(Duration::from_secs(1));

        // 1) map_session_row 空白字符串归一为 None
        let sub_row = db.get_session_by_id("unparented-sub").unwrap();
        assert_eq!(sub_row.target_id, None);
        assert_eq!(sub_row.client_name, None);

        // 2) __default__ 目标过滤 + 短 pid 闭合 + 单点归属不拉入 crossday-main + counts.total >= sessions.len()
        let hist = db.query_history_sessions(&HistorySessionQuery {
            q: Some("短前缀子代理".into()),
            target_id: Some("__default__".into()),
            state: HistorySessionStateFilter::Archived,
            ..Default::default()
        });
        assert!(hist.counts.total >= hist.sessions.len());
        let sids: Vec<&str> = hist.sessions.iter().map(|s| s.row.session_id.as_str()).collect();
        assert!(sids.contains(&"near-main-a1b2c3d4") && sids.contains(&"shortpid-sub"));
        assert!(!sids.contains(&"crossday-main"), "无父子代理不得串连跨天主会话");

        // 3) 3 级归属排除 0 调用空主会话 + 6h 凸包护栏排除 12h 跨天主会话 + 秘密脱敏防盲注
        let secret_probe = db.query_global_tool_calls(&GlobalToolCallsQuery {
            q: Some("secret_tok".into()),
            secrets: vec!["SECRET_TOK".into()],
            ..Default::default()
        });
        assert!(secret_probe.calls.is_empty(), "脱敏前标题中的密钥不得被 q 盲注命中");

        let page = db.query_global_tool_calls(&GlobalToolCallsQuery {
            target_id: Some("__default__".into()),
            include_attribution: true,
            secrets: vec!["SECRET_TOK".into()],
            ..Default::default()
        });
        assert_eq!(page.calls.len(), 1);
        let attr = page.calls[0].attribution.as_ref().unwrap();
        assert_eq!(attr.orchestrator_sid.as_deref(), Some("near-main-a1b2c3d4"));
        assert!(!attr.orchestrator_title.as_deref().unwrap_or("").contains("SECRET_TOK"));

        db.shutdown_flush(Duration::from_secs(1));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
