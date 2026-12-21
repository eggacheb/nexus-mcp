//! 会话簇级真归档（`archive_sessions`）、恢复（`restore_sessions`）、持久化置顶（`set_sessions_pinned`）与彻底物理删除（`purge_sessions`）。

use std::collections::{HashMap, HashSet};

use crate::history_db::is_subagent_meta;
use crate::oauth::now_ms;

use super::{
    CONTROL_FLUSH_TIMEOUT, PersistedSessionRecord, RegistryInner, SessionRegistry, SessionWebMeta,
};

const ADJACENT_CLUSTER_WINDOW_MS: u64 = 30 * 60 * 1000;

struct MemClusterNode<'a> {
    created_at: u64,
    last_seen: u64,
    target_id: Option<&'a str>,
    meta: &'a SessionWebMeta,
}

fn short_sid_prefix(s: &str) -> &str {
    let end = s.char_indices().nth(8).map_or(s.len(), |(idx, _)| idx);
    &s[..end]
}

fn parent_ref_matches(parent_ref: &str, candidate_sid: &str) -> bool {
    let p = parent_ref.trim();
    !p.is_empty()
        && (p == candidate_sid
            || (p.chars().count() >= 8
                && candidate_sid.chars().count() >= 8
                && short_sid_prefix(p) == short_sid_prefix(candidate_sid)))
}

fn windows_overlap_within(a_s: u64, a_e: u64, b_s: u64, b_e: u64, margin: u64) -> bool {
    let (ae, be) = (a_e.max(a_s), b_e.max(b_s));
    a_s <= be.saturating_add(margin) && b_s <= ae.saturating_add(margin)
}

impl SessionRegistry {
    pub(super) fn expand_memory_cluster_locked(
        guard: &RegistryInner,
        seeds: &HashSet<String>,
        cascade_subagents: bool,
        include_parent: bool,
    ) -> HashSet<String> {
        let mut expanded = seeds.clone();
        if !cascade_subagents && !include_parent {
            return expanded;
        }

        let mut nodes: HashMap<&str, MemClusterNode<'_>> =
            HashMap::with_capacity(guard.persisted.len() + guard.active.len());
        for (sid, rec) in &guard.persisted {
            nodes.insert(
                sid.as_str(),
                MemClusterNode {
                    created_at: rec.created_at.unwrap_or(rec.last_seen),
                    last_seen: rec.last_seen,
                    target_id: rec.target_id.as_deref(),
                    meta: &rec.meta,
                },
            );
        }
        for (sid, act) in &guard.active {
            let prev_seen = nodes.get(sid.as_str()).map_or(0, |n| n.last_seen);
            let prev_target = nodes.get(sid.as_str()).and_then(|n| n.target_id);
            nodes.insert(
                sid.as_str(),
                MemClusterNode {
                    created_at: act.created_at,
                    last_seen: act.last_seen.max(prev_seen),
                    target_id: act.target_id.as_deref().or(prev_target),
                    meta: &act.meta,
                },
            );
        }

        loop {
            let mut changed = false;
            if include_parent {
                let snap: Vec<String> = expanded.iter().cloned().collect();
                for sid in snap {
                    let Some(node) = nodes.get(sid.as_str()) else {
                        continue;
                    };
                    let raw_pid = node
                        .meta
                        .parent_session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if let Some(pid) = raw_pid {
                        let mut matched_mem = false;
                        for &cand_sid in nodes.keys() {
                            if parent_ref_matches(pid, cand_sid) {
                                matched_mem = true;
                                if expanded.insert(cand_sid.to_string()) {
                                    changed = true;
                                }
                            }
                        }
                        if !matched_mem && expanded.insert(pid.to_string()) {
                            changed = true;
                        }
                    } else if is_subagent_meta(node.meta) {
                        for (&cand_sid, cand) in &nodes {
                            if !expanded.contains(cand_sid)
                                && !is_subagent_meta(cand.meta)
                                && cand.target_id == node.target_id
                                && windows_overlap_within(
                                    node.created_at,
                                    node.last_seen,
                                    cand.created_at,
                                    cand.last_seen,
                                    ADJACENT_CLUSTER_WINDOW_MS,
                                )
                                && expanded.insert(cand_sid.to_string())
                            {
                                changed = true;
                            }
                        }
                    }
                }
            }

            if cascade_subagents {
                let mut chat_ids: HashSet<&str> = HashSet::new();
                let mut web_urls: HashSet<&str> = HashSet::new();
                let mut mains_in_cluster: Vec<(Option<&str>, u64, u64)> = Vec::new();

                for sid in &expanded {
                    if let Some(node) = nodes.get(sid.as_str()) {
                        if let Some(cid) = node
                            .meta
                            .web_chat_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            chat_ids.insert(cid);
                        }
                        if let Some(u) = node
                            .meta
                            .web_url
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            web_urls.insert(u);
                        }
                        if !is_subagent_meta(node.meta) {
                            mains_in_cluster.push((node.target_id, node.created_at, node.last_seen));
                        }
                    }
                }

                let cur_expanded: Vec<String> = expanded.iter().cloned().collect();
                for (&cand_sid, cand) in &nodes {
                    if expanded.contains(cand_sid) {
                        continue;
                    }
                    let is_child = cand.meta.parent_session_id.as_deref().is_some_and(|pid| {
                        cur_expanded
                            .iter()
                            .any(|esid| parent_ref_matches(pid, esid))
                    });
                    let same_chat = cand
                        .meta
                        .web_chat_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .is_some_and(|cid| chat_ids.contains(cid));
                    let same_url = cand
                        .meta
                        .web_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .is_some_and(|u| web_urls.contains(u));
                    let is_unparented_adj_sub = is_subagent_meta(cand.meta)
                        && cand
                            .meta
                            .parent_session_id
                            .as_deref()
                            .map(str::trim)
                            .unwrap_or("")
                            .is_empty()
                        && mains_in_cluster.iter().any(|&(m_tid, m_start, m_end)| {
                            m_tid == cand.target_id
                                && windows_overlap_within(
                                    m_start,
                                    m_end,
                                    cand.created_at,
                                    cand.last_seen,
                                    ADJACENT_CLUSTER_WINDOW_MS,
                                )
                        });
                    if (is_child || same_chat || same_url || is_unparented_adj_sub)
                        && expanded.insert(cand_sid.to_string())
                    {
                        changed = true;
                    }
                }
            }

            if !changed {
                break;
            }
        }
        expanded
    }

    pub(super) fn resolve_cluster_ids(
        &self,
        seed_ids: &[String],
        cascade_subagents: bool,
        include_parent: bool,
    ) -> Vec<String> {
        let mut set: HashSet<String> = seed_ids
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        if set.is_empty() {
            return Vec::new();
        }
        {
            let guard = self.lock_inner();
            set = Self::expand_memory_cluster_locked(
                &guard,
                &set,
                cascade_subagents,
                include_parent,
            );
        }
        if let Some(ref db) = self.history_db {
            db.flush_sync(CONTROL_FLUSH_TIMEOUT);
            let cur: Vec<String> = set.iter().cloned().collect();
            for sid in db.expand_session_cluster_ids(&cur, cascade_subagents, include_parent) {
                set.insert(sid);
            }
            let guard = self.lock_inner();
            set = Self::expand_memory_cluster_locked(
                &guard,
                &set,
                cascade_subagents,
                include_parent,
            );
        }
        set.into_iter().collect()
    }

    /// 簇级真归档：断开活跃 SSE 连接，中止运行中工具调用，保留原始 `last_seen` 写入 `status = "archived"`，并移出活跃内存。
    pub fn archive_sessions(&self, seed_ids: &[String], cascade_subagents: bool) -> Vec<String> {
        let target_ids = self.resolve_cluster_ids(seed_ids, cascade_subagents, false);
        if target_ids.is_empty() {
            return Vec::new();
        }
        let now = now_ms();
        let mut archived_set: HashSet<String> = HashSet::new();

        {
            let mut guard = self.lock_inner();
            let has_db = self.history_db.is_some();

            for sid in &target_ids {
                let removed_active = guard.active.remove(sid);
                let removed_persisted = if has_db {
                    guard.persisted.remove(sid)
                } else {
                    guard.persisted.get(sid).cloned()
                };
                if has_db {
                    guard.last_persisted_at.remove(sid);
                }
                guard.restored_at.remove(sid);
                guard.target_binding_gen.remove(sid);
                guard.resumed_logged.remove(sid);

                if removed_active.is_none() && removed_persisted.is_none() {
                    continue;
                }

                let rec = if let Some(act) = removed_active {
                    let p_seen = removed_persisted.as_ref().map_or(0, |p| p.last_seen);
                    let p_calls = removed_persisted.as_ref().map_or(0, |p| p.tool_call_count);
                    PersistedSessionRecord {
                        created_at: Some(act.created_at),
                        last_seen: act.last_seen.max(p_seen),
                        status: "archived".to_string(),
                        resumable: false,
                        tool_call_count: act.tool_call_count.max(p_calls),
                        pinned: act.pinned,
                        archived_at: Some(now),
                        target_id: act.target_id,
                        client_name: act.client_name,
                        meta: act.meta,
                    }
                } else if let Some(prev) = removed_persisted {
                    PersistedSessionRecord {
                        created_at: Some(prev.created_at.unwrap_or(prev.last_seen)),
                        status: "archived".to_string(),
                        resumable: false,
                        archived_at: Some(prev.archived_at.unwrap_or(now)),
                        ..prev
                    }
                } else {
                    continue;
                };

                if let Some(ref db) = self.history_db {
                    db.upsert_session(Self::to_db_row(sid, &rec));
                } else {
                    guard.persisted.insert(sid.clone(), rec);
                }
                archived_set.insert(sid.clone());
            }

            if !has_db && !archived_set.is_empty() {
                self.persist_json_locked(&mut guard);
            }
        }

        if let Some(ref db) = self.history_db {
            let db_target_ids: Vec<String> = {
                let guard = self.lock_inner();
                target_ids
                    .iter()
                    .filter(|sid| {
                        if guard.active.contains_key(*sid) {
                            archived_set.remove(*sid);
                            false
                        } else {
                            true
                        }
                    })
                    .cloned()
                    .collect()
            };
            for sid in &db_target_ids {
                db.abort_session_tool_calls(sid, now, "会话已归档");
            }
            for sid in db.archive_sessions_sync(&db_target_ids, now) {
                archived_set.insert(sid);
            }
        }

        let mut out: Vec<String> = archived_set.into_iter().collect();
        out.sort();
        out
    }

    /// 簇级恢复：主会话恢复为 `"dormant"` (`resumable = true`)，子代理恢复为 `"ended"` (`resumable = false`)，重载回工作区内存缓存。
    pub fn restore_sessions(&self, seed_ids: &[String]) -> Vec<String> {
        let cluster_ids = self.resolve_cluster_ids(seed_ids, true, true);
        if cluster_ids.is_empty() {
            return Vec::new();
        }
        let now = now_ms();
        let target_ids: Vec<String> = {
            let guard = self.lock_inner();
            cluster_ids
                .into_iter()
                .filter(|sid| !guard.active.contains_key(sid))
                .collect()
        };
        if target_ids.is_empty() {
            return Vec::new();
        }

        if let Some(ref db) = self.history_db {
            let mut to_unarchive = Vec::with_capacity(target_ids.len());
            let mut companion_rows = Vec::new();
            {
                let guard = self.lock_inner();
                for sid in &target_ids {
                    if guard.active.contains_key(sid) {
                        continue;
                    }
                    let mem_arch = guard
                        .persisted
                        .get(sid)
                        .is_some_and(|r| r.status == "archived" || r.archived_at.is_some());
                    if mem_arch {
                        to_unarchive.push(sid.clone());
                    } else if let Some(row) = db.get_session_by_id(sid) {
                        if row.status == "archived" || row.archived_at.is_some() {
                            to_unarchive.push(sid.clone());
                        } else {
                            companion_rows.push(row);
                        }
                    }
                }
            }

            let restored_rows = if to_unarchive.is_empty() {
                Vec::new()
            } else {
                db.restore_sessions_sync(&to_unarchive)
            };
            let mut restored_ids = Vec::with_capacity(restored_rows.len());
            {
                let mut guard = self.lock_inner();
                for row in restored_rows {
                    let sid = row.session_id.clone();
                    if let Some(act) = guard.active.get(&sid) {
                        let heal = PersistedSessionRecord {
                            created_at: Some(act.created_at),
                            last_seen: act.last_seen,
                            status: "active".to_string(),
                            resumable: true,
                            tool_call_count: act.tool_call_count,
                            pinned: act.pinned,
                            archived_at: None,
                            target_id: act.target_id.clone(),
                            client_name: act.client_name.clone(),
                            meta: act.meta.clone(),
                        };
                        guard.persisted.insert(sid.clone(), heal.clone());
                        self.sync_single_record_locked(&mut guard, &sid, &heal, true);
                        continue;
                    }
                    guard.last_persisted_at.insert(sid.clone(), row.last_seen);
                    guard.restored_at.insert(sid.clone(), now);
                    guard
                        .persisted
                        .insert(sid.clone(), Self::from_db_row_unarchived(row));
                    restored_ids.push(sid);
                }

                for row in companion_rows {
                    let sid = row.session_id.clone();
                    if !guard.active.contains_key(&sid) {
                        guard.restored_at.insert(sid.clone(), now);
                        if !guard.persisted.contains_key(&sid) {
                            guard.last_persisted_at.insert(sid.clone(), row.last_seen);
                            guard
                                .persisted
                                .insert(sid, Self::from_db_row_unarchived(row));
                        }
                    }
                }
            }
            restored_ids.sort();
            return restored_ids;
        }

        let mut restored_ids = Vec::new();
        {
            let mut guard = self.lock_inner();
            for sid in &target_ids {
                if guard.active.contains_key(sid) {
                    continue;
                }
                if let Some(rec) = guard.persisted.get_mut(sid) {
                    if rec.status != "archived" && rec.archived_at.is_none() {
                        continue;
                    }
                    let is_sub = is_subagent_meta(&rec.meta);
                    rec.status = if is_sub {
                        "ended".to_string()
                    } else {
                        "dormant".to_string()
                    };
                    rec.resumable = !is_sub;
                    rec.archived_at = None;
                    restored_ids.push(sid.clone());
                }
            }
            for sid in &target_ids {
                if guard.persisted.contains_key(sid) && !guard.active.contains_key(sid) {
                    guard.restored_at.insert(sid.clone(), now);
                }
            }
            if !restored_ids.is_empty() {
                self.persist_json_locked(&mut guard);
            }
        }
        restored_ids.sort();
        restored_ids
    }

    /// 服务端持久化置顶：同步更新内存 `active` / `persisted`（扩展同簇）与 `history_db` 的 `pinned` 列。
    pub fn set_sessions_pinned(&self, seed_ids: &[String], pinned: bool) -> usize {
        let target_ids = self.resolve_cluster_ids(seed_ids, true, true);
        if target_ids.is_empty() {
            return 0;
        }
        let mut mem_hits: HashSet<String> = HashSet::new();
        {
            let mut guard = self.lock_inner();
            for sid in &target_ids {
                if let Some(act) = guard.active.get_mut(sid) {
                    act.pinned = pinned;
                    mem_hits.insert(sid.clone());
                }
                if let Some(rec) = guard.persisted.get_mut(sid) {
                    rec.pinned = pinned;
                    mem_hits.insert(sid.clone());
                    if let Some(ref db) = self.history_db {
                        db.upsert_session(Self::to_db_row(sid, rec));
                    }
                }
            }
            if self.history_db.is_none() && !mem_hits.is_empty() {
                self.persist_json_locked(&mut guard);
            }
        }

        if let Some(ref db) = self.history_db {
            let db_updated = db.set_sessions_pinned_sync(&target_ids, pinned);
            db_updated.max(mem_hits.len())
        } else {
            mem_hits.len()
        }
    }

    /// 永久物理删除会话（断开活跃连接 + 内存移除 + SQLite `DELETE FROM sessions`，可选连带删除关联 `tool_calls`）。
    pub fn purge_sessions(&self, seed_ids: &[String], delete_tool_calls: bool) -> usize {
        let resolved_ids = self.resolve_cluster_ids(seed_ids, true, false);
        if resolved_ids.is_empty() {
            return 0;
        }
        let mut mem_removed = 0usize;
        let final_ids: Vec<String> = {
            let mut guard = self.lock_inner();
            let seed_set: HashSet<String> = resolved_ids.into_iter().collect();
            let expanded = Self::expand_memory_cluster_locked(&guard, &seed_set, true, false);
            for sid in &expanded {
                let r_act = guard.active.remove(sid).is_some();
                let r_per = guard.persisted.remove(sid).is_some();
                guard.last_persisted_at.remove(sid);
                guard.restored_at.remove(sid);
                guard.resumed_logged.remove(sid);
                guard.target_binding_gen.remove(sid);
                if r_act || r_per {
                    mem_removed += 1;
                }
            }
            if self.history_db.is_none() && mem_removed > 0 {
                self.persist_json_locked(&mut guard);
            }
            expanded.into_iter().collect()
        };

        if let Some(ref db) = self.history_db {
            let db_deleted = db.purge_sessions_sync(&final_ids, delete_tool_calls);
            db_deleted.max(mem_removed)
        } else {
            mem_removed
        }
    }

    pub fn evict_archived_from_memory(&self, archived_ids: &[String]) {
        if archived_ids.is_empty() {
            return;
        }
        let mut guard = self.lock_inner();
        for sid in archived_ids {
            if !guard.active.contains_key(sid) {
                guard.persisted.remove(sid);
                guard.last_persisted_at.remove(sid);
                guard.restored_at.remove(sid);
                guard.resumed_logged.remove(sid);
                guard.target_binding_gen.remove(sid);
            }
        }
    }
}
