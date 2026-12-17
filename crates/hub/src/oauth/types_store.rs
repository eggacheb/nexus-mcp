use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::write_private_file_atomic;

use super::{random_token_b64url, sha256_hex};

const ACCESS_TOKEN_TTL_MS: u64 = 60 * 60 * 1000;
const REFRESH_TOKEN_TTL_MS: u64 = 30 * 24 * 60 * 60 * 1000;
pub(super) const AUTH_CODE_TTL_MS: u64 = 5 * 60 * 1000;
const DEFAULT_MAX_CLIENTS: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthClient {
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret_hash: Option<String>,
    pub token_endpoint_auth_method: String,
    pub redirect_uris: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_name: Option<String>,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorized_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredToken {
    pub client_id: String,
    pub exp: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OAuthStore {
    #[serde(default)]
    pub(super) clients: BTreeMap<String, OAuthClient>,
    #[serde(default)]
    pub(super) access_tokens: BTreeMap<String, StoredToken>,
    #[serde(default)]
    pub(super) refresh_tokens: BTreeMap<String, StoredToken>,
}

#[derive(Debug, Clone)]
pub(super) struct PendingCode {
    pub(super) client_id: String,
    pub(super) redirect_uri: String,
    pub(super) code_challenge: String,
    pub(super) exp: u64,
}

#[derive(Debug, Clone)]
pub(super) struct RefreshGraceEntry {
    pub(super) client_id: String,
    pub(super) expires_at: u64,
    pub(super) response: Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingStatus {
    pub locked: bool,
    pub open_until: Option<u64>,
    pub authorized_clients: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RevokeAllResult {
    pub revoked_clients: usize,
    pub revoked_tokens: usize,
    pub revoked_codes: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthorizedClientSummary {
    pub client_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_name: Option<String>,
    pub redirect_uris: Vec<String>,
    pub created_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authorized_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<u64>,
    pub has_active_token: bool,
    pub active_access_tokens: usize,
    pub active_refresh_tokens: usize,
    pub has_pending_code: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error_at: Option<u64>,
    pub usage_state: &'static str,
    pub state_detail: String,
}

pub(super) struct OAuthInner {
    pub(super) store: OAuthStore,
    pub(super) codes: HashMap<String, PendingCode>,
    pub(super) refresh_grace: HashMap<String, RefreshGraceEntry>,
    pub(super) approval_failures: HashMap<String, (usize, u64)>,
    pub(super) register_hits: HashMap<String, Vec<u64>>,
    pub(super) last_used_persisted_at: HashMap<String, u64>,
    pub(super) pairing_open_until: Option<u64>,
}

pub struct OAuthProvider {
    pub(super) store_path: PathBuf,
    pub(super) max_clients: usize,
    pub(super) inner: Mutex<OAuthInner>,
}

impl OAuthProvider {
    pub fn new(store_path: PathBuf) -> Self {
        let store = if store_path.exists() {
            fs::read_to_string(&store_path)
                .ok()
                .and_then(|s| serde_json::from_str::<OAuthStore>(&s).ok())
                .unwrap_or_default()
        } else {
            OAuthStore::default()
        };
        let max_clients = std::env::var("NEXUS_OAUTH_MAX_CLIENTS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_MAX_CLIENTS);

        Self {
            store_path,
            max_clients,
            inner: Mutex::new(OAuthInner {
                store,
                codes: HashMap::new(),
                refresh_grace: HashMap::new(),
                approval_failures: HashMap::new(),
                register_hits: HashMap::new(),
                last_used_persisted_at: HashMap::new(),
                pairing_open_until: None,
            }),
        }
    }

    pub(super) fn persist_locked(&self, state: &mut OAuthInner, now: u64) {
        state.store.access_tokens.retain(|_, v| v.exp > now);
        state.store.refresh_tokens.retain(|_, v| v.exp > now);
        state.codes.retain(|_, v| v.exp > now);
        state.refresh_grace.retain(|_, v| v.expires_at > now);

        if let Ok(json_str) = serde_json::to_string(&state.store) {
            let _ = write_private_file_atomic(&self.store_path, &json_str);
        }
    }

    pub(super) fn record_client_error_locked(
        &self,
        state: &mut OAuthInner,
        client_id: &str,
        reason: &str,
        now: u64,
    ) {
        // 仅在内存中记录最近错误，避免未鉴权或高频失败请求触发同步落盘写放大
        if let Some(c) = state.store.clients.get_mut(client_id) {
            c.last_error = Some(reason.to_string());
            c.last_error_at = Some(now);
        }
    }

    pub(super) fn active_client_ids_locked(state: &OAuthInner, now: u64) -> HashSet<String> {
        let mut active = HashSet::new();
        for tok in state
            .store
            .access_tokens
            .values()
            .chain(state.store.refresh_tokens.values())
        {
            if tok.exp > now && state.store.clients.contains_key(&tok.client_id) {
                active.insert(tok.client_id.clone());
            }
        }
        active
    }

    pub(super) fn expire_window_locked(state: &mut OAuthInner, now: u64) {
        if let Some(until) = state.pairing_open_until
            && now >= until
        {
            state.pairing_open_until = None;
        }
    }

    pub(super) fn issue_tokens_locked(&self, state: &mut OAuthInner, client_id: &str, now: u64) -> Value {
        let access_token = random_token_b64url("nexus_at_");
        let refresh_token = random_token_b64url("nexus_rt_");
        state.store.access_tokens.insert(
            sha256_hex(&access_token),
            StoredToken {
                client_id: client_id.to_string(),
                exp: now + ACCESS_TOKEN_TTL_MS,
            },
        );
        state.store.refresh_tokens.insert(
            sha256_hex(&refresh_token),
            StoredToken {
                client_id: client_id.to_string(),
                exp: now + REFRESH_TOKEN_TTL_MS,
            },
        );
        if let Some(c) = state.store.clients.get_mut(client_id) {
            if c.authorized_at.is_none() {
                c.authorized_at = Some(now);
            }
            c.last_error = None;
            c.last_error_at = None;
        }
        json!({
            "access_token": access_token,
            "token_type": "Bearer",
            "expires_in": ACCESS_TOKEN_TTL_MS / 1000,
            "refresh_token": refresh_token,
            "scope": "mcp",
        })
    }
}
