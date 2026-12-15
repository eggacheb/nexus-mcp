//! 会话列表汇聚、空壳探测连接过滤、空闲降级、关闭留存与全量吊销生命周期管理。

use std::collections::{HashMap, HashSet};

use crate::oauth::now_ms;

use super::{
    IDLE_SESSION_MS, PersistedSessionRecord, RECENT_ACTIVE_MS, SessionRegistry, SessionSummary,
    has_meaningful_identity,
};

impl SessionRegistry {
    pub fn close_session(&self, sid: &str) -> bool {
        let trimmed = sid.trim();
        if trimmed.is_empty() {
            return false;
        }
        let now = now_ms();
        let Ok(mut guard) = self.inner.lock() else {
            return false;
        };
        let ttl_ms = guard.ttl_ms;
        let removed_active = guard.active.remove(trimmed);
        let existing_persisted = guard.persisted.get(trimmed).cloned();
        if removed_active.is_none()
            && !existing_persisted
                .as_ref()
                .is_some_and(|r| now.saturating_sub(r.last_seen) <= ttl_ms)
        {
            return false;
        }

        let (created_at, tool_calls, target_id, client_name, meta) =
            if let Some(act) = removed_active {
                (
                    act.created_at,
                    act.tool_call_count,
                    act.target_id,
                    act.client_name,
                    act.meta,
                )
            } else if let Some(rec) = existing_persisted {
                (
                    rec.created_at.unwrap_or(rec.last_seen),
                    rec.tool_call_count,
                    rec.target_id,
                    rec.client_name,
                    rec.meta,
                )
            } else {
                return false;
            };

        guard.resumed_logged.remove(trimmed);
        if has_meaningful_identity(&meta, &target_id, tool_calls) {
            let rec = PersistedSessionRecord {
                created_at: Some(created_at),
                last_seen: now,
                status: "ended".to_string(),
                resumable: false,
                tool_call_count: tool_calls,
                target_id,
                client_name,
                meta,
            };
            guard.persisted.insert(trimmed.to_string(), rec.clone());
            self.sync_single_record_locked(&mut guard, trimmed, &rec, true);
        } else {
            guard.persisted.remove(trimmed);
            guard.last_persisted_at.remove(trimmed);
            self.delete_single_record_locked(&mut guard, trimmed);
        }
        true
    }

    pub fn terminate_session(&self, sid: &str) -> bool {
        let trimmed = sid.trim();
        if trimmed.is_empty() {
            return false;
        }
        let now = now_ms();
        let Ok(mut guard) = self.inner.lock() else {
            return false;
        };
        let ttl_ms = guard.ttl_ms;
        let removed_active = guard.active.remove(trimmed).is_some();
        let had_valid_persisted = guard
            .persisted
            .remove(trimmed)
            .is_some_and(|r| now.saturating_sub(r.last_seen) <= ttl_ms);
        guard.last_persisted_at.remove(trimmed);
        guard.resumed_logged.remove(trimmed);
        if removed_active || had_valid_persisted {
            self.delete_single_record_locked(&mut guard, trimmed);
            true
        } else {
            false
        }
    }

    pub fn list_sessions(&self) -> Vec<SessionSummary> {
        let now = now_ms();
        let Ok(guard) = self.inner.lock() else {
            return Vec::new();
        };
        let ttl_ms = guard.ttl_ms;
        let mut by_id: HashMap<String, SessionSummary> = HashMap::new();

        for (sid, rec) in &guard.persisted {
            if now.saturating_sub(rec.last_seen) > ttl_ms {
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
            let target_id = act
                .and_then(|a| a.target_id.clone())
                .or_else(|| rec.target_id.clone());
            let client_name = act
                .and_then(|a| a.client_name.clone())
                .or_else(|| rec.client_name.clone());
            let meta = act.map(|a| a.meta.clone()).unwrap_or_else(|| rec.meta.clone());

            if !has_meaningful_identity(&meta, &target_id, tool_call_count) {
                let is_probe_client = client_name
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case("mcp"));
                if rec.status == "ended"
                    || (is_probe_client && now.saturating_sub(created_at) > 10_000)
                    || (act.is_none() && now.saturating_sub(last_seen) > 30_000)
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
                    target_id,
                    client_name,
                    meta,
                },
            );
        }

        for (sid, act) in &guard.active {
            if !has_meaningful_identity(&act.meta, &act.target_id, act.tool_call_count)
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
                target_id: act.target_id.clone(),
                client_name: act.client_name.clone(),
                meta: act.meta.clone(),
            });
        }

        let mut list: Vec<SessionSummary> = by_id.into_values().collect();
        list.sort_by_key(|a| std::cmp::Reverse(a.last_seen));
        list
    }

    pub fn prune_inactive(&self) -> usize {
        let now = now_ms();
        let Ok(mut guard) = self.inner.lock() else {
            return 0;
        };
        let active_keys: HashSet<String> = guard.active.keys().cloned().collect();
        let mut to_delete = Vec::new();
        for (sid, rec) in &guard.persisted {
            let is_recent = active_keys.contains(sid)
                || (rec.last_seen >= self.booted_at_ms
                    && now.saturating_sub(rec.last_seen) <= RECENT_ACTIVE_MS);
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
        if let Ok(mut guard) = self.inner.lock() {
            let active_keys: HashSet<String> = guard.active.keys().cloned().collect();
            guard.persisted.retain(|sid, rec| {
                active_keys.contains(sid)
                    || (rec.resumable
                        && rec.status != "ended"
                        && rec.last_seen >= self.booted_at_ms
                        && now.saturating_sub(rec.last_seen) <= RECENT_ACTIVE_MS)
            });
            let retained: HashSet<String> = guard.persisted.keys().cloned().collect();
            guard
                .last_persisted_at
                .retain(|sid, _| retained.contains(sid));
        }
    }

    pub fn sync_retention_cutoff(&self, retention_days: u32) {
        if retention_days == 0 {
            return;
        }
        let cutoff = now_ms().saturating_sub((retention_days as u64).saturating_mul(86_400_000));
        if let Ok(mut guard) = self.inner.lock() {
            let active_keys: HashSet<String> = guard.active.keys().cloned().collect();
            guard
                .persisted
                .retain(|sid, rec| active_keys.contains(sid) || rec.last_seen >= cutoff);
            let retained: HashSet<String> = guard.persisted.keys().cloned().collect();
            guard
                .last_persisted_at
                .retain(|sid, _| retained.contains(sid));
        }
    }

    pub fn sweep_idle(&self) {
        let now = now_ms();
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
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
                rec.status = "dormant".to_string();
                Some(rec.clone())
            } else {
                None
            };
            if let Some(cloned) = updated {
                self.sync_single_record_locked(&mut guard, &sid, &cloned, true);
            }
        }
        let before = guard.persisted.len();
        guard
            .persisted
            .retain(|_, rec| now.saturating_sub(rec.last_seen) <= ttl_ms);
        if guard.persisted.len() != before && self.history_db.is_none() {
            self.persist_json_locked(&mut guard);
        }
    }

    pub fn flush_and_release_active(&self) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        let active_ids: Vec<String> = guard.active.keys().cloned().collect();
        for sid in active_ids {
            if let Some(act) = guard.active.remove(&sid) {
                let rec = PersistedSessionRecord {
                    created_at: Some(act.created_at),
                    last_seen: act.last_seen,
                    status: "dormant".to_string(),
                    resumable: true,
                    tool_call_count: act.tool_call_count,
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
        let Ok(mut guard) = self.inner.lock() else {
            return 0;
        };
        let closed = guard.active.len();
        guard.active.clear();
        guard.persisted.clear();
        guard.last_persisted_at.clear();
        guard.resumed_logged.clear();
        if let Some(ref db) = self.history_db {
            db.delete_all_sessions();
        } else {
            self.persist_json_locked(&mut guard);
        }
        closed
    }
}
