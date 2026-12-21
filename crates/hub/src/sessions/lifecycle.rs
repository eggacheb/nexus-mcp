//! 会话列表汇聚（严格排除归档会话）、已鉴权会话重连、关闭留存（不删库）与空闲降级及容量上限管理。

use std::collections::{HashMap, HashSet};

use tokio::sync::broadcast;

use crate::oauth::now_ms;

use super::{
    ActiveSession, CONTROL_FLUSH_TIMEOUT, IDLE_SESSION_MS, MAX_ACTIVE_SESSIONS,
    MAX_PERSISTED_SESSIONS, PersistedSessionRecord, RECENT_ACTIVE_MS, RegistryInner,
    SessionRegistry, SessionSummary, SessionWebMeta, has_meaningful_identity,
    is_valid_session_token,
};

impl SessionRegistry {
    pub(super) fn enforce_active_bound_locked(
        &self,
        guard: &mut RegistryInner,
        keep_sid: Option<&str>,
    ) {
        if guard.active.len() <= MAX_ACTIVE_SESSIONS {
            return;
        }
        let to_evict = guard.active.len() - MAX_ACTIVE_SESSIONS;
        let mut candidates: Vec<(bool, u64, String)> = guard
            .active
            .iter()
            .filter(|(k, _)| keep_sid != Some(k.as_str()))
            .map(|(k, a)| (a.pinned, a.last_seen, k.clone()))
            .collect();
        candidates.sort_by_key(|(pinned, last_seen, _)| (*pinned, *last_seen));
        for (_, _, evict_sid) in candidates.into_iter().take(to_evict) {
            guard.active.remove(&evict_sid);
            let updated = if let Some(rec) = guard.persisted.get_mut(&evict_sid) {
                if rec.status != "archived" && rec.status != "ended" {
                    rec.status = "dormant".to_string();
                }
                Some(rec.clone())
            } else {
                None
            };
            if let Some(cloned) = updated {
                self.sync_single_record_locked(guard, &evict_sid, &cloned, true);
            }
        }
    }

    pub(super) fn enforce_persisted_bound_locked(
        &self,
        guard: &mut RegistryInner,
        keep_sid: Option<&str>,
    ) {
        if guard.persisted.len() <= MAX_PERSISTED_SESSIONS {
            return;
        }
        let to_evict = guard.persisted.len() - MAX_PERSISTED_SESSIONS;
        let mut candidates: Vec<(bool, bool, u64, String)> = guard
            .persisted
            .iter()
            .filter(|(k, _)| keep_sid != Some(k.as_str()))
            .map(|(k, r)| {
                let is_active = guard.active.contains_key(k);
                (is_active, r.pinned, r.last_seen, k.clone())
            })
            .collect();
        candidates.sort_by_key(|(is_active, pinned, last_seen, _)| (*is_active, *pinned, *last_seen));
        for (_, _, _, evict_sid) in candidates.into_iter().take(to_evict) {
            guard.persisted.remove(&evict_sid);
            guard.last_persisted_at.remove(&evict_sid);
            guard.restored_at.remove(&evict_sid);
            guard.resumed_logged.remove(&evict_sid);
            guard.target_binding_gen.remove(&evict_sid);
        }
    }

    fn touch_active_locked(&self, guard: &mut RegistryInner, sid: &str, now: u64) {
        if let Some(act) = guard.active.get_mut(sid) {
            act.last_seen = now;
            let rec = PersistedSessionRecord {
                created_at: Some(act.created_at),
                last_seen: now,
                status: "active".to_string(),
                resumable: true,
                tool_call_count: act.tool_call_count,
                pinned: act.pinned,
                archived_at: None,
                target_id: act.target_id.clone(),
                client_name: act.client_name.clone(),
                meta: act.meta.clone(),
            };
            guard.persisted.insert(sid.to_string(), rec.clone());
            self.sync_single_record_locked(guard, sid, &rec, false);
        }
    }

    fn activate_record_locked(
        &self,
        guard: &mut RegistryInner,
        sid: &str,
        existing: PersistedSessionRecord,
        now: u64,
    ) {
        let created_at = existing.created_at.unwrap_or(now);
        let (sse_tx, _) = broadcast::channel(32);
        guard.active.insert(
            sid.to_string(),
            ActiveSession {
                created_at,
                last_seen: now,
                tool_call_count: existing.tool_call_count,
                pinned: existing.pinned,
                target_id: existing.target_id.clone(),
                default_target_bound: false,
                client_name: existing.client_name.clone(),
                meta: existing.meta.clone(),
                sse_tx,
            },
        );
        let rec = PersistedSessionRecord {
            created_at: Some(created_at),
            last_seen: now,
            status: "active".to_string(),
            resumable: true,
            tool_call_count: existing.tool_call_count,
            pinned: existing.pinned,
            archived_at: None,
            target_id: existing.target_id,
            client_name: existing.client_name,
            meta: existing.meta,
        };
        guard.persisted.insert(sid.to_string(), rec.clone());
        self.enforce_active_bound_locked(guard, Some(sid));
        self.enforce_persisted_bound_locked(guard, Some(sid));
        self.sync_single_record_locked(guard, sid, &rec, true);
    }

    /// 已鉴权 `POST /mcp` 会话重水合：
    /// 拒绝复活已明确结束（`ended` / `resumable == false`）或已归档（`archived`）的历史会话，
    /// 避免旧凭据或残留 `Mcp-Session-Id` 级联解档已归档会话簇；对未曾落盘的合法连接池会话则按容量上限创建新会话。
    pub fn rehydrate_or_create_http(&self, sid: &str) -> bool {
        let trimmed = sid.trim();
        if !is_valid_session_token(trimmed) {
            return false;
        }
        let now = now_ms();

        {
            let mut guard = self.lock_inner();
            if guard.active.contains_key(trimmed) {
                self.touch_active_locked(&mut guard, trimmed, now);
                return true;
            }
            if let Some(existing) = guard.persisted.get(trimmed).cloned() {
                if existing.status == "ended"
                    || existing.status == "archived"
                    || existing.archived_at.is_some()
                    || !existing.resumable
                {
                    return false;
                }
                self.activate_record_locked(&mut guard, trimmed, existing, now);
                return true;
            }
        }

        // 内存未命中：查询 SQLite history.db，核验是否为已结束或已归档会话
        let db_hit = self.history_db.as_ref().and_then(|db| {
            db.flush_sync(CONTROL_FLUSH_TIMEOUT);
            db.get_session_by_id(trimmed)
        });

        let mut guard = self.lock_inner();
        if guard.active.contains_key(trimmed) {
            self.touch_active_locked(&mut guard, trimmed, now);
            return true;
        }
        if let Some(mut existing) = guard.persisted.get(trimmed).cloned() {
            let blocked_mem = existing.status == "ended"
                || existing.status == "archived"
                || existing.archived_at.is_some()
                || !existing.resumable;
            let blocked_db = db_hit.as_ref().is_some_and(|row| {
                row.status == "ended"
                    || row.status == "archived"
                    || row.archived_at.is_some()
                    || !row.resumable
            });
            if blocked_mem || blocked_db {
                return false;
            }
            if let Some(ref row) = db_hit {
                existing.created_at = Some(
                    existing
                        .created_at
                        .map_or(row.created_at, |c| c.min(row.created_at)),
                );
                existing.tool_call_count = existing.tool_call_count.max(row.tool_call_count);
            }
            self.activate_record_locked(&mut guard, trimmed, existing, now);
            return true;
        }

        let seed_rec = if let Some(row) = db_hit {
            if row.status == "ended"
                || row.status == "archived"
                || row.archived_at.is_some()
                || !row.resumable
            {
                return false;
            }
            PersistedSessionRecord {
                created_at: Some(row.created_at),
                last_seen: now,
                status: "active".to_string(),
                resumable: true,
                tool_call_count: row.tool_call_count,
                pinned: row.pinned,
                archived_at: None,
                target_id: row.target_id,
                client_name: row.client_name.or_else(|| Some("Gemini".to_string())),
                meta: row.meta,
            }
        } else {
            PersistedSessionRecord {
                created_at: Some(now),
                last_seen: now,
                status: "active".to_string(),
                resumable: true,
                tool_call_count: 0,
                pinned: false,
                archived_at: None,
                target_id: None,
                client_name: Some("Gemini".to_string()),
                meta: SessionWebMeta::default(),
            }
        };

        self.activate_record_locked(&mut guard, trimmed, seed_rec, now);
        true
    }

    pub fn rehydrate_authenticated_session(&self, sid: &str) -> bool {
        self.rehydrate_or_create_http(sid)
    }

    /// 仅当 `sid` 当前处于活跃表时单锁原子关闭并返回 `true`（杜绝 TOCTOU 竞态）。
    pub fn close_active_session(&self, sid: &str) -> bool {
        self.close_session_inner(sid, true)
    }

    /// 终止活跃连接但保留历史记录（`status = "ended", resumable = false`，绝不调用 `delete_session` 删库）。
    pub fn close_session(&self, sid: &str) -> bool {
        self.close_session_inner(sid, false)
    }

    fn close_session_inner(&self, sid: &str, active_only: bool) -> bool {
        let trimmed = sid.trim();
        if trimmed.is_empty() {
            return false;
        }
        let now = now_ms();
        let need_db_check = {
            let mut guard = self.lock_inner();
            let removed_active = guard.active.remove(trimmed);
            if active_only && removed_active.is_none() {
                return false;
            }
            let existing_persisted = guard.persisted.get(trimmed).cloned();

            if removed_active.is_none() && existing_persisted.is_none() {
                self.history_db.is_some()
            } else {
                let (
                    created_at,
                    last_seen,
                    tool_calls,
                    pinned,
                    archived_at,
                    cur_status,
                    target_id,
                    client_name,
                    meta,
                ) = if let Some(act) = removed_active {
                    (
                        act.created_at,
                        now,
                        act.tool_call_count,
                        act.pinned,
                        None,
                        "ended".to_string(),
                        act.target_id,
                        act.client_name,
                        act.meta,
                    )
                } else if let Some(rec) = existing_persisted {
                    let next_status = if rec.status == "archived" {
                        "archived".to_string()
                    } else {
                        "ended".to_string()
                    };
                    (
                        rec.created_at.unwrap_or(rec.last_seen),
                        rec.last_seen,
                        rec.tool_call_count,
                        rec.pinned,
                        rec.archived_at,
                        next_status,
                        rec.target_id,
                        rec.client_name,
                        rec.meta,
                    )
                } else {
                    return false;
                };

                guard.resumed_logged.remove(trimmed);
                let rec = PersistedSessionRecord {
                    created_at: Some(created_at),
                    last_seen,
                    status: cur_status.clone(),
                    resumable: false,
                    tool_call_count: tool_calls,
                    pinned,
                    archived_at,
                    target_id,
                    client_name,
                    meta,
                };
                if cur_status != "archived" || self.history_db.is_none() {
                    guard.persisted.insert(trimmed.to_string(), rec.clone());
                }
                self.sync_single_record_locked(&mut guard, trimmed, &rec, true);
                return true;
            }
        };

        if need_db_check
            && let Some(ref db) = self.history_db
        {
            db.flush_sync(CONTROL_FLUSH_TIMEOUT);
            if let Some(mut row) = db.get_session_by_id(trimmed) {
                if row.status != "archived" {
                    row.status = "ended".to_string();
                }
                row.resumable = false;
                db.upsert_session(row);
                db.flush_sync(CONTROL_FLUSH_TIMEOUT);
                return true;
            }
        }

        false
    }

    pub fn terminate_session(&self, sid: &str) -> bool {
        self.purge_sessions(&[sid.to_string()], false) > 0
    }

    pub fn list_summaries(&self) -> Vec<SessionSummary> {
        self.list_sessions()
    }

    /// 列出工作区会话（严格过滤 `status == "archived"`，按 `pinned DESC, active DESC, last_seen DESC` 排序）。
    pub fn list_sessions(&self) -> Vec<SessionSummary> {
        let now = now_ms();
        let guard = self.lock_inner();
        let ttl_ms = guard.ttl_ms;
        let mut by_id: HashMap<String, SessionSummary> = HashMap::new();

        for (sid, rec) in &guard.persisted {
            if rec.status == "archived" {
                continue;
            }
            let eff_seen = guard.effective_retention_ts(sid, rec.last_seen);
            if !rec.pinned && now.saturating_sub(eff_seen) > ttl_ms {
                continue;
            }
            let act = guard.active.get(sid);
            let created_at = act
                .map(|a| a.created_at)
                .or(rec.created_at)
                .unwrap_or(rec.last_seen);
            let last_seen = act
                .map(|a| a.last_seen.max(rec.last_seen))
                .unwrap_or(rec.last_seen);
            let tool_call_count = act
                .map(|a| a.tool_call_count.max(rec.tool_call_count))
                .unwrap_or(rec.tool_call_count);
            let pinned = act.map(|a| a.pinned).unwrap_or(rec.pinned);
            let target_id = act
                .and_then(|a| a.target_id.clone())
                .or_else(|| rec.target_id.clone());
            let client_name = act
                .and_then(|a| a.client_name.clone())
                .or_else(|| rec.client_name.clone());
            let meta = act.map(|a| a.meta.clone()).unwrap_or_else(|| rec.meta.clone());

            if !pinned && !has_meaningful_identity(&meta, &target_id, tool_call_count) {
                let is_probe_client = client_name
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case("mcp"));
                let probe_seen = last_seen.max(eff_seen);
                if rec.status == "ended"
                    || (is_probe_client && now.saturating_sub(created_at) > 10_000)
                    || (act.is_none() && now.saturating_sub(probe_seen) > 30_000)
                {
                    continue;
                }
            }

            let is_live = act.is_some()
                || (rec.resumable
                    && rec.status != "ended"
                    && last_seen >= self.booted_at_ms
                    && now.saturating_sub(last_seen) <= RECENT_ACTIVE_MS);
            let status_str = if act.is_some() {
                "active".to_string()
            } else {
                rec.status.clone()
            };

            by_id.insert(
                sid.clone(),
                SessionSummary {
                    session_id: sid.clone(),
                    active: is_live,
                    created_at,
                    last_seen,
                    tool_call_count,
                    status: Some(status_str),
                    pinned,
                    archived_at: None,
                    target_id,
                    client_name,
                    meta,
                },
            );
        }

        for (sid, act) in &guard.active {
            if !act.pinned
                && !has_meaningful_identity(&act.meta, &act.target_id, act.tool_call_count)
                && act
                    .client_name
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case("mcp"))
                && now.saturating_sub(act.created_at) > 10_000
            {
                continue;
            }
            by_id.entry(sid.clone()).or_insert_with(|| SessionSummary {
                session_id: sid.clone(),
                active: true,
                created_at: act.created_at,
                last_seen: act.last_seen,
                tool_call_count: act.tool_call_count,
                status: Some("active".to_string()),
                pinned: act.pinned,
                archived_at: None,
                target_id: act.target_id.clone(),
                client_name: act.client_name.clone(),
                meta: act.meta.clone(),
            });
        }

        let mut list: Vec<SessionSummary> = by_id.into_values().collect();
        list.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| b.active.cmp(&a.active))
                .then_with(|| b.last_seen.cmp(&a.last_seen))
        });
        list
    }

    pub fn live_session_ids(&self) -> HashSet<String> {
        let now = now_ms();
        let guard = self.lock_inner();
        let mut live: HashSet<String> = guard.active.keys().cloned().collect();
        for (sid, rec) in &guard.persisted {
            if rec.status != "archived"
                && rec.status != "ended"
                && rec.resumable
                && rec.last_seen >= self.booted_at_ms
                && now.saturating_sub(rec.last_seen) <= RECENT_ACTIVE_MS
            {
                live.insert(sid.clone());
            }
        }
        live
    }

    pub fn prune_inactive(&self) -> usize {
        let now = now_ms();
        let mut guard = self.lock_inner();
        let active_keys: HashSet<String> = guard.active.keys().cloned().collect();
        let mut to_delete = Vec::new();
        for (sid, rec) in &guard.persisted {
            if rec.pinned || rec.status == "archived" {
                continue;
            }
            let eff_seen = guard.effective_retention_ts(sid, rec.last_seen);
            let is_recent = active_keys.contains(sid)
                || (eff_seen >= self.booted_at_ms
                    && now.saturating_sub(eff_seen) <= RECENT_ACTIVE_MS);
            if !is_recent
                && !has_meaningful_identity(&rec.meta, &rec.target_id, rec.tool_call_count)
            {
                to_delete.push(sid.clone());
            }
        }
        let removed = to_delete.len();
        for sid in &to_delete {
            guard.persisted.remove(sid);
            guard.last_persisted_at.remove(sid);
            guard.restored_at.remove(sid);
            guard.resumed_logged.remove(sid);
            guard.target_binding_gen.remove(sid);
            if let Some(ref db) = self.history_db {
                db.delete_session(sid);
            }
        }
        if removed > 0 && self.history_db.is_none() {
            self.persist_json_locked(&mut guard);
        }
        removed
    }

    pub fn drop_inactive_from_memory(&self) {
        let now = now_ms();
        let mut guard = self.lock_inner();
        let active_keys: HashSet<String> = guard.active.keys().cloned().collect();
        let RegistryInner {
            ref mut persisted,
            ref mut last_persisted_at,
            ref mut restored_at,
            ref mut target_binding_gen,
            ..
        } = *guard;
        persisted.retain(|sid, rec| {
            rec.pinned
                || active_keys.contains(sid)
                || (rec.resumable
                    && rec.status != "ended"
                    && rec.status != "archived"
                    && rec.last_seen >= self.booted_at_ms
                    && now.saturating_sub(rec.last_seen) <= RECENT_ACTIVE_MS)
        });
        last_persisted_at.retain(|sid, _| persisted.contains_key(sid));
        restored_at.retain(|sid, _| persisted.contains_key(sid));
        target_binding_gen.retain(|sid, _| persisted.contains_key(sid));
    }

    pub fn sync_retention_cutoff(&self, retention_days: u32) {
        if retention_days == 0 {
            return;
        }
        let cutoff = now_ms().saturating_sub((retention_days as u64).saturating_mul(86_400_000));
        let mut guard = self.lock_inner();
        let active_keys: HashSet<String> = guard.active.keys().cloned().collect();
        let RegistryInner {
            ref mut persisted,
            ref mut last_persisted_at,
            ref mut restored_at,
            ref mut target_binding_gen,
            ..
        } = *guard;
        persisted.retain(|sid, rec| {
            let eff_seen = restored_at
                .get(sid)
                .copied()
                .map_or(rec.last_seen, |t| rec.last_seen.max(t));
            rec.pinned || active_keys.contains(sid) || eff_seen >= cutoff
        });
        last_persisted_at.retain(|sid, _| persisted.contains_key(sid));
        restored_at.retain(|sid, _| persisted.contains_key(sid));
        target_binding_gen.retain(|sid, _| persisted.contains_key(sid));
    }

    pub fn sweep_idle(&self) {
        let now = now_ms();
        let mut guard = self.lock_inner();
        let ttl_ms = guard.ttl_ms;
        let mut demoted = Vec::new();
        guard.active.retain(|sid, act| {
            let keep = now.saturating_sub(act.last_seen) <= IDLE_SESSION_MS;
            if !keep {
                demoted.push(sid.clone());
            }
            keep
        });
        for sid in demoted {
            let updated = if let Some(rec) = guard.persisted.get_mut(&sid) {
                if rec.status != "archived" {
                    rec.status = "dormant".to_string();
                }
                Some(rec.clone())
            } else {
                None
            };
            if let Some(cloned) = updated {
                self.sync_single_record_locked(&mut guard, &sid, &cloned, true);
            }
        }
        let before = guard.persisted.len();
        {
            let RegistryInner {
                ref mut persisted,
                ref mut last_persisted_at,
                ref mut restored_at,
                ref mut target_binding_gen,
                ..
            } = *guard;
            persisted.retain(|sid, rec| {
                let eff_seen = restored_at
                    .get(sid)
                    .copied()
                    .map_or(rec.last_seen, |t| rec.last_seen.max(t));
                rec.pinned || now.saturating_sub(eff_seen) <= ttl_ms
            });
            last_persisted_at.retain(|sid, _| persisted.contains_key(sid));
            restored_at.retain(|sid, _| persisted.contains_key(sid));
            target_binding_gen.retain(|sid, _| persisted.contains_key(sid));
        }
        if guard.persisted.len() != before && self.history_db.is_none() {
            self.persist_json_locked(&mut guard);
        }
    }

    pub fn flush_and_release_active(&self) {
        let mut guard = self.lock_inner();
        let active_ids: Vec<String> = guard.active.keys().cloned().collect();
        for sid in active_ids {
            if let Some(act) = guard.active.remove(&sid) {
                let rec = PersistedSessionRecord {
                    created_at: Some(act.created_at),
                    last_seen: act.last_seen,
                    status: "dormant".to_string(),
                    resumable: true,
                    tool_call_count: act.tool_call_count,
                    pinned: act.pinned,
                    archived_at: None,
                    target_id: act.target_id,
                    client_name: act.client_name,
                    meta: act.meta,
                };
                guard.persisted.insert(sid.clone(), rec.clone());
                if let Some(ref db) = self.history_db {
                    db.upsert_session(Self::to_db_row(&sid, &rec));
                }
            }
        }
        if self.history_db.is_none() {
            self.persist_json_locked(&mut guard);
        }
    }

    pub fn revoke_all(&self) -> usize {
        let mut guard = self.lock_inner();
        let closed = guard.active.len();
        guard.active.clear();
        guard.persisted.clear();
        guard.last_persisted_at.clear();
        guard.restored_at.clear();
        guard.resumed_logged.clear();
        guard.target_binding_gen.clear();
        if let Some(ref db) = self.history_db {
            db.delete_all_sessions();
        } else {
            self.persist_json_locked(&mut guard);
        }
        closed
    }
}
