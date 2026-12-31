use std::collections::{HashMap, HashSet};

use rand::RngCore;

use super::types_store::{
    AUTH_CODE_TTL_MS, AuthorizedClientSummary, OAuthClient, OAuthProvider, OAuthStore,
    PairingStatus, RevokeAllResult,
};
use super::{now_ms, sha256_hex};

fn generate_pairing_pin() -> String {
    // 拒绝采样生成无偏 6 位数字验证码（000000..=999999）
    const LIMIT: u32 = 1_000_000;
    const THRESHOLD: u32 = (u32::MAX / LIMIT) * LIMIT;
    let mut buf = [0u8; 4];
    loop {
        rand::rngs::OsRng.fill_bytes(&mut buf);
        let n = u32::from_be_bytes(buf);
        if n < THRESHOLD {
            return format!("{:06}", n % LIMIT);
        }
    }
}

const DEFAULT_PAIRING_WINDOW_MS: u64 = 5 * 60 * 1000;
const ACTIVE_CLIENT_USE_WINDOW_MS: u64 = 10 * 60 * 1000;
const LAST_USED_PERSIST_INTERVAL_MS: u64 = 60_000;

pub(super) fn classify_client_usage(
    c: &OAuthClient,
    now: u64,
    active_access_tokens: usize,
    active_refresh_tokens: usize,
    has_pending_code: bool,
) -> (&'static str, String) {
    let has_active_token = active_access_tokens > 0 || active_refresh_tokens > 0;
    if has_active_token {
        if let Some(used_at) = c.last_used_at {
            // 兼容旧版 oauth-store.json：旧版在首次换取令牌时会写入一次 last_used_at ≈ created_at
            let legacy_only_issued = c.authorized_at.is_none()
                && used_at.saturating_sub(c.created_at) <= 2_000
                && now.saturating_sub(used_at) > 30_000;
            if legacy_only_issued {
                return ("never_used", "已完成配对授权，尚未发起过 MCP 调用".to_string());
            }
            if now.saturating_sub(used_at) <= ACTIVE_CLIENT_USE_WINDOW_MS {
                return ("in_use", "正在活跃通信".to_string());
            }
            return ("idle", "已配对闲置，凭证有效".to_string());
        }
        return ("never_used", "已完成配对授权，尚未发起过 MCP 调用".to_string());
    }

    if let Some(ref err) = c.last_error {
        return ("failed", err.clone());
    }
    if c.last_used_at.is_some() || c.authorized_at.is_some() {
        return ("expired", "访问与刷新令牌均已过期".to_string());
    }
    if has_pending_code {
        return ("never_used", "已批准授权码，等待客户端换取令牌".to_string());
    }
    if now.saturating_sub(c.created_at) <= AUTH_CODE_TTL_MS {
        return ("never_used", "刚完成客户端注册，等待浏览器授权".to_string());
    }
    ("failed", "注册后超时未完成令牌握手".to_string())
}

fn usage_state_priority(state: &str) -> u8 {
    match state {
        "in_use" => 0,
        "idle" => 1,
        "never_used" => 2,
        "expired" => 3,
        "failed" => 4,
        _ => 5,
    }
}

impl OAuthProvider {
    pub fn is_pairing_open(&self) -> bool {
        let now = now_ms();
        let Ok(mut state) = self.inner.lock() else {
            return false;
        };
        Self::expire_window_locked(&mut state, now);
        if state.forced_pairing_lock {
            return state.pairing_open_until.is_some();
        }
        let active_count = Self::active_client_ids_locked(&state, now).len();
        active_count == 0 || state.pairing_open_until.is_some()
    }

    pub fn pairing_status(&self) -> PairingStatus {
        let now = now_ms();
        let Ok(mut state) = self.inner.lock() else {
            return PairingStatus {
                locked: true,
                open_until: None,
                pairing_code: None,
                authorized_clients: 0,
            };
        };
        Self::expire_window_locked(&mut state, now);
        let authorized_clients = Self::active_client_ids_locked(&state, now).len();
        let open_until = state.pairing_open_until;
        let pairing_code = open_until.and_then(|_| state.pairing_code.clone());
        PairingStatus {
            locked: (authorized_clients > 0 || state.forced_pairing_lock) && open_until.is_none(),
            open_until,
            pairing_code,
            authorized_clients,
        }
    }

    pub fn open_pairing_window(&self, duration_ms: Option<u64>) -> PairingStatus {
        let now = now_ms();
        let dur = duration_ms.unwrap_or_else(|| {
            std::env::var("NEXUS_PAIRING_WINDOW_MS")
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .filter(|&n| n > 0)
                .unwrap_or(DEFAULT_PAIRING_WINDOW_MS)
        });
        if let Ok(mut state) = self.inner.lock() {
            state.pairing_open_until = Some(now + dur);
            state.pairing_code = Some(generate_pairing_pin());
            state.pairing_pin_failures = 0;
            state.consent_nonces.clear();
        }
        self.pairing_status()
    }

    pub fn lock_pairing(&self) -> PairingStatus {
        let now = now_ms();
        if let Ok(mut state) = self.inner.lock() {
            state.pairing_open_until = None;
            state.pairing_code = None;
            state.pairing_pin_failures = 0;
            state.consent_nonces.clear();
            state.forced_pairing_lock = true;
            if !state.store.pairing_locked {
                state.store.pairing_locked = true;
                self.persist_locked(&mut state, now);
            }
        }
        self.pairing_status()
    }

    pub fn list_authorized_clients(&self) -> Vec<AuthorizedClientSummary> {
        let now = now_ms();
        let Ok(state) = self.inner.lock() else {
            return Vec::new();
        };
        let mut access_counts: HashMap<&str, usize> = HashMap::new();
        for tok in state.store.access_tokens.values() {
            if tok.exp > now {
                *access_counts.entry(tok.client_id.as_str()).or_insert(0) += 1;
            }
        }
        let mut refresh_counts: HashMap<&str, usize> = HashMap::new();
        for tok in state.store.refresh_tokens.values() {
            if tok.exp > now {
                *refresh_counts.entry(tok.client_id.as_str()).or_insert(0) += 1;
            }
        }
        let mut pending_clients: HashSet<&str> = HashSet::new();
        for code in state.codes.values() {
            if code.exp > now {
                pending_clients.insert(code.client_id.as_str());
            }
        }

        let mut list: Vec<AuthorizedClientSummary> = state
            .store
            .clients
            .values()
            .map(|c| {
                let active_access_tokens =
                    access_counts.get(c.client_id.as_str()).copied().unwrap_or(0);
                let active_refresh_tokens =
                    refresh_counts.get(c.client_id.as_str()).copied().unwrap_or(0);
                let has_pending_code = pending_clients.contains(c.client_id.as_str());
                let (usage_state, state_detail) = classify_client_usage(
                    c,
                    now,
                    active_access_tokens,
                    active_refresh_tokens,
                    has_pending_code,
                );
                AuthorizedClientSummary {
                    client_id: c.client_id.clone(),
                    client_name: c.client_name.clone(),
                    redirect_uris: c.redirect_uris.clone(),
                    created_at: c.created_at,
                    authorized_at: c.authorized_at,
                    last_used_at: c.last_used_at,
                    has_active_token: active_access_tokens > 0 || active_refresh_tokens > 0,
                    active_access_tokens,
                    active_refresh_tokens,
                    has_pending_code,
                    last_error: c.last_error.clone(),
                    last_error_at: c.last_error_at,
                    usage_state,
                    state_detail,
                }
            })
            .collect();
        list.sort_by(|a, b| {
            usage_state_priority(a.usage_state)
                .cmp(&usage_state_priority(b.usage_state))
                .then_with(|| {
                    b.last_used_at
                        .unwrap_or(b.created_at)
                        .cmp(&a.last_used_at.unwrap_or(a.created_at))
                })
        });
        list
    }

    pub fn prune_inactive_clients(&self) -> usize {
        let now = now_ms();
        let Ok(mut state) = self.inner.lock() else {
            return 0;
        };
        let mut active_ids: HashSet<String> = HashSet::new();
        for tok in state
            .store
            .access_tokens
            .values()
            .chain(state.store.refresh_tokens.values())
        {
            if tok.exp > now {
                active_ids.insert(tok.client_id.clone());
            }
        }
        let mut pending_ids: HashSet<String> = HashSet::new();
        for code in state.codes.values() {
            if code.exp > now {
                pending_ids.insert(code.client_id.clone());
            }
        }

        let removable: Vec<String> = state
            .store
            .clients
            .values()
            .filter(|c| {
                let has_tok = active_ids.contains(&c.client_id);
                let has_code = pending_ids.contains(&c.client_id);
                let (st, _) = classify_client_usage(
                    c,
                    now,
                    usize::from(has_tok),
                    0,
                    has_code,
                );
                matches!(st, "failed" | "expired")
            })
            .map(|c| c.client_id.clone())
            .collect();

        if removable.is_empty() {
            return 0;
        }
        let removed_set: HashSet<&str> = removable.iter().map(String::as_str).collect();
        state
            .store
            .clients
            .retain(|cid, _| !removed_set.contains(cid.as_str()));
        state
            .store
            .access_tokens
            .retain(|_, v| !removed_set.contains(v.client_id.as_str()));
        state
            .store
            .refresh_tokens
            .retain(|_, v| !removed_set.contains(v.client_id.as_str()));
        state
            .store
            .refresh_grace
            .retain(|_, v| !removed_set.contains(v.client_id.as_str()));
        state
            .codes
            .retain(|_, v| !removed_set.contains(v.client_id.as_str()));
        state
            .refresh_grace
            .retain(|_, v| !removed_set.contains(v.client_id.as_str()));
        for cid in &removable {
            state.last_used_persisted_at.remove(cid);
        }
        self.persist_locked(&mut state, now);
        removable.len()
    }

    pub fn revoke_client(&self, client_id: &str) -> bool {
        let trimmed = client_id.trim();
        if trimmed.is_empty() {
            return false;
        }
        let now = now_ms();
        let Ok(mut state) = self.inner.lock() else {
            return false;
        };
        if state.store.clients.remove(trimmed).is_none() {
            return false;
        }
        state.store.access_tokens.retain(|_, v| v.client_id != trimmed);
        state
            .store
            .refresh_tokens
            .retain(|_, v| v.client_id != trimmed);
        state
            .store
            .refresh_grace
            .retain(|_, v| v.client_id != trimmed);
        state.codes.retain(|_, v| v.client_id != trimmed);
        state.refresh_grace.retain(|_, v| v.client_id != trimmed);
        state.last_used_persisted_at.remove(trimmed);
        self.persist_locked(&mut state, now);
        true
    }

    pub fn revoke_all(&self) -> RevokeAllResult {
        let now = now_ms();
        let Ok(mut state) = self.inner.lock() else {
            return RevokeAllResult {
                revoked_clients: 0,
                revoked_tokens: 0,
                revoked_codes: 0,
            };
        };
        let revoked_clients = state.store.clients.len();
        let revoked_tokens = state.store.access_tokens.len() + state.store.refresh_tokens.len();
        let revoked_codes = state.codes.len();

        state.store = OAuthStore::default();
        state.store.pairing_locked = true;
        state.codes.clear();
        state.consent_nonces.clear();
        state.refresh_grace.clear();
        state.last_used_persisted_at.clear();
        state.pairing_open_until = None;
        state.pairing_code = None;
        state.pairing_pin_failures = 0;
        state.forced_pairing_lock = true;
        self.persist_locked(&mut state, now);
        RevokeAllResult {
            revoked_clients,
            revoked_tokens,
            revoked_codes,
        }
    }

    pub fn validate_access_token(&self, approval_secret: &str, token: &str) -> bool {
        if approval_secret.is_empty() || token.is_empty() {
            return false;
        }
        let now = now_ms();
        let key = sha256_hex(token);
        let Ok(mut state) = self.inner.lock() else {
            return false;
        };
        let Some(client_id) = state
            .store
            .access_tokens
            .get(&key)
            .filter(|entry| entry.exp > now)
            .map(|entry| entry.client_id.clone())
        else {
            return false;
        };
        if let Some(client) = state.store.clients.get_mut(&client_id) {
            client.last_used_at = Some(now);
            client.last_error = None;
            client.last_error_at = None;
            let should_persist = state
                .last_used_persisted_at
                .get(&client_id)
                .is_none_or(|&prev| now.saturating_sub(prev) >= LAST_USED_PERSIST_INTERVAL_MS);
            if should_persist {
                state.last_used_persisted_at.insert(client_id, now);
                self.persist_locked(&mut state, now);
            }
            return true;
        }
        false
    }
}
