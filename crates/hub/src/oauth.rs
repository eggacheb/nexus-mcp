//! OAuth 2.1 授权服务器（RFC 9728 / RFC 8414 / RFC 7591 / RFC 7636 PKCE S256 + 30s 并发续期宽限期）。
//! 100% 兼容既有 `oauth-store.json` 磁盘结构，热切换至纯 Rust 后既有 Gemini / ChatGPT / Claude 连接器免重连无缝续跑。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::config::write_private_file_atomic;
use crate::log_store::LogStore;

const ACCESS_TOKEN_TTL_MS: u64 = 60 * 60 * 1000;
const REFRESH_TOKEN_TTL_MS: u64 = 30 * 24 * 60 * 60 * 1000;
const REFRESH_GRACE_WINDOW_MS: u64 = 30 * 1000;
const AUTH_CODE_TTL_MS: u64 = 5 * 60 * 1000;
const DEFAULT_PAIRING_WINDOW_MS: u64 = 5 * 60 * 1000;
const DEFAULT_MAX_CLIENTS: usize = 200;
const REGISTER_RATE_WINDOW_MS: u64 = 60_000;
const REGISTER_RATE_LIMIT: usize = 10;
const APPROVAL_FAILURE_WINDOW_MS: u64 = 60_000;
const APPROVAL_FAILURE_LIMIT: usize = 5;
const MAX_REDIRECT_URIS: usize = 10;
const ACTIVE_CLIENT_USE_WINDOW_MS: u64 = 10 * 60 * 1000;
const LAST_USED_PERSIST_INTERVAL_MS: u64 = 60_000;

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn sha256_hex(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// 等长常量时间字符串比较。
pub fn safe_equal(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn random_token_b64url(prefix: &str) -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    format!(
        "{prefix}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    )
}

fn random_hex_16() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn is_valid_pkce_challenge(ch: &str) -> bool {
    let len = ch.len();
    (43..=128).contains(&len)
        && ch
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

fn is_allowed_redirect_uri(uri: &str) -> bool {
    let Ok(parsed) = url::Url::parse(uri) else {
        return false;
    };
    if parsed.fragment().is_some() {
        return false;
    }
    if parsed.scheme() == "https" {
        return true;
    }
    if parsed.scheme() == "http" {
        return matches!(
            parsed.host_str(),
            Some("127.0.0.1") | Some("localhost") | Some("[::1]") | Some("::1")
        );
    }
    false
}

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
struct OAuthStore {
    #[serde(default)]
    clients: BTreeMap<String, OAuthClient>,
    #[serde(default)]
    access_tokens: BTreeMap<String, StoredToken>,
    #[serde(default)]
    refresh_tokens: BTreeMap<String, StoredToken>,
}

#[derive(Debug, Clone)]
struct PendingCode {
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
    exp: u64,
}

#[derive(Debug, Clone)]
struct RefreshGraceEntry {
    client_id: String,
    expires_at: u64,
    response: Value,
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

fn classify_client_usage(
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

struct OAuthInner {
    store: OAuthStore,
    codes: HashMap<String, PendingCode>,
    refresh_grace: HashMap<String, RefreshGraceEntry>,
    approval_failures: HashMap<String, (usize, u64)>,
    register_hits: HashMap<String, Vec<u64>>,
    last_used_persisted_at: HashMap<String, u64>,
    pairing_open_until: Option<u64>,
}

pub struct OAuthProvider {
    store_path: PathBuf,
    max_clients: usize,
    inner: Mutex<OAuthInner>,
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

    fn persist_locked(&self, state: &mut OAuthInner, now: u64) {
        state.store.access_tokens.retain(|_, v| v.exp > now);
        state.store.refresh_tokens.retain(|_, v| v.exp > now);
        state.codes.retain(|_, v| v.exp > now);
        state.refresh_grace.retain(|_, v| v.expires_at > now);

        if let Ok(json_str) = serde_json::to_string(&state.store) {
            let _ = write_private_file_atomic(&self.store_path, &json_str);
        }
    }

    fn record_client_error_locked(
        &self,
        state: &mut OAuthInner,
        client_id: &str,
        reason: &str,
        now: u64,
    ) {
        if let Some(c) = state.store.clients.get_mut(client_id) {
            c.last_error = Some(reason.to_string());
            c.last_error_at = Some(now);
            self.persist_locked(state, now);
        }
    }

    fn active_client_ids_locked(state: &OAuthInner, now: u64) -> HashSet<String> {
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

    fn expire_window_locked(state: &mut OAuthInner, now: u64) {
        if let Some(until) = state.pairing_open_until
            && now >= until
        {
            state.pairing_open_until = None;
        }
    }

    pub fn is_pairing_open(&self) -> bool {
        let now = now_ms();
        let Ok(mut state) = self.inner.lock() else {
            return false;
        };
        Self::expire_window_locked(&mut state, now);
        let active_count = Self::active_client_ids_locked(&state, now).len();
        active_count == 0 || state.pairing_open_until.is_some()
    }

    pub fn pairing_status(&self) -> PairingStatus {
        let now = now_ms();
        let Ok(mut state) = self.inner.lock() else {
            return PairingStatus {
                locked: true,
                open_until: None,
                authorized_clients: 0,
            };
        };
        Self::expire_window_locked(&mut state, now);
        let authorized_clients = Self::active_client_ids_locked(&state, now).len();
        let open_until = state.pairing_open_until;
        PairingStatus {
            locked: authorized_clients > 0 && open_until.is_none(),
            open_until,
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
        }
        self.pairing_status()
    }

    pub fn lock_pairing(&self) -> PairingStatus {
        if let Ok(mut state) = self.inner.lock() {
            state.pairing_open_until = None;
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
        state.codes.clear();
        state.refresh_grace.clear();
        state.last_used_persisted_at.clear();
        state.pairing_open_until = None;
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

    pub fn www_authenticate(public_base_url: &str, error: Option<&str>) -> String {
        let base = public_base_url.trim_end_matches('/');
        let mut parts = vec![
            "Bearer realm=\"nexus-mcp\"".to_string(),
            format!("resource_metadata=\"{base}/.well-known/oauth-protected-resource\""),
            "scope=\"mcp\"".to_string(),
        ];
        if let Some(e) = error {
            parts.push(format!("error=\"{e}\""));
        }
        parts.join(", ")
    }

    pub fn is_oauth_path(pathname: &str) -> bool {
        pathname == "/oauth"
            || pathname.starts_with("/oauth/")
            || pathname.starts_with("/.well-known/oauth")
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_request(
        &self,
        method: &Method,
        pathname: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body_bytes: &[u8],
        client_ip: &str,
        approval_secret: &str,
        public_base_url: &str,
        logs: &LogStore,
    ) -> Response {
        let base = public_base_url.trim_end_matches('/');
        if approval_secret.is_empty() {
            return oauth_error_response(
                StatusCode::FORBIDDEN,
                "access_denied",
                "当前未配置本地 token，OAuth 2.1 端点已关闭。",
            );
        }

        if *method == Method::GET
            && (pathname == "/.well-known/oauth-protected-resource"
                || pathname.starts_with("/.well-known/oauth-protected-resource/"))
        {
            return oauth_json_response(
                StatusCode::OK,
                &json!({
                    "resource": format!("{base}/mcp"),
                    "authorization_servers": [base],
                    "bearer_methods_supported": ["header"],
                    "scopes_supported": ["mcp"],
                    "resource_name": "nexus-mcp",
                }),
                &[],
            );
        }

        if *method == Method::GET && pathname == "/.well-known/oauth-authorization-server" {
            return oauth_json_response(
                StatusCode::OK,
                &json!({
                    "issuer": base,
                    "authorization_endpoint": format!("{base}/oauth/authorize"),
                    "token_endpoint": format!("{base}/oauth/token"),
                    "registration_endpoint": format!("{base}/oauth/register"),
                    "response_types_supported": ["code"],
                    "response_modes_supported": ["query"],
                    "grant_types_supported": ["authorization_code", "refresh_token"],
                    "code_challenge_methods_supported": ["S256"],
                    "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post", "none"],
                    "scopes_supported": ["mcp"],
                }),
                &[],
            );
        }

        if pathname == "/oauth/register" && *method == Method::POST {
            return self.handle_register(headers, body_bytes, client_ip, logs);
        }

        if pathname == "/oauth/authorize" && *method == Method::GET {
            return self.handle_authorize_get(query, base);
        }

        if pathname == "/oauth/authorize" && *method == Method::POST {
            return self.handle_authorize_post(
                headers,
                body_bytes,
                client_ip,
                approval_secret,
                base,
                logs,
            );
        }

        if pathname == "/oauth/token" && *method == Method::POST {
            return self.handle_token(headers, body_bytes, logs);
        }

        stealth_404_response()
    }

    fn handle_register(
        &self,
        headers: &HeaderMap,
        body_bytes: &[u8],
        client_ip: &str,
        logs: &LogStore,
    ) -> Response {
        let now = now_ms();
        let Ok(mut state) = self.inner.lock() else {
            return oauth_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "内部锁异常",
            );
        };

        // 频率限制：每 IP 每分钟 10 次（上限 1024 个活跃 IP，防伪造 IP 撑爆内存）
        let cutoff = now.saturating_sub(REGISTER_RATE_WINDOW_MS);
        state.register_hits.retain(|_, v| {
            v.retain(|&ts| ts > cutoff);
            !v.is_empty()
        });
        if state.register_hits.len() >= 1024 && !state.register_hits.contains_key(client_ip) {
            return oauth_error_response(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_requests",
                "注册请求过于频繁，请稍后再试。",
            );
        }
        let hits = state.register_hits.entry(client_ip.to_string()).or_default();
        if hits.len() >= REGISTER_RATE_LIMIT {
            logs.warn("oauth.register.rate_limited", &[("ip", json!(client_ip))]);
            return oauth_error_response(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_requests",
                "注册请求过于频繁，请稍后再试。",
            );
        }
        hits.push(now);

        let body = parse_form_or_json(body_bytes, header_str(headers, header::CONTENT_TYPE));
        let Some(uris_val) = body.get("redirect_uris").and_then(Value::as_array) else {
            return oauth_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_redirect_uri",
                "redirect_uris 必须是 1 到 10 个的数组",
            );
        };
        if uris_val.is_empty() || uris_val.len() > MAX_REDIRECT_URIS {
            return oauth_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_redirect_uri",
                "redirect_uris 必须是 1 到 10 个的数组",
            );
        }

        let mut redirect_uris = Vec::with_capacity(uris_val.len());
        for u in uris_val {
            let Some(s) = u.as_str() else {
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_redirect_uri",
                    "redirect_uri 必须是字符串",
                );
            };
            if !is_allowed_redirect_uri(s) {
                let preview: String = s.chars().take(160).collect();
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_redirect_uri",
                    &format!("不支持的重定向地址: {preview}"),
                );
            }
            redirect_uris.push(s.to_string());
        }

        let auth_method = body
            .get("token_endpoint_auth_method")
            .and_then(Value::as_str)
            .unwrap_or("client_secret_basic");
        if !matches!(
            auth_method,
            "none" | "client_secret_basic" | "client_secret_post"
        ) {
            return oauth_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_client_metadata",
                "不支持的 token_endpoint_auth_method",
            );
        }

        if let Some(grants) = body.get("grant_types").and_then(Value::as_array) {
            let has_code = grants.iter().any(|g| g.as_str() == Some("authorization_code"));
            if !has_code {
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_client_metadata",
                    "grant_types 必须包含 authorization_code",
                );
            }
        }

        // 淘汰无活跃令牌的僵尸记录
        if state.store.clients.len() >= self.max_clients {
            let active = Self::active_client_ids_locked(&state, now);
            let mut zombies: Vec<(u64, String)> = state
                .store
                .clients
                .values()
                .filter(|c| !active.contains(&c.client_id))
                .map(|c| (c.created_at, c.client_id.clone()))
                .collect();
            zombies.sort_by_key(|(ts, _)| *ts);
            let need_evict = state.store.clients.len() - self.max_clients + 1;
            if zombies.len() < need_evict {
                return oauth_error_response(
                    StatusCode::TOO_MANY_REQUESTS,
                    "too_many_requests",
                    "已授权连接器数量已达上限，无法继续注册。",
                );
            }
            for (_, zid) in zombies.into_iter().take(need_evict) {
                state.store.clients.remove(&zid);
            }
        }

        let client_id = format!("nexus_client_{}", random_hex_16());
        let client_secret = if auth_method == "none" {
            None
        } else {
            Some(random_token_b64url("nexus_secret_"))
        };
        let client_name = body
            .get("client_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(120).collect::<String>());

        state.store.clients.insert(
            client_id.clone(),
            OAuthClient {
                client_id: client_id.clone(),
                client_secret_hash: client_secret.as_deref().map(sha256_hex),
                token_endpoint_auth_method: auth_method.to_string(),
                redirect_uris: redirect_uris.clone(),
                client_name: client_name.clone(),
                created_at: now,
                authorized_at: None,
                last_used_at: None,
                last_error: None,
                last_error_at: None,
            },
        );
        self.persist_locked(&mut state, now);

        logs.info(
            "oauth.register",
            &[
                ("client_id", json!(client_id)),
                ("auth_method", json!(auth_method)),
                ("name", json!(client_name)),
            ],
        );

        let mut resp_obj = json!({
            "client_id": client_id,
            "client_id_issued_at": now / 1000,
            "redirect_uris": redirect_uris,
            "token_endpoint_auth_method": auth_method,
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "scope": "mcp",
        });
        if let Some(obj) = resp_obj.as_object_mut() {
            if let Some(sec) = client_secret {
                obj.insert("client_secret".into(), json!(sec));
                obj.insert("client_secret_expires_at".into(), json!(0));
            }
            if let Some(name) = client_name {
                obj.insert("client_name".into(), json!(name));
            }
        }
        oauth_json_response(StatusCode::CREATED, &resp_obj, &[])
    }

    fn handle_authorize_get(&self, query: Option<&str>, base: &str) -> Response {
        let params = parse_query_map(query.unwrap_or(""));
        if !params.contains_key("client_id") && !params.contains_key("redirect_uri") {
            let html = render_page(
                "OAuth 授权端点",
                &format!(
                    "<p>这是 nexus-mcp 的 OAuth 2.1 授权端点，由 MCP 客户端（如 Gemini 网页版的自定义 MCP 服务器）发起跳转后进入。</p>\
<p class=\"muted\">把面板上的 MCP 地址填进客户端后，客户端会带着参数跳转到 <code>{}</code>；批准时需要输入 config.json 里的 <code>token</code>。</p>\
<p class=\"muted\">资源元数据：<code>{}</code></p>",
                    escape_html(&format!("{base}/oauth/authorize")),
                    escape_html(&format!("{base}/.well-known/oauth-protected-resource"))
                ),
            );
            return oauth_html_response(StatusCode::OK, html);
        }

        let now = now_ms();
        let Ok(mut state) = self.inner.lock() else {
            return oauth_html_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                render_page("内部错误", ""),
            );
        };
        match validate_authorize_params(&state.store, &params) {
            Ok(client) => oauth_html_response(StatusCode::OK, render_consent(&params, &client, None)),
            Err(msg) => {
                if let Some(cid) = params.get("client_id") {
                    self.record_client_error_locked(&mut state, cid, &msg, now);
                }
                oauth_html_response(
                    StatusCode::BAD_REQUEST,
                    render_page("授权请求无效", &format!("<p class=\"err\">{}</p>", escape_html(&msg))),
                )
            }
        }
    }

    fn handle_authorize_post(
        &self,
        headers: &HeaderMap,
        body_bytes: &[u8],
        client_ip: &str,
        approval_secret: &str,
        base: &str,
        logs: &LogStore,
    ) -> Response {
        let params = parse_form_string_map(body_bytes, header_str(headers, header::CONTENT_TYPE));
        let now = now_ms();
        let Ok(mut state) = self.inner.lock() else {
            return oauth_html_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                render_page("内部错误", ""),
            );
        };

        let client = match validate_authorize_params(&state.store, &params) {
            Ok(c) => c,
            Err(msg) => {
                if let Some(cid) = params.get("client_id") {
                    self.record_client_error_locked(&mut state, cid, &msg, now);
                }
                return oauth_html_response(
                    StatusCode::BAD_REQUEST,
                    render_page("授权请求无效", &format!("<p class=\"err\">{}</p>", escape_html(&msg))),
                );
            }
        };

        let mut redirect = match url::Url::parse(params.get("redirect_uri").map(String::as_str).unwrap_or("")) {
            Ok(u) => u,
            Err(_) => {
                return oauth_html_response(
                    StatusCode::BAD_REQUEST,
                    render_page("授权请求无效", "<p class=\"err\">redirect_uri 非法</p>"),
                );
            }
        };
        if let Some(st) = params.get("state").filter(|s| !s.is_empty()) {
            redirect.query_pairs_mut().append_pair("state", st);
        }
        redirect.query_pairs_mut().append_pair("iss", base);

        if params.get("action").map(String::as_str) != Some("approve") {
            self.record_client_error_locked(
                &mut state,
                &client.client_id,
                "用户拒绝了授权请求",
                now,
            );
            logs.info("oauth.authorize.deny", &[("client_id", json!(client.client_id))]);
            redirect.query_pairs_mut().append_pair("error", "access_denied");
            return redirect_302(redirect.as_str());
        }

        // 密码试错频率限制（上限 1024 个活跃 IP，防伪造 IP 撑爆内存）
        state
            .approval_failures
            .retain(|_, (_, win_start)| now.saturating_sub(*win_start) < APPROVAL_FAILURE_WINDOW_MS);
        if state.approval_failures.len() >= 1024 && !state.approval_failures.contains_key(client_ip) {
            return oauth_html_response(
                StatusCode::TOO_MANY_REQUESTS,
                render_consent(&params, &client, Some("尝试次数过多，请一分钟后再试。")),
            );
        }
        if let Some((count, win_start)) = state.approval_failures.get(client_ip)
            && now.saturating_sub(*win_start) < APPROVAL_FAILURE_WINDOW_MS
            && *count >= APPROVAL_FAILURE_LIMIT
        {
            self.record_client_error_locked(
                &mut state,
                &client.client_id,
                "本地令牌连续错误（已触发限流）",
                now,
            );
            logs.warn(
                "oauth.authorize.reject",
                &[
                    ("client_id", json!(client.client_id)),
                    ("reason", json!("rate_limited")),
                ],
            );
            return oauth_html_response(
                StatusCode::TOO_MANY_REQUESTS,
                render_consent(&params, &client, Some("尝试次数过多，请一分钟后再试。")),
            );
        }

        let typed = params.get("approval_token").map(|s| s.trim()).unwrap_or("");
        if typed.is_empty() || !safe_equal(typed, approval_secret) {
            let entry = state
                .approval_failures
                .entry(client_ip.to_string())
                .or_insert((0, now));
            if now.saturating_sub(entry.1) >= APPROVAL_FAILURE_WINDOW_MS {
                *entry = (1, now);
            } else {
                entry.0 += 1;
            }
            self.record_client_error_locked(
                &mut state,
                &client.client_id,
                "本地令牌校验未通过",
                now,
            );
            logs.warn(
                "oauth.authorize.reject",
                &[
                    ("client_id", json!(client.client_id)),
                    ("reason", json!("invalid_token")),
                ],
            );
            return oauth_html_response(
                StatusCode::UNAUTHORIZED,
                render_consent(&params, &client, Some("本地令牌不正确。")),
            );
        }

        let code = random_token_b64url("nexus_code_");
        state.codes.insert(
            sha256_hex(&code),
            PendingCode {
                client_id: client.client_id.clone(),
                redirect_uri: params.get("redirect_uri").cloned().unwrap_or_default(),
                code_challenge: params.get("code_challenge").cloned().unwrap_or_default(),
                exp: now + AUTH_CODE_TTL_MS,
            },
        );
        if let Some(c) = state.store.clients.get_mut(&client.client_id) {
            c.last_error = None;
            c.last_error_at = None;
        }
        logs.info("oauth.authorize.approve", &[("client_id", json!(client.client_id))]);
        redirect.query_pairs_mut().append_pair("code", &code);
        redirect_302(redirect.as_str())
    }

    fn handle_token(&self, headers: &HeaderMap, body_bytes: &[u8], logs: &LogStore) -> Response {
        let body = parse_form_or_json(body_bytes, header_str(headers, header::CONTENT_TYPE));
        let now = now_ms();
        let Ok(mut state) = self.inner.lock() else {
            return oauth_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "内部锁异常",
            );
        };

        let Some(client_id) = authenticate_client(&state.store, headers, &body) else {
            if let Some(hint_cid) = extract_candidate_client_id(headers, &body) {
                self.record_client_error_locked(
                    &mut state,
                    &hint_cid,
                    "客户端密钥认证失败",
                    now,
                );
            }
            logs.warn("oauth.token.fail", &[("reason", json!("invalid_client"))]);
            return oauth_json_response(
                StatusCode::UNAUTHORIZED,
                &json!({ "error": "invalid_client", "error_description": "客户端认证失败" }),
                &[(
                    header::WWW_AUTHENTICATE,
                    "Basic realm=\"nexus-mcp OAuth\"".to_string(),
                )],
            );
        };

        let grant_type = body.get("grant_type").and_then(Value::as_str).unwrap_or("");
        if grant_type == "authorization_code" {
            let code_raw = body.get("code").and_then(Value::as_str).unwrap_or("");
            let code_key = sha256_hex(code_raw);
            let pending = state.codes.remove(&code_key);
            let Some(pending) = pending.filter(|p| p.exp > now && p.client_id == client_id) else {
                self.record_client_error_locked(&mut state, &client_id, "授权码无效或已过期", now);
                logs.warn(
                    "oauth.token.fail",
                    &[
                        ("client_id", json!(client_id)),
                        ("grant", json!("code")),
                        ("reason", json!("invalid_code")),
                    ],
                );
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "授权码无效或已过期",
                );
            };

            let redirect_uri = body.get("redirect_uri").and_then(Value::as_str).unwrap_or("");
            if redirect_uri != pending.redirect_uri {
                self.record_client_error_locked(
                    &mut state,
                    &client_id,
                    "回调地址与授权请求不一致",
                    now,
                );
                logs.warn(
                    "oauth.token.fail",
                    &[
                        ("client_id", json!(client_id)),
                        ("grant", json!("code")),
                        ("reason", json!("redirect_mismatch")),
                    ],
                );
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "redirect_uri 与授权请求不一致",
                );
            }

            let verifier = body.get("code_verifier").and_then(Value::as_str).unwrap_or("");
            let mut hasher = Sha256::new();
            hasher.update(verifier.as_bytes());
            let computed =
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hasher.finalize());
            if verifier.is_empty() || !safe_equal(&computed, &pending.code_challenge) {
                self.record_client_error_locked(&mut state, &client_id, "PKCE 校验失败", now);
                logs.warn(
                    "oauth.token.fail",
                    &[
                        ("client_id", json!(client_id)),
                        ("grant", json!("code")),
                        ("reason", json!("pkce_failed")),
                    ],
                );
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "PKCE 校验失败",
                );
            }

            let tokens = self.issue_tokens_locked(&mut state, &client_id, now);
            state.pairing_open_until = None;
            self.persist_locked(&mut state, now);
            logs.info(
                "oauth.token.issue",
                &[("client_id", json!(client_id)), ("grant", json!("code"))],
            );
            return oauth_json_response(StatusCode::OK, &tokens, &[]);
        }

        if grant_type == "refresh_token" {
            state.refresh_grace.retain(|_, v| v.expires_at > now);
            let rt_raw = body.get("refresh_token").and_then(Value::as_str).unwrap_or("");
            let key = sha256_hex(rt_raw);

            let valid_entry = state
                .store
                .refresh_tokens
                .get(&key)
                .filter(|e| e.exp > now && e.client_id == client_id)
                .cloned();

            if valid_entry.is_none() {
                if let Some(grace_resp) = state
                    .refresh_grace
                    .get(&key)
                    .filter(|g| g.expires_at > now && g.client_id == client_id)
                    .map(|g| g.response.clone())
                {
                    logs.info(
                        "oauth.token.issue",
                        &[
                            ("client_id", json!(client_id)),
                            ("grant", json!("refresh_token")),
                            ("grace", json!(true)),
                        ],
                    );
                    return oauth_json_response(StatusCode::OK, &grace_resp, &[]);
                }
                self.record_client_error_locked(
                    &mut state,
                    &client_id,
                    "刷新令牌无效或已过期",
                    now,
                );
                logs.warn(
                    "oauth.token.fail",
                    &[
                        ("client_id", json!(client_id)),
                        ("grant", json!("refresh_token")),
                        ("reason", json!("invalid_refresh_token")),
                    ],
                );
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "刷新令牌无效或已过期",
                );
            }

            state.store.refresh_tokens.remove(&key);
            let tokens = self.issue_tokens_locked(&mut state, &client_id, now);
            state.refresh_grace.insert(
                key,
                RefreshGraceEntry {
                    client_id: client_id.clone(),
                    expires_at: now + REFRESH_GRACE_WINDOW_MS,
                    response: tokens.clone(),
                },
            );
            self.persist_locked(&mut state, now);
            logs.info(
                "oauth.token.issue",
                &[
                    ("client_id", json!(client_id)),
                    ("grant", json!("refresh_token")),
                ],
            );
            return oauth_json_response(StatusCode::OK, &tokens, &[]);
        }

        self.record_client_error_locked(&mut state, &client_id, "不支持的授权模式", now);
        oauth_error_response(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "只支持 authorization_code 与 refresh_token",
        )
    }

    fn issue_tokens_locked(&self, state: &mut OAuthInner, client_id: &str, now: u64) -> Value {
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

fn validate_authorize_params(
    store: &OAuthStore,
    params: &HashMap<String, String>,
) -> Result<OAuthClient, String> {
    let cid = params.get("client_id").map(String::as_str).unwrap_or("");
    let Some(client) = store.clients.get(cid) else {
        return Err("client_id 不认识。请在客户端里删掉这个连接器重新添加。".to_string());
    };
    let redirect_uri = params.get("redirect_uri").map(String::as_str).unwrap_or("");
    if !client.redirect_uris.iter().any(|u| u == redirect_uri) {
        return Err("redirect_uri 不在该客户端的注册列表里。".to_string());
    }
    if params.get("response_type").map(String::as_str) != Some("code") {
        return Err("response_type 必须是 code。".to_string());
    }
    let challenge = params.get("code_challenge").map(String::as_str).unwrap_or("");
    let method = params
        .get("code_challenge_method")
        .map(String::as_str)
        .unwrap_or("");
    if !is_valid_pkce_challenge(challenge) || method != "S256" {
        return Err("必须使用 PKCE 且 code_challenge_method=S256。".to_string());
    }
    Ok(client.clone())
}

fn extract_candidate_client_id(headers: &HeaderMap, body: &Value) -> Option<String> {
    if let Some(auth_hdr) = header_str(headers, header::AUTHORIZATION)
        && auth_hdr
            .as_bytes()
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"basic "))
        && let Some(decoded) = base64::engine::general_purpose::STANDARD
            .decode(auth_hdr[6..].trim())
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
        && let Some((raw_id, _)) = decoded.split_once(':')
    {
        let cid = url_decode_component(raw_id);
        if !cid.trim().is_empty() {
            return Some(cid);
        }
    }
    body.get("client_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn authenticate_client(store: &OAuthStore, headers: &HeaderMap, body: &Value) -> Option<String> {
    let mut client_id = body
        .get("client_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut client_secret = body
        .get("client_secret")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    if let Some(auth_hdr) = header_str(headers, header::AUTHORIZATION)
        && auth_hdr
            .as_bytes()
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"basic "))
    {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(auth_hdr[6..].trim())
            .ok()
            .and_then(|b| String::from_utf8(b).ok())?;
        let (raw_id, raw_sec) = decoded.split_once(':')?;
        client_id = url_decode_component(raw_id);
        client_secret = url_decode_component(raw_sec);
    }

    let client = store.clients.get(&client_id)?;
    if let Some(ref hash) = client.client_secret_hash
        && (client_secret.is_empty() || !safe_equal(&sha256_hex(&client_secret), hash))
    {
        return None;
    }
    Some(client.client_id.clone())
}

fn url_decode_component(raw: &str) -> String {
    url::form_urlencoded::parse(format!("k={raw}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| raw.to_string())
}

fn parse_query_map(query: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(query.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn parse_form_string_map(body: &[u8], content_type: Option<&str>) -> HashMap<String, String> {
    if content_type.is_some_and(|ct| ct.to_ascii_lowercase().contains("application/json"))
        && let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(body)
    {
        return map
            .into_iter()
            .filter_map(|(k, v)| match v {
                Value::String(s) => Some((k, s)),
                Value::Number(n) => Some((k, n.to_string())),
                Value::Bool(b) => Some((k, b.to_string())),
                _ => None,
            })
            .collect();
    }
    url::form_urlencoded::parse(body)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn parse_form_or_json(body: &[u8], content_type: Option<&str>) -> Value {
    if body.is_empty() {
        return json!({});
    }
    if content_type.is_some_and(|ct| ct.to_ascii_lowercase().contains("application/json")) {
        return serde_json::from_slice::<Value>(body).unwrap_or_else(|_| json!({}));
    }
    let mut map = serde_json::Map::new();
    for (k, v) in url::form_urlencoded::parse(body) {
        map.insert(k.into_owned(), Value::String(v.into_owned()));
    }
    Value::Object(map)
}

fn header_str(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

fn render_consent(
    params: &HashMap<String, String>,
    client: &OAuthClient,
    error: Option<&str>,
) -> String {
    let keys = [
        "client_id",
        "redirect_uri",
        "response_type",
        "state",
        "code_challenge",
        "code_challenge_method",
        "scope",
        "resource",
    ];
    let hidden: String = keys
        .iter()
        .filter_map(|&k| {
            params.get(k).map(|v| {
                format!(
                    "<input type=\"hidden\" name=\"{k}\" value=\"{}\">",
                    escape_html(v)
                )
            })
        })
        .collect::<Vec<_>>()
        .join("\n");

    let redirect_host = params
        .get("redirect_uri")
        .and_then(|u| url::Url::parse(u).ok())
        .and_then(|u| u.host_str().map(String::from))
        .unwrap_or_default();

    let name = client.client_name.as_deref().unwrap_or(&client.client_id);
    let err_html = error
        .map(|e| format!("<p class=\"err\">{}</p>", escape_html(e)))
        .unwrap_or_default();

    render_page(
        "授权访问本地 nexus-mcp",
        &format!(
            "<p><b>{}</b> 请求通过 MCP 访问你的 nexus-mcp。</p>\
<p class=\"muted\">授权完成后将跳转到：<code>{}</code></p>\
<p class=\"muted\">批准后，该客户端可通过 MCP 调用受沙箱与命令闸门约束的全部工具。</p>\
{err_html}\
<form method=\"POST\" action=\"/oauth/authorize\" autocomplete=\"off\">\
{hidden}\
<label for=\"t\">本地令牌</label>\
<p class=\"muted\">输入 config.json 里 <code>token</code> 字段的值，批准才生效。</p>\
<input id=\"t\" type=\"password\" name=\"approval_token\" placeholder=\"config.json 的 token\" autofocus>\
<div class=\"row\">\
<button type=\"submit\" name=\"action\" value=\"deny\" class=\"secondary\">拒绝</button>\
<button type=\"submit\" name=\"action\" value=\"approve\">批准</button>\
</div>\
</form>",
            escape_html(name),
            escape_html(&redirect_host)
        ),
    )
}

fn render_page(title: &str, body: &str) -> String {
    format!(
        "<!doctype html>\n\
<html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n\
<title>{}</title>\n\
<style>\n\
body{{font-family:system-ui,-apple-system,\"Segoe UI\",sans-serif;background:#f5f5f7;color:#1d1d1f;margin:0;padding:16px}}\n\
@media (prefers-color-scheme:dark){{body{{background:#111;color:#eee}}.card{{background:#1c1c1e!important}}input{{background:#2c2c2e;color:#eee;border-color:#444!important}}}}\n\
.card{{max-width:460px;margin:8vh auto;background:#fff;border-radius:12px;padding:24px;box-shadow:0 2px 12px rgba(0,0,0,.08)}}\n\
h1{{font-size:20px;margin:0 0 16px}}.muted{{color:#888;font-size:13px}}.err{{color:#d93025}}\n\
label{{display:block;font-size:13px;margin:16px 0 6px}}input{{width:100%;box-sizing:border-box;padding:10px;border:1px solid #ccc;border-radius:8px;font-size:14px}}\n\
.row{{display:flex;gap:8px;justify-content:flex-end;margin-top:16px}}\n\
button{{padding:9px 18px;border-radius:8px;border:0;background:#1a73e8;color:#fff;font-size:14px;cursor:pointer}}\n\
button.secondary{{background:transparent;color:inherit;border:1px solid #999}}\n\
code{{font-size:12px;word-break:break-all}}\n\
</style></head><body><div class=\"card\"><h1>{}</h1>{body}</div></body></html>",
        escape_html(title),
        escape_html(title)
    )
}

fn oauth_json_response(
    status: StatusCode,
    payload: &Value,
    extra: &[(header::HeaderName, String)],
) -> Response {
    let body = serde_json::to_vec(payload).unwrap_or_default();
    let mut resp = (status, body).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    for (k, v) in extra {
        if let Ok(hv) = HeaderValue::from_str(v) {
            h.insert(k.clone(), hv);
        }
    }
    resp
}

fn oauth_error_response(status: StatusCode, err: &str, desc: &str) -> Response {
    oauth_json_response(
        status,
        &json!({ "error": err, "error_description": desc }),
        &[],
    )
}

fn oauth_html_response(status: StatusCode, html: String) -> Response {
    let mut resp = (status, html).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; style-src 'unsafe-inline'; form-action *; frame-ancestors 'none'",
        ),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}

fn redirect_302(location: &str) -> Response {
    let mut resp = StatusCode::FOUND.into_response();
    let h = resp.headers_mut();
    if let Ok(hv) = HeaderValue::from_str(location) {
        h.insert(header::LOCATION, hv);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

pub fn stealth_404_response() -> Response {
    let mut resp = (StatusCode::NOT_FOUND, "Not Found").into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauth_store_schema_matches_legacy_node_format() {
        let dir = std::env::temp_dir().join(format!("nexus-oauth-compat-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let store_path = dir.join("oauth-store.json");

        let raw_tok = "nexus_at_legacy_token_123";
        let tok_hash = sha256_hex(raw_tok);
        let future_exp = now_ms() + 3_600_000;
        let legacy_json = json!({
            "clients": {
                "nexus_client_1": {
                    "client_id": "nexus_client_1",
                    "token_endpoint_auth_method": "none",
                    "redirect_uris": ["https://gemini.google.com/callback"],
                    "client_name": "Gemini",
                    "created_at": 1700000000000u64
                }
            },
            "accessTokens": {
                (tok_hash): {
                    "client_id": "nexus_client_1",
                    "exp": future_exp
                }
            },
            "refreshTokens": {}
        });
        fs::write(&store_path, serde_json::to_string(&legacy_json).unwrap()).unwrap();

        let provider = OAuthProvider::new(store_path);
        assert!(provider.validate_access_token("local_secret", raw_tok));
        assert_eq!(provider.pairing_status().authorized_clients, 1);
        assert!(provider.pairing_status().locked);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn basic_auth_multibyte_utf8_never_panics_and_requires_colon() {
        let store = OAuthStore::default();
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str("中文令牌测试").unwrap_or_else(|_| HeaderValue::from_static("Basic e30=")),
        );
        assert!(authenticate_client(&store, &headers, &json!({})).is_none());

        // Malformed UTF-8 boundary test via valid HeaderValue with no colon in base64 ("abc" -> "YWJj")
        let mut bad_basic = HeaderMap::new();
        bad_basic.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic YWJj"));
        assert!(authenticate_client(&store, &bad_basic, &json!({})).is_none());
    }

    #[test]
    fn oauth_client_usage_states_and_prune_classify_all_cases() {
        let dir = std::env::temp_dir().join(format!(
            "nexus-oauth-states-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let store_path = dir.join("oauth-store.json");

        let now = now_ms();
        let store_json = json!({
            "clients": {
                "c_active": {
                    "client_id": "c_active",
                    "token_endpoint_auth_method": "none",
                    "redirect_uris": ["https://gemini.google.com/cb"],
                    "client_name": "Google",
                    "created_at": now - 3_600_000,
                    "authorized_at": now - 3_500_000,
                    "last_used_at": now - 30_000
                },
                "c_idle": {
                    "client_id": "c_idle",
                    "token_endpoint_auth_method": "none",
                    "redirect_uris": ["https://claude.ai/cb"],
                    "client_name": "Claude",
                    "created_at": now - 86_400_000,
                    "authorized_at": now - 86_300_000,
                    "last_used_at": now - 7_200_000
                },
                "c_never": {
                    "client_id": "c_never",
                    "token_endpoint_auth_method": "none",
                    "redirect_uris": ["https://chatgpt.com/cb"],
                    "client_name": "ChatGPT",
                    "created_at": now - 1_800_000,
                    "authorized_at": now - 1_790_000
                },
                "c_failed_timeout": {
                    "client_id": "c_failed_timeout",
                    "token_endpoint_auth_method": "none",
                    "redirect_uris": ["https://gemini.google.com/cb"],
                    "client_name": "Google",
                    "created_at": now - 900_000
                },
                "c_failed_pkce": {
                    "client_id": "c_failed_pkce",
                    "token_endpoint_auth_method": "none",
                    "redirect_uris": ["https://gemini.google.com/cb"],
                    "client_name": "Google",
                    "created_at": now - 60_000,
                    "last_error": "PKCE 校验失败",
                    "last_error_at": now - 50_000
                },
                "c_expired": {
                    "client_id": "c_expired",
                    "token_endpoint_auth_method": "none",
                    "redirect_uris": ["https://claude.ai/cb"],
                    "client_name": "Claude",
                    "created_at": now - 172_800_000,
                    "authorized_at": now - 172_700_000,
                    "last_used_at": now - 86_400_000
                }
            },
            "accessTokens": {
                (sha256_hex("tok_active")): { "client_id": "c_active", "exp": now + 3_600_000 }
            },
            "refreshTokens": {
                (sha256_hex("rt_idle")): { "client_id": "c_idle", "exp": now + 86_400_000 },
                (sha256_hex("rt_never")): { "client_id": "c_never", "exp": now + 86_400_000 }
            }
        });
        fs::write(&store_path, serde_json::to_string(&store_json).unwrap()).unwrap();

        let provider = OAuthProvider::new(store_path);
        let list = provider.list_authorized_clients();
        let by_id: HashMap<&str, &AuthorizedClientSummary> =
            list.iter().map(|c| (c.client_id.as_str(), c)).collect();

        assert_eq!(by_id["c_active"].usage_state, "in_use");
        assert_eq!(by_id["c_idle"].usage_state, "idle");
        assert_eq!(by_id["c_never"].usage_state, "never_used");
        assert_eq!(by_id["c_failed_timeout"].usage_state, "failed");
        assert_eq!(by_id["c_failed_pkce"].usage_state, "failed");
        assert_eq!(by_id["c_failed_pkce"].state_detail, "PKCE 校验失败");
        assert_eq!(by_id["c_expired"].usage_state, "expired");

        // 一键清理仅清理 failed 与 expired，保留 in_use / idle / never_used
        let pruned = provider.prune_inactive_clients();
        assert_eq!(pruned, 3);
        let remaining: Vec<String> = provider
            .list_authorized_clients()
            .into_iter()
            .map(|c| c.client_id)
            .collect();
        assert_eq!(remaining, vec!["c_active", "c_idle", "c_never"]);

        let _ = fs::remove_dir_all(&dir);
    }
}
