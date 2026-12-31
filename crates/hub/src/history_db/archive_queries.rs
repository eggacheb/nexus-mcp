//! 历史归档中心会话查询引擎：统一连通会话簇闭合（Cluster Closure）与覆盖索引单层聚合工具调用统计。

use std::collections::{HashMap, HashSet};
use std::path::Path;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, params_from_iter};
use serde::{Deserialize, Serialize};

use crate::sessions::SessionWebMeta;

pub use super::global_calls_queries::{
    GlobalToolCallsPage, GlobalToolCallsQuery, attach_attributions_for_records,
    category_matches_tool, query_global_tool_calls,
};
use super::queries::{SELECT_SESSION_COLS, map_session_row};
use super::schema::{PersistedSessionRow, open_read_connection};

pub(super) const ADJACENT_CLUSTER_WINDOW_MS: u64 = 30 * 60 * 1000;
pub(super) const DEFAULT_ROOT_CLUSTER_WINDOW_MS: u64 = 10 * 60 * 1000;
pub(super) const MAX_CONVEX_HULL_SPAN_MS: u64 = 6 * 3_600 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HistorySessionStateFilter {
    #[default]
    All,
    Archived,
    Ended,
    Active,
}

impl HistorySessionStateFilter {
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "all" => Some(Self::All),
            "archived" => Some(Self::Archived),
            "ended" => Some(Self::Ended),
            "active" => Some(Self::Active),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct HistorySessionQuery {
    pub q: Option<String>,
    pub target_id: Option<String>,
    pub state: HistorySessionStateFilter,
    pub pinned_only: bool,
    pub limit: usize,
    pub live_active_sids: HashSet<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistorySessionCounts {
    pub total: usize,
    pub archived: usize,
    pub ended: usize,
    pub active: usize,
    pub subagents: usize,
    pub pinned: usize,
}

#[derive(Debug, Clone)]
pub struct HistorySessionItem {
    pub row: PersistedSessionRow,
    pub exact_tool_call_count: u64,
    pub error_count: u64,
    pub first_tool_call_at: Option<u64>,
    pub last_tool_call_at: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct HistorySessionsResult {
    pub sessions: Vec<HistorySessionItem>,
    pub counts: HistorySessionCounts,
}

/// 仅人工或显式 `target_bind` 写入的非空 `web_title` 才视为显式身份；Channel A 自动标题（`web_title_auto == Some(true)`）不算显式身份。
pub fn has_explicit_web_title(meta: &SessionWebMeta) -> bool {
    meta.web_title_auto != Some(true)
        && meta.web_title.as_deref().is_some_and(|s| !s.trim().is_empty())
}

pub fn is_subagent_meta(meta: &SessionWebMeta) -> bool {
    if meta.is_subagent == Some(false) {
        return false;
    }
    if meta.is_subagent == Some(true) {
        return true;
    }
    if has_explicit_web_title(meta)
        || meta.web_chat_id.as_deref().is_some_and(|s| !s.trim().is_empty())
    {
        return false;
    }
    meta.parent_session_id.as_deref().is_some_and(|s| !s.trim().is_empty())
        || meta.agent_role.as_deref().is_some_and(|s| !s.trim().is_empty())
}

pub(super) fn load_all_sessions(conn: &Connection) -> Vec<PersistedSessionRow> {
    let sql = format!("SELECT {SELECT_SESSION_COLS} FROM sessions ORDER BY pinned DESC, last_seen DESC");
    let Ok(mut stmt) = conn.prepare(&sql) else { return Vec::new() };
    let Ok(rows) = stmt.query_map([], map_session_row) else { return Vec::new() };
    rows.flatten().collect()
}

fn short_sid_prefix(s: &str) -> &str {
    let end = s.char_indices().nth(8).map_or(s.len(), |(idx, _)| idx);
    &s[..end]
}

pub(super) fn parent_ref_matches(parent_ref: &str, candidate_sid: &str) -> bool {
    let p = parent_ref.trim();
    !p.is_empty()
        && (p == candidate_sid
            || (p.chars().count() >= 8
                && candidate_sid.chars().count() >= 8
                && (candidate_sid.starts_with(p)
                    || (p.chars().count() == 8 && short_sid_prefix(candidate_sid) == p))))
}

pub(super) fn norm_target_id(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty() && *s != "__default__")
}

fn window_for_target(tid: Option<&str>) -> u64 {
    if tid.is_none() { DEFAULT_ROOT_CLUSTER_WINDOW_MS } else { ADJACENT_CLUSTER_WINDOW_MS }
}

fn interval_gap_ms(a: &PersistedSessionRow, b: &PersistedSessionRow) -> u64 {
    let (a_s, a_e) = (a.created_at, a.last_seen.max(a.created_at));
    let (b_s, b_e) = (b.created_at, b.last_seen.max(b.created_at));
    if a_s <= b_e && b_s <= a_e { 0 } else if a_s > b_e { a_s - b_e } else { b_s - a_e }
}

fn within_guarded_window(child_birth: u64, gap_ms: u64, anchor: &PersistedSessionRow, window_ms: u64) -> bool {
    if gap_ms > window_ms {
        return false;
    }
    let (a_s, a_e) = (anchor.created_at, anchor.last_seen.max(anchor.created_at));
    a_e.saturating_sub(a_s) <= MAX_CONVEX_HULL_SPAN_MS
        || child_birth.abs_diff(a_s) <= window_ms
        || child_birth.abs_diff(a_e) <= window_ms
}

fn has_main_identity(r: &PersistedSessionRow) -> bool {
    r.pinned
        || r.meta.web_chat_id.as_deref().is_some_and(|s| !s.trim().is_empty())
        || r.meta.web_url.as_deref().is_some_and(|s| !s.trim().is_empty())
        || has_explicit_web_title(&r.meta)
}

struct DisjointSet {
    parent: Vec<usize>,
}

impl DisjointSet {
    fn new(n: usize) -> Self {
        Self { parent: (0..n).collect() }
    }
    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            let gp = self.parent[self.parent[x]];
            self.parent[x] = gp;
            x = gp;
        }
        x
    }
    fn union(&mut self, a: usize, b: usize) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra != rb {
            if ra < rb { self.parent[rb] = ra; } else { self.parent[ra] = rb; }
        }
    }
}

/// 统一连通会话簇闭合：8 位短 `parent_session_id`、悬空 `pid` 兄弟、`web_chat_id`/`web_url`、
/// 同工作区同归档态相邻无身份主连接单点吸附，以及无父子代理归属同归档态最近唯一主会话。
fn build_connected_clusters(all: &[PersistedSessionRow]) -> DisjointSet {
    let n = all.len();
    let mut uf = DisjointSet::new(n);
    if n <= 1 {
        return uf;
    }
    let by_id: HashMap<&str, usize> = all.iter().enumerate().map(|(i, r)| (r.session_id.as_str(), i)).collect();
    let is_sub: Vec<bool> = all.iter().map(|r| is_subagent_meta(&r.meta)).collect();
    let is_arch: Vec<bool> = all.iter().map(|r| r.status == "archived").collect();
    let tids: Vec<Option<&str>> = all.iter().map(|r| norm_target_id(r.target_id.as_deref())).collect();
    let mut has_explicit_child = vec![false; n];

    let resolve_parent = |pid: &str, self_idx: usize| -> Option<usize> {
        if let Some(&idx) = by_id.get(pid) && idx != self_idx {
            return Some(idx);
        }
        if pid.chars().count() < 8 {
            return None;
        }
        all.iter()
            .enumerate()
            .filter(|(j, cand)| *j != self_idx && parent_ref_matches(pid, &cand.session_id))
            .max_by_key(|(j, cand)| (!is_sub[*j], cand.last_seen))
            .map(|(j, _)| j)
    };

    let (mut by_pid, mut by_chat, mut by_url) = (HashMap::new(), HashMap::new(), HashMap::new());
    for (i, r) in all.iter().enumerate() {
        if let Some(pid) = r.meta.parent_session_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(p_idx) = resolve_parent(pid, i) {
                has_explicit_child[p_idx] = true;
                uf.union(i, p_idx);
            }
            if let Some(&first_sib) = by_pid.get(pid) { uf.union(i, first_sib); } else { by_pid.insert(pid, i); }
        }
        if let Some(cid) = r.meta.web_chat_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(&first) = by_chat.get(cid) { uf.union(i, first); } else { by_chat.insert(cid, i); }
        }
        if let Some(u) = r.meta.web_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(&first) = by_url.get(u) { uf.union(i, first); } else { by_url.insert(u, i); }
        }
    }

    let anchored_main: Vec<bool> = (0..n)
        .map(|i| !is_sub[i] && (has_main_identity(&all[i]) || has_explicit_child[i]))
        .collect();
    let mut unanchored_mains: Vec<usize> = Vec::new();
    for i in 0..n {
        if is_sub[i] || has_main_identity(&all[i]) {
            continue;
        }
        let win = window_for_target(tids[i]);
        let best_anchor = (0..n)
            .filter(|&j| j != i && anchored_main[j] && tids[j] == tids[i] && is_arch[j] == is_arch[i])
            .filter_map(|j| {
                let gap = interval_gap_ms(&all[i], &all[j]);
                within_guarded_window(all[i].created_at, gap, &all[j], win).then(|| {
                    let dist = all[i].created_at.abs_diff(all[j].last_seen).min(all[i].created_at.abs_diff(all[j].created_at));
                    (gap, dist, j)
                })
            })
            .min_by_key(|&(gap, dist, _)| (gap, dist))
            .map(|(_, _, j)| j);

        if let Some(anchor_idx) = best_anchor {
            uf.union(i, anchor_idx);
        } else if !has_explicit_child[i] {
            unanchored_mains.push(i);
        }
    }

    unanchored_mains.sort_by(|&a, &b| {
        all[a].created_at.cmp(&all[b].created_at).then_with(|| all[a].session_id.cmp(&all[b].session_id))
    });
    let mut leader_by_scope: HashMap<(Option<&str>, bool), (usize, usize)> = HashMap::new();
    for idx in unanchored_mains {
        let key = (tids[idx], is_arch[idx]);
        let win = window_for_target(tids[idx]);
        if let Some(&(leader, prev)) = leader_by_scope.get(&key)
            && interval_gap_ms(&all[idx], &all[prev]) <= win
            && all[idx].created_at.saturating_sub(all[leader].created_at) <= win
        {
            uf.union(idx, leader);
            leader_by_scope.insert(key, (leader, idx));
            continue;
        }
        leader_by_scope.insert(key, (idx, idx));
    }

    for i in 0..n {
        if !is_sub[i] || all[i].meta.parent_session_id.is_some() {
            continue;
        }
        let cur_root = uf.find(i);
        if (0..n).any(|j| !is_sub[j] && uf.find(j) == cur_root) {
            continue;
        }
        let win = window_for_target(tids[i]);
        let best_main = (0..n)
            .filter(|&j| {
                !is_sub[j]
                    && tids[j] == tids[i]
                    && is_arch[j] == is_arch[i]
                    && (all[j].tool_call_count > 0 || anchored_main[j])
            })
            .filter_map(|j| {
                let gap = interval_gap_ms(&all[i], &all[j]);
                within_guarded_window(all[i].created_at, gap, &all[j], win).then(|| {
                    let dist = all[i].created_at.abs_diff(all[j].last_seen).min(all[i].created_at.abs_diff(all[j].created_at));
                    (gap, !anchored_main[j], dist, j)
                })
            })
            .min_by_key(|&(gap, non_anchor, dist, _)| (gap, non_anchor, dist))
            .map(|(_, _, _, j)| j);
        if let Some(m_idx) = best_main {
            uf.union(i, m_idx);
        }
    }
    uf
}

/// 扩展会话簇 ID（供归档/恢复/置顶/彻底删除共用，复用统一连通簇闭合）。
pub fn expand_session_cluster_ids(
    db_path: &Path,
    seed_ids: &[String],
    cascade_subagents: bool,
    include_parent: bool,
) -> Vec<String> {
    let mut expanded: HashSet<String> = seed_ids
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    if expanded.is_empty() || (!cascade_subagents && !include_parent) {
        return expanded.into_iter().collect();
    }
    let Ok(conn) = open_read_connection(db_path) else { return expanded.into_iter().collect() };
    let all = load_all_sessions(&conn);
    if all.is_empty() {
        return expanded.into_iter().collect();
    }

    let mut uf = build_connected_clusters(&all);
    let mut full_roots: HashSet<usize> = HashSet::new();
    for (idx, row) in all.iter().enumerate() {
        if expanded.contains(&row.session_id) && (include_parent || (cascade_subagents && !is_subagent_meta(&row.meta))) {
            full_roots.insert(uf.find(idx));
        }
    }
    if !full_roots.is_empty() {
        for (idx, row) in all.iter().enumerate() {
            if full_roots.contains(&uf.find(idx)) {
                expanded.insert(row.session_id.clone());
            }
        }
    }
    if cascade_subagents {
        loop {
            let mut changed = false;
            let snap: Vec<String> = expanded.iter().cloned().collect();
            for row in &all {
                if !expanded.contains(&row.session_id)
                    && row.meta.parent_session_id.as_deref().is_some_and(|pid| snap.iter().any(|e| parent_ref_matches(pid, e)))
                    && expanded.insert(row.session_id.clone())
                {
                    changed = true;
                }
            }
            if !changed { break; }
        }
    }
    expanded.into_iter().collect()
}

#[derive(Debug, Clone, Copy)]
enum TargetScope<'a> {
    Any,
    DefaultRoot,
    Exact(&'a str),
}

impl<'a> TargetScope<'a> {
    fn from_opt(raw: Option<&'a str>) -> Self {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            None => Self::Any,
            Some(s) if s.eq_ignore_ascii_case("all") => Self::Any,
            Some("__default__") => Self::DefaultRoot,
            Some(s) => Self::Exact(s),
        }
    }
    fn matches(self, row_tid: Option<&str>) -> bool {
        let norm = norm_target_id(row_tid);
        match self {
            Self::Any => true,
            Self::DefaultRoot => norm.is_none(),
            Self::Exact(expected) => norm == Some(expected),
        }
    }
}

fn effective_bucket(row: &PersistedSessionRow, live_active_sids: &HashSet<String>) -> HistorySessionStateFilter {
    if row.status != "archived" && (live_active_sids.contains(&row.session_id) || row.status == "active") {
        HistorySessionStateFilter::Active
    } else if row.status == "archived" {
        HistorySessionStateFilter::Archived
    } else {
        HistorySessionStateFilter::Ended
    }
}

fn row_matches_needle(r: &PersistedSessionRow, n: &str) -> bool {
    r.session_id.to_lowercase().contains(n)
        || [
            r.client_name.as_deref(),
            r.target_id.as_deref(),
            r.meta.agent_role.as_deref(),
            r.meta.web_title.as_deref(),
            r.meta.web_chat_id.as_deref(),
            r.meta.web_url.as_deref(),
            r.meta.parent_session_id.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|s| s.to_lowercase().contains(n))
}

pub fn query_history_sessions(db_path: &Path, params: &HistorySessionQuery) -> HistorySessionsResult {
    let Ok(conn) = open_read_connection(db_path) else { return HistorySessionsResult::default() };
    let all = load_all_sessions(&conn);
    if all.is_empty() {
        return HistorySessionsResult::default();
    }

    let needle = params.q.as_deref().map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
    let target_scope = TargetScope::from_opt(params.target_id.as_deref());
    let cap = if params.limit == 0 { 400 } else { params.limit.clamp(1, 1_500) };

    let buckets: Vec<HistorySessionStateFilter> =
        all.iter().map(|r| effective_bucket(r, &params.live_active_sids)).collect();
    let mut uf = build_connected_clusters(&all);

    let mut cluster_map: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut cluster_order: Vec<usize> = Vec::new();
    for idx in 0..all.len() {
        let root = uf.find(idx);
        cluster_map
            .entry(root)
            .or_insert_with(|| {
                cluster_order.push(root);
                Vec::new()
            })
            .push(idx);
    }

    let sort_by_archived_at = params.state == HistorySessionStateFilter::Archived;
    cluster_order.sort_by(|ra, rb| {
        let (ca, cb) = (&cluster_map[ra], &cluster_map[rb]);
        let key_of = |c: &[usize]| {
            let primary_ts = if sort_by_archived_at {
                c.iter()
                    .filter(|&&i| buckets[i] == HistorySessionStateFilter::Archived)
                    .map(|&i| all[i].archived_at.unwrap_or(all[i].last_seen))
                    .max()
                    .unwrap_or(0)
            } else {
                c.iter().map(|&i| all[i].last_seen).max().unwrap_or(0)
            };
            (
                c.iter().any(|&i| all[i].pinned),
                !sort_by_archived_at
                    && c.iter().any(|&i| buckets[i] == HistorySessionStateFilter::Active),
                primary_ts,
                c.iter().map(|&i| all[i].last_seen).max().unwrap_or(0),
            )
        };
        key_of(cb).cmp(&key_of(ca))
    });

    let mut counts = HistorySessionCounts::default();
    let mut selected_ids: HashSet<String> = HashSet::new();

    for root in cluster_order {
        let members = &cluster_map[&root];
        if !members.iter().any(|&i| target_scope.matches(all[i].target_id.as_deref())) {
            continue;
        }
        if let Some(ref n) = needle
            && !members.iter().any(|&i| row_matches_needle(&all[i], n))
        {
            continue;
        }

        for &i in members {
            counts.total += 1;
            match buckets[i] {
                HistorySessionStateFilter::Archived => counts.archived += 1,
                HistorySessionStateFilter::Ended => counts.ended += 1,
                HistorySessionStateFilter::Active => counts.active += 1,
                HistorySessionStateFilter::All => {}
            }
            if is_subagent_meta(&all[i].meta) { counts.subagents += 1; }
            if all[i].pinned { counts.pinned += 1; }
        }

        if params.pinned_only && !members.iter().any(|&i| all[i].pinned) {
            continue;
        }
        let has_active = members.iter().any(|&i| buckets[i] == HistorySessionStateFilter::Active);
        let has_archived = members.iter().any(|&i| buckets[i] == HistorySessionStateFilter::Archived);
        let has_ended = members.iter().any(|&i| buckets[i] == HistorySessionStateFilter::Ended);
        let state_ok = match params.state {
            HistorySessionStateFilter::All => true,
            HistorySessionStateFilter::Active => has_active,
            HistorySessionStateFilter::Archived => has_archived,
            HistorySessionStateFilter::Ended => !has_active && has_ended,
        };
        if !state_ok || selected_ids.len() >= cap {
            continue;
        }

        for &i in members {
            let keep_member = match params.state {
                HistorySessionStateFilter::All => true,
                HistorySessionStateFilter::Archived => buckets[i] == HistorySessionStateFilter::Archived,
                HistorySessionStateFilter::Active | HistorySessionStateFilter::Ended => {
                    buckets[i] != HistorySessionStateFilter::Archived
                }
            };
            if keep_member && selected_ids.len() < cap {
                selected_ids.insert(all[i].session_id.clone());
            }
        }
    }

    if selected_ids.is_empty() {
        return HistorySessionsResult { sessions: Vec::new(), counts };
    }

    let stats_map = query_tool_call_aggregates(&conn, &selected_ids);
    let mut out_items: Vec<HistorySessionItem> = all
        .into_iter()
        .filter(|r| selected_ids.contains(&r.session_id))
        .map(|row| {
            let (exact_cnt, err_cnt, first_ts, last_ts) =
                stats_map.get(&row.session_id).copied().unwrap_or((0, 0, None, None));
            HistorySessionItem {
                row,
                exact_tool_call_count: exact_cnt,
                error_count: err_cnt,
                first_tool_call_at: first_ts,
                last_tool_call_at: last_ts,
            }
        })
        .collect();

    out_items.sort_by(|a, b| {
        if sort_by_archived_at {
            b.row
                .pinned
                .cmp(&a.row.pinned)
                .then_with(|| {
                    b.row
                        .archived_at
                        .unwrap_or(b.row.last_seen)
                        .cmp(&a.row.archived_at.unwrap_or(a.row.last_seen))
                })
                .then_with(|| b.row.last_seen.cmp(&a.row.last_seen))
        } else {
            let a_live = params.live_active_sids.contains(&a.row.session_id) || a.row.status == "active";
            let b_live = params.live_active_sids.contains(&b.row.session_id) || b.row.status == "active";
            b.row
                .pinned
                .cmp(&a.row.pinned)
                .then_with(|| b_live.cmp(&a_live))
                .then_with(|| b.row.last_seen.cmp(&a.row.last_seen))
        }
    });

    HistorySessionsResult { sessions: out_items, counts }
}

fn query_tool_call_aggregates(
    conn: &Connection,
    sids: &HashSet<String>,
) -> HashMap<String, (u64, u64, Option<u64>, Option<u64>)> {
    let mut map = HashMap::with_capacity(sids.len());
    if sids.is_empty() {
        return map;
    }
    let sid_vec: Vec<&String> = sids.iter().collect();
    for chunk in sid_vec.chunks(450) {
        let placeholders = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
        let sql = format!(
            "SELECT session_id,
                    COUNT(*),
                    COALESCE(SUM(CASE WHEN status = 'error' OR is_error != 0 THEN 1 ELSE 0 END), 0),
                    MIN(started_at),
                    MAX(COALESCE(ended_at, started_at))
             FROM tool_calls
             WHERE session_id IN ({placeholders})
             GROUP BY session_id"
        );
        let bind_vals: Vec<SqlValue> = chunk.iter().map(|s| SqlValue::Text((*s).clone())).collect();
        if let Ok(mut stmt) = conn.prepare(&sql)
            && let Ok(rows) = stmt.query_map(params_from_iter(bind_vals), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?.max(0) as u64,
                    r.get::<_, i64>(2)?.max(0) as u64,
                    r.get::<_, Option<i64>>(3)?.map(|v| v.max(0) as u64),
                    r.get::<_, Option<i64>>(4)?.map(|v| v.max(0) as u64),
                ))
            })
        {
            for (sid, cnt, err, fts, lts) in rows.flatten() {
                map.insert(sid, (cnt, err, fts, lts));
            }
        }
    }
    map
}
