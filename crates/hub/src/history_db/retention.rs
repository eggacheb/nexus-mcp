//! `history.db` 细粒度生命周期保留期清理、全表会话簇双向保护传播、空闲簇自动归档与分类清空维护引擎。

use std::collections::{HashMap, HashSet};

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, params, params_from_iter};

use crate::sessions::RECENT_ACTIVE_MS;

use super::archive_queries::ADJACENT_CLUSTER_WINDOW_MS;
use super::schema::{ClearCategory, PruneReport};

const SQLITE_IN_CHUNK: usize = 450;

#[derive(Debug, Clone)]
struct SessionNode {
    session_id: String,
    short_sid: String,
    created_at: u64,
    last_seen: u64,
    status: String,
    resumable: bool,
    pinned: bool,
    archived_at: Option<u64>,
    target_id: Option<String>,
    web_chat_id: Option<String>,
    web_url: Option<String>,
    is_subagent: bool,
    parent_session_id: Option<String>,
}

fn clean_opt(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// 加载全表会话拓扑节点（不过滤 `status = 'archived'`，保留已归档父/兄弟桥接点以确保跨态簇闭合不断链）。
fn load_all_session_nodes(conn: &Connection) -> Vec<SessionNode> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT session_id, created_at, last_seen, status, resumable, pinned, archived_at,
                target_id, web_chat_id, web_url, agent_role, is_subagent, parent_session_id
         FROM sessions",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |r| {
        let session_id: String = r.get(0)?;
        let short_sid: String = session_id.chars().take(8).collect();
        let agent_role = clean_opt(r.get(10)?);
        let raw_sub = r.get::<_, Option<i64>>(11)?.unwrap_or(0) != 0;
        let parent_session_id = clean_opt(r.get(12)?);
        Ok(SessionNode {
            session_id,
            short_sid,
            created_at: r.get::<_, i64>(1)?.max(0) as u64,
            last_seen: r.get::<_, i64>(2)?.max(0) as u64,
            status: r.get(3)?,
            resumable: r.get::<_, i64>(4)? != 0,
            pinned: r.get::<_, i64>(5)? != 0,
            archived_at: r.get::<_, Option<i64>>(6)?.map(|v| v.max(0) as u64),
            target_id: clean_opt(r.get(7)?),
            web_chat_id: clean_opt(r.get(8)?),
            web_url: clean_opt(r.get(9)?),
            is_subagent: raw_sub || agent_role.is_some() || parent_session_id.is_some(),
            parent_session_id,
        })
    }) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

/// 收集当前仍在运行中的后台任务（`jobs_history`）与工具调用（`tool_calls`）关联会话 ID。
fn collect_running_session_ids(conn: &Connection) -> HashSet<String> {
    let mut running = HashSet::new();
    for sql in [
        "SELECT DISTINCT session_id FROM jobs_history
         WHERE status = 'running' AND session_id IS NOT NULL AND session_id != ''",
        "SELECT DISTINCT session_id FROM tool_calls
         WHERE status = 'running' AND session_id != '' AND session_id != 'stdio'",
    ] {
        if let Ok(mut stmt) = conn.prepare(sql)
            && let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0))
        {
            for sid in rows.flatten() {
                let t = sid.trim();
                if !t.is_empty() {
                    running.insert(t.to_string());
                }
            }
        }
    }
    running
}

fn windows_overlap_within(a: &SessionNode, b: &SessionNode, margin_ms: u64) -> bool {
    let a_start = a.created_at.min(a.last_seen);
    let a_end = a.last_seen.max(a.created_at);
    let b_start = b.created_at.min(b.last_seen);
    let b_end = b.last_seen.max(b.created_at);
    a_start <= b_end.saturating_add(margin_ms) && b_start <= a_end.saturating_add(margin_ms)
}

/// 全表会话簇双向保护传播：
/// 支持完整/8 位短 `parent_session_id` 父子链、`web_chat_id`、`web_url` 及同归档态同 `target_id` `±30min` 无显式父 ID 子代理时间窗闭合。
fn propagate_cluster_protection(
    nodes: &[SessionNode],
    mut protected: HashSet<String>,
) -> HashSet<String> {
    if nodes.is_empty() || protected.is_empty() {
        return protected;
    }

    let mut short_map: HashMap<&str, Vec<&str>> = HashMap::new();
    for n in nodes {
        short_map
            .entry(n.short_sid.as_str())
            .or_default()
            .push(n.session_id.as_str());
    }

    let seed_shorts: Vec<String> = protected.iter().filter(|s| s.chars().count() == 8).cloned().collect();
    for sh in seed_shorts {
        for &f in short_map.get(sh.as_str()).into_iter().flatten() {
            protected.insert(f.to_string());
        }
    }

    loop {
        let mut changed = false;

        // 1) 子 -> 父上溯传播（兼容外部未落盘父 ID 与 8 位短 parent_session_id）
        for n in nodes {
            if !protected.contains(&n.session_id) {
                continue;
            }
            if let Some(ref pid) = n.parent_session_id {
                changed |= protected.insert(pid.clone());
                if pid.chars().count() == 8 {
                    for &f in short_map.get(pid.as_str()).into_iter().flatten() {
                        changed |= protected.insert(f.to_string());
                    }
                }
            }
        }

        let protected_shorts: HashSet<String> =
            protected.iter().map(|s| s.chars().take(8).collect()).collect();
        let mut protected_chats: HashSet<&str> = HashSet::new();
        let mut protected_urls: HashSet<&str> = HashSet::new();
        let mut protected_indices: Vec<usize> = Vec::new();
        for (idx, n) in nodes.iter().enumerate() {
            if protected.contains(&n.session_id) {
                protected_indices.push(idx);
                if let Some(ref cid) = n.web_chat_id {
                    protected_chats.insert(cid.as_str());
                }
                if let Some(ref url) = n.web_url {
                    protected_urls.insert(url.as_str());
                }
            }
        }

        // 2) 父 -> 子、同 web_chat_id、同 web_url 及同归档态同 target_id ±30min 无父子代理双向闭合
        for cand in nodes {
            if protected.contains(&cand.session_id) {
                continue;
            }
            let parent_hit = cand.parent_session_id.as_deref().is_some_and(|pid| {
                protected.contains(pid) || (pid.chars().count() == 8 && protected_shorts.contains(pid))
            });
            let chat_hit = cand.web_chat_id.as_deref().is_some_and(|c| protected_chats.contains(c));
            let url_hit = cand.web_url.as_deref().is_some_and(|u| protected_urls.contains(u));
            let adjacent_hit = !parent_hit
                && !chat_hit
                && !url_hit
                && protected_indices.iter().any(|&p_idx| {
                    let p = &nodes[p_idx];
                    let same_archive = (cand.status == "archived") == (p.status == "archived");
                    let unparented_pair =
                        (cand.is_subagent && cand.parent_session_id.is_none() && !p.is_subagent)
                            || (p.is_subagent && p.parent_session_id.is_none() && !cand.is_subagent);
                    same_archive
                        && unparented_pair
                        && cand.target_id == p.target_id
                        && windows_overlap_within(cand, p, ADJACENT_CLUSTER_WINDOW_MS)
                });
            if (parent_hit || chat_hit || url_hit || adjacent_hit)
                && protected.insert(cand.session_id.clone())
            {
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    protected
}

fn normalize_seed_set(raw: &HashSet<String>) -> HashSet<String> {
    raw.iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn delete_by_ids_chunked(conn: &Connection, table: &str, pk_col: &str, ids: &[String]) -> usize {
    if ids.is_empty() {
        return 0;
    }
    let mut deleted = 0usize;
    for chunk in ids.chunks(SQLITE_IN_CHUNK) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!("DELETE FROM {table} WHERE {pk_col} IN ({placeholders})");
        let bind_vals = chunk.iter().map(|s| SqlValue::Text(s.clone()));
        deleted += conn
            .execute(&sql, params_from_iter(bind_vals))
            .unwrap_or(0);
    }
    deleted
}

/// 细粒度过期清理：
/// - `service_logs` 严格按 `log_cutoff_ms` 淘汰；
/// - `sessions` / `tool_calls` / `jobs_history` 在 `history_cutoff_ms` 为 `Some(cutoff)` 时按保留期淘汰，
///   全簇级联豁免 `pinned != 0`、`status == 'active'`、`active_session_ids`、有 `running` 任务/调用或尚未过期的会话簇及其子代理数据。
pub fn prune_expired(
    conn: &Connection,
    history_cutoff_ms: Option<u64>,
    log_cutoff_ms: u64,
    active_session_ids: &HashSet<String>,
) -> PruneReport {
    let mut rep = PruneReport::default();

    let log_cutoff_i64 = log_cutoff_ms as i64;
    rep.deleted_logs += conn
        .execute(
            "DELETE FROM service_logs WHERE ts_ms < ?1",
            params![log_cutoff_i64],
        )
        .unwrap_or(0);
    rep.deleted_logs += conn
        .execute(
            "DELETE FROM service_logs WHERE seq NOT IN (
                SELECT seq FROM service_logs ORDER BY seq DESC LIMIT 100000
             )",
            [],
        )
        .unwrap_or(0);

    if let Some(cutoff) = history_cutoff_ms {
        let cutoff_i64 = cutoff as i64;
        let nodes = load_all_session_nodes(conn);
        let mut seeds = normalize_seed_set(active_session_ids);
        seeds.extend(collect_running_session_ids(conn));

        for n in &nodes {
            if n.status == "active"
                || n.pinned
                || n.last_seen >= cutoff
                || n.archived_at.unwrap_or(n.last_seen) >= cutoff
            {
                seeds.insert(n.session_id.clone());
            }
        }

        // 1) 簇级保护传播后，分块批量删除整簇均已过期且无置顶/无活跃的会话
        let protected = propagate_cluster_protection(&nodes, seeds);
        let expired_sids: Vec<String> = nodes
            .iter()
            .filter(|n| !protected.contains(&n.session_id))
            .map(|n| n.session_id.clone())
            .collect();
        rep.deleted_sessions +=
            delete_by_ids_chunked(conn, "sessions", "session_id", &expired_sids);

        // 2) 仅清理无存活/受保护会话关联的过期 tool_calls
        let mut orphan_expired_tc_ids = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT tc.id, tc.session_id
             FROM tool_calls tc
             LEFT JOIN sessions s ON s.session_id = tc.session_id
             WHERE tc.status != 'running'
               AND tc.started_at < ?1
               AND s.session_id IS NULL",
        ) && let Ok(rows) = stmt.query_map(params![cutoff_i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        }) {
            for (tc_id, tc_sid) in rows.flatten() {
                if !protected.contains(tc_sid.trim()) {
                    orphan_expired_tc_ids.push(tc_id);
                }
            }
        }
        rep.deleted_tool_calls +=
            delete_by_ids_chunked(conn, "tool_calls", "id", &orphan_expired_tc_ids);

        // 3) 仅清理非 running 且关联会话不在受保护簇内的过期 jobs_history
        let mut expired_job_keys = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT j.job_key, j.session_id, s.session_id
             FROM jobs_history j
             LEFT JOIN sessions s ON s.session_id = j.session_id
             WHERE j.status != 'running'
               AND COALESCE(j.updated_at_ms, j.started_at_ms) < ?1",
        ) && let Ok(rows) = stmt.query_map(params![cutoff_i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        }) {
            for (jkey, jsid_opt, joined_sid) in rows.flatten() {
                let is_protected = joined_sid.is_some()
                    || jsid_opt
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .is_some_and(|s| protected.contains(s));
                if !is_protected {
                    expired_job_keys.push(jkey);
                }
            }
        }
        rep.deleted_jobs +=
            delete_by_ids_chunked(conn, "jobs_history", "job_key", &expired_job_keys);
    }

    rep
}

/// 空闲会话簇自动归档：
/// 全表加载会话簇（保留已归档桥接节点），当整簇均无活跃连接、无 running 任务/调用、无任何置顶成员且未归档成员均超时时，
/// 整簇原子更新为 `status = 'archived'`（保留原始 `last_seen`），返回本次新归档的 `session_id` 列表。
pub fn auto_archive_idle_sessions(
    conn: &Connection,
    idle_cutoff_ms: u64,
    now_ms: u64,
    initial_protected_sids: &HashSet<String>,
) -> Vec<String> {
    let nodes = load_all_session_nodes(conn);
    if nodes.is_empty() {
        return Vec::new();
    }

    let mut seeds = normalize_seed_set(initial_protected_sids);
    seeds.extend(collect_running_session_ids(conn));

    for n in &nodes {
        if n.pinned || (n.status != "archived" && (n.status == "active" || n.last_seen >= idle_cutoff_ms)) {
            seeds.insert(n.session_id.clone());
        }
    }

    let protected = propagate_cluster_protection(&nodes, seeds);
    let now_i64 = now_ms as i64;
    let mut archived_ids = Vec::new();
    for n in nodes {
        if n.status == "archived"
            || n.status == "active"
            || n.pinned
            || protected.contains(&n.session_id)
        {
            continue;
        }
        if n.last_seen < idle_cutoff_ms
            && conn
                .execute(
                    "UPDATE sessions
                     SET status = 'archived',
                         archived_at = COALESCE(archived_at, ?1),
                         resumable = 0
                     WHERE session_id = ?2 AND status NOT IN ('archived', 'active') AND pinned = 0",
                    params![now_i64, n.session_id],
                )
                .unwrap_or(0)
                > 0
        {
            archived_ids.push(n.session_id);
        }
    }

    archived_ids
}

pub fn clear_category(
    conn: &Connection,
    category: ClearCategory,
    active_session_ids: &HashSet<String>,
    now_ms: u64,
) -> PruneReport {
    let mut rep = PruneReport::default();
    let recent_cutoff = now_ms.saturating_sub(RECENT_ACTIVE_MS);

    let build_protected_clusters = |protect_unarchived: bool| -> (Vec<SessionNode>, HashSet<String>) {
        let nodes = load_all_session_nodes(conn);
        let mut seeds = normalize_seed_set(active_session_ids);
        seeds.extend(collect_running_session_ids(conn));
        for n in &nodes {
            let recent_resumable = n.resumable
                && n.status != "ended"
                && n.status != "archived"
                && n.last_seen >= recent_cutoff;
            if n.pinned
                || n.status == "active"
                || recent_resumable
                || (protect_unarchived && n.status != "archived")
            {
                seeds.insert(n.session_id.clone());
            }
        }
        let protected = propagate_cluster_protection(&nodes, seeds);
        (nodes, protected)
    };

    let delete_unprotected_sessions = |only_archived: bool| -> (usize, HashSet<String>) {
        let (nodes, protected) = build_protected_clusters(only_archived);
        let target_sids: Vec<String> = nodes
            .iter()
            .filter(|n| (!only_archived || n.status == "archived") && !protected.contains(&n.session_id))
            .map(|n| n.session_id.clone())
            .collect();
        (delete_by_ids_chunked(conn, "sessions", "session_id", &target_sids), protected)
    };

    let delete_unprotected_tool_calls = |protected: &HashSet<String>, sql: &str| -> usize {
        let mut ids = Vec::new();
        if let Ok(mut stmt) = conn.prepare(sql)
            && let Ok(rows) = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
        {
            for (tc_id, tc_sid) in rows.flatten() {
                if !protected.contains(tc_sid.trim()) {
                    ids.push(tc_id);
                }
            }
        }
        delete_by_ids_chunked(conn, "tool_calls", "id", &ids)
    };

    let delete_unprotected_jobs = |protected: &HashSet<String>, sql: &str| -> usize {
        let mut keys = Vec::new();
        if let Ok(mut stmt) = conn.prepare(sql)
            && let Ok(rows) = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })
        {
            for (jkey, jsid_opt) in rows.flatten() {
                let is_prot = jsid_opt
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_some_and(|s| protected.contains(s));
                if !is_prot {
                    keys.push(jkey);
                }
            }
        }
        delete_by_ids_chunked(conn, "jobs_history", "job_key", &keys)
    };

    match category {
        ClearCategory::Logs => {
            rep.deleted_logs = conn.execute("DELETE FROM service_logs", []).unwrap_or(0);
        }
        ClearCategory::DiskLogs => {}
        ClearCategory::ToolCalls => {
            let (_, protected) = build_protected_clusters(false);
            rep.deleted_tool_calls = delete_unprotected_tool_calls(
                &protected,
                "SELECT id, session_id FROM tool_calls WHERE status != 'running'",
            );
        }
        ClearCategory::Jobs => {
            let (_, protected) = build_protected_clusters(false);
            rep.deleted_jobs = delete_unprotected_jobs(
                &protected,
                "SELECT job_key, session_id FROM jobs_history WHERE status != 'running'",
            );
        }
        ClearCategory::Sessions => {
            let (deleted_sessions, _) = delete_unprotected_sessions(false);
            rep.deleted_sessions = deleted_sessions;
        }
        ClearCategory::ArchivedSessions => {
            let (deleted_sessions, protected) = delete_unprotected_sessions(true);
            rep.deleted_sessions = deleted_sessions;
            rep.deleted_tool_calls = delete_unprotected_tool_calls(
                &protected,
                "SELECT tc.id, tc.session_id
                 FROM tool_calls tc
                 LEFT JOIN sessions s ON s.session_id = tc.session_id
                 WHERE tc.status != 'running'
                   AND tc.session_id != ''
                   AND tc.session_id != 'stdio'
                   AND s.session_id IS NULL",
            );
            rep.deleted_jobs = delete_unprotected_jobs(
                &protected,
                "SELECT j.job_key, j.session_id
                 FROM jobs_history j
                 LEFT JOIN sessions s ON s.session_id = j.session_id
                 WHERE j.status != 'running'
                   AND j.session_id IS NOT NULL
                   AND j.session_id != ''
                   AND s.session_id IS NULL",
            );
        }
        ClearCategory::All => {
            rep.deleted_logs = conn.execute("DELETE FROM service_logs", []).unwrap_or(0);
            let (deleted_sessions, protected) = delete_unprotected_sessions(false);
            rep.deleted_sessions = deleted_sessions;
            rep.deleted_tool_calls = delete_unprotected_tool_calls(
                &protected,
                "SELECT tc.id, tc.session_id
                 FROM tool_calls tc
                 LEFT JOIN sessions s ON s.session_id = tc.session_id
                 WHERE tc.status != 'running'
                   AND (tc.session_id = '' OR tc.session_id = 'stdio' OR s.session_id IS NULL)",
            );
            rep.deleted_jobs = delete_unprotected_jobs(
                &protected,
                "SELECT j.job_key, j.session_id
                 FROM jobs_history j
                 LEFT JOIN sessions s ON s.session_id = j.session_id
                 WHERE j.status != 'running'
                   AND (j.session_id IS NULL OR j.session_id = '' OR s.session_id IS NULL)",
            );
        }
    }

    rep
}
