//! 极简云端纯中继账号存储（`relay-users.json`）：
//! 仅保存根管理员与子账号的用户名、PBKDF2 密码哈希、会话令牌哈希与入口门禁策略（文件仅数 KB，零业务历史落盘）。

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::RwLock;

use crate::auth::{
    dummy_verify_password_async, hash_password_async, validate_password_for_user,
    validate_username, verify_password_async,
};
use crate::config::{IngressMode, write_private_file_atomic};
use crate::oauth::{now_ms, random_token_b64url, safe_equal, sha256_hex};
use crate::tenants::validate_tenant_slug;

pub const RELAY_USERS_FILE_NAME: &str = "relay-users.json";
const MAX_RELAY_ACCOUNTS: usize = 256;
const PW_FAIL_WINDOW_MS: u64 = 60_000;
const PW_FAIL_LIMIT: usize = 5;

fn default_true() -> bool {
    true
}

fn default_version() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayAdminRecord {
    pub username: String,
    pub password_hash: String,
    #[serde(default)]
    pub session_token_hash: String,
    #[serde(default)]
    pub ingress_mode: IngressMode,
    #[serde(default)]
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayAccountRecord {
    pub slug: String,
    pub username: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub password_hash: String,
    #[serde(default)]
    pub session_token_hash: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub ingress_mode: IngressMode,
    pub created_at: u64,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RelayUsersFile {
    #[serde(default = "default_version")]
    version: u32,
    pub admin: RelayAdminRecord,
    #[serde(default)]
    pub accounts: BTreeMap<String, RelayAccountRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_client_version: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RelayAuthIdentity {
    pub is_admin: bool,
    /// 根管理员为 `""`，子账号为对应 `slug`。
    pub key: String,
    pub slug: String,
    pub username: String,
    pub ingress_mode: IngressMode,
}

#[derive(Debug, Clone)]
pub struct RelayLoginSuccess {
    pub is_admin: bool,
    pub slug: String,
    pub username: String,
    pub session_token: String,
    pub ingress_mode: IngressMode,
}

#[derive(Debug, Clone)]
pub struct VerifiedRelayAccount {
    pub is_admin: bool,
    pub slug: String,
    pub username: String,
    pub ingress_mode: IngressMode,
    verified_password_hash: String,
}

#[derive(Debug, Clone)]
pub struct RelayAccountPublic {
    pub slug: String,
    pub username: String,
    pub label: String,
    pub note: Option<String>,
    pub enabled: bool,
    pub ingress_mode: IngressMode,
    pub created_at: u64,
    pub updated_at: u64,
}

#[derive(Debug, Clone)]
pub struct RelayStoreError {
    pub status: axum::http::StatusCode,
    pub message: String,
}

impl RelayStoreError {
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self {
            status: axum::http::StatusCode::BAD_REQUEST,
            message: msg.into(),
        }
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self {
            status: axum::http::StatusCode::NOT_FOUND,
            message: msg.into(),
        }
    }

    pub fn unauthorized(msg: impl Into<String>) -> Self {
        Self {
            status: axum::http::StatusCode::UNAUTHORIZED,
            message: msg.into(),
        }
    }

    pub fn too_many(msg: impl Into<String>) -> Self {
        Self {
            status: axum::http::StatusCode::TOO_MANY_REQUESTS,
            message: msg.into(),
        }
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self {
            status: axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            message: msg.into(),
        }
    }
}

fn change_pw_failures() -> &'static Mutex<HashMap<String, Vec<u64>>> {
    static MAP: OnceLock<Mutex<HashMap<String, Vec<u64>>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn is_change_pw_throttled(scope_key: &str, now: u64) -> bool {
    let Ok(mut map) = change_pw_failures().lock() else {
        return false;
    };
    let cutoff = now.saturating_sub(PW_FAIL_WINDOW_MS);
    let Some(hits) = map.get_mut(scope_key) else {
        return false;
    };
    hits.retain(|&ts| ts > cutoff);
    hits.len() >= PW_FAIL_LIMIT
}

fn record_change_pw_failure(scope_key: &str, now: u64) {
    let Ok(mut map) = change_pw_failures().lock() else {
        return;
    };
    let cutoff = now.saturating_sub(PW_FAIL_WINDOW_MS);
    map.retain(|_, v| {
        v.retain(|&ts| ts > cutoff);
        !v.is_empty()
    });
    if map.len() < 512 || map.contains_key(scope_key) {
        map.entry(scope_key.to_string()).or_default().push(now);
    }
}

fn clear_change_pw_failures(scope_key: &str) {
    if let Ok(mut map) = change_pw_failures().lock() {
        map.remove(scope_key);
    }
}

fn generate_readable_password(len: usize) -> String {
    const ALPHA: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghjkmnpqrstuvwxyz23456789";
    let mut raw = vec![0u8; len];
    use rand::RngCore;
    rand::rngs::OsRng.fill_bytes(&mut raw);
    raw.into_iter()
        .map(|b| ALPHA[(b as usize) % ALPHA.len()] as char)
        .collect()
}

pub struct RelayAccountStore {
    file_path: PathBuf,
    state: RwLock<RelayUsersFile>,
    write_lock: tokio::sync::Mutex<()>,
}

impl RelayAccountStore {
    /// 加载或初始化 `{data_dir}/relay-users.json`。
    /// - 首次升级自旧版 `config.json` / `tenants.json` 时自动无缝继承管理员与子账号的密码哈希；
    /// - 环境变量 `NEXUS_ADMIN_USERNAME` / `NEXUS_ADMIN_PASSWORD`（或 `admin_override`）可在启动时同步更新管理员账号。
    pub async fn load_or_init(
        data_dir: &Path,
        admin_username_env: Option<String>,
        admin_password_env: Option<String>,
    ) -> Result<(Self, Option<(String, String)>), String> {
        let _ = fs::create_dir_all(data_dir);
        let file_path = data_dir.join(RELAY_USERS_FILE_NAME);
        let mut generated_initial_creds: Option<(String, String)> = None;

        let mut data = if file_path.is_file() {
            let raw = fs::read_to_string(&file_path)
                .map_err(|e| format!("读取 {} 失败: {e}", file_path.display()))?;
            serde_json::from_str::<RelayUsersFile>(&raw)
                .map_err(|e| format!("解析 {} 失败: {e}", file_path.display()))?
        } else {
            Self::migrate_from_legacy_or_default(data_dir)
        };

        let mut dirty = !file_path.is_file();

        // 同步环境变量中的管理员用户名/密码（100% 兼容云端部署密文环境变量配置）
        if let Some(u_raw) = admin_username_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let clean_u = validate_username(u_raw)?;
            if data.admin.username != clean_u {
                data.admin.username = clean_u;
                data.admin.updated_at = now_ms();
                dirty = true;
            }
        }
        if data.admin.username.trim().is_empty() {
            data.admin.username = "admin".to_string();
            dirty = true;
        }

        if let Some(pw_raw) = admin_password_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let matches_existing = !data.admin.password_hash.trim().is_empty()
                && verify_password_async(pw_raw.to_string(), data.admin.password_hash.clone())
                    .await;
            if !matches_existing {
                data.admin.password_hash = hash_password_async(pw_raw.to_string()).await;
                data.admin.session_token_hash = String::new();
                data.admin.updated_at = now_ms();
                dirty = true;
            }
        } else if data.admin.password_hash.trim().is_empty() {
            let initial_pw = generate_readable_password(20);
            data.admin.password_hash = hash_password_async(initial_pw.clone()).await;
            data.admin.updated_at = now_ms();
            generated_initial_creds = Some((data.admin.username.clone(), initial_pw));
            dirty = true;
        }

        if dirty {
            Self::persist_file(&file_path, &data)?;
        }

        Ok((
            Self {
                file_path,
                state: RwLock::new(data),
                write_lock: tokio::sync::Mutex::new(()),
            },
            generated_initial_creds,
        ))
    }

    fn migrate_from_legacy_or_default(data_dir: &Path) -> RelayUsersFile {
        let now = now_ms();
        let mut admin_username = "admin".to_string();
        let mut admin_password_hash = String::new();
        let mut admin_session_hash = String::new();
        let mut admin_ingress = IngressMode::Google;

        if let Ok(raw_cfg) = fs::read_to_string(data_dir.join("config.json"))
            && let Ok(val) = serde_json::from_str::<Value>(&raw_cfg)
        {
            if let Some(u) = val
                .get("adminUsername")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                admin_username = u.to_ascii_lowercase();
            }
            if let Some(h) = val
                .get("adminPasswordHash")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                admin_password_hash = h.to_string();
            }
            if let Some(tok) = val
                .get("remoteAdminToken")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| s.len() >= 16)
            {
                admin_session_hash = sha256_hex(tok);
            }
            if let Some(m) = val.get("ingressMode").and_then(Value::as_str)
                && let Ok(parsed) = IngressMode::parse_str(m)
            {
                admin_ingress = parsed;
            }
        }

        let mut accounts = BTreeMap::new();
        if let Ok(raw_tenants) = fs::read_to_string(data_dir.join("tenants.json"))
            && let Ok(val) = serde_json::from_str::<Value>(&raw_tenants)
            && let Some(map) = val.get("tenants").and_then(Value::as_object)
        {
            for (slug_key, item) in map {
                let Ok(slug) = validate_tenant_slug(slug_key) else {
                    continue;
                };
                let tenant_cfg_path = data_dir.join("tenants").join(&slug).join("config.json");
                let mut pw_hash = String::new();
                let mut tok_hash = String::new();
                let mut ingress = IngressMode::Google;
                if let Ok(t_raw) = fs::read_to_string(&tenant_cfg_path)
                    && let Ok(t_val) = serde_json::from_str::<Value>(&t_raw)
                {
                    if let Some(h) = t_val
                        .get("adminPasswordHash")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        pw_hash = h.to_string();
                    }
                    if let Some(tok) = t_val
                        .get("remoteAdminToken")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| s.len() >= 16)
                    {
                        tok_hash = sha256_hex(tok);
                    }
                    if let Some(m) = t_val.get("ingressMode").and_then(Value::as_str)
                        && let Ok(parsed) = IngressMode::parse_str(m)
                    {
                        ingress = parsed;
                    }
                }
                if pw_hash.is_empty() {
                    continue;
                }
                let username = item
                    .get("username")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| slug.clone());
                let label = item
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&slug)
                    .to_string();
                let note = item
                    .get("note")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                let enabled = item.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                let created_at = item.get("createdAt").and_then(Value::as_u64).unwrap_or(now);
                let updated_at = item.get("updatedAt").and_then(Value::as_u64).unwrap_or(now);
                accounts.insert(
                    slug.clone(),
                    RelayAccountRecord {
                        slug,
                        username,
                        label,
                        note,
                        password_hash: pw_hash,
                        session_token_hash: tok_hash,
                        enabled,
                        ingress_mode: ingress,
                        created_at,
                        updated_at,
                    },
                );
            }
        }

        RelayUsersFile {
            version: 1,
            admin: RelayAdminRecord {
                username: admin_username,
                password_hash: admin_password_hash,
                session_token_hash: admin_session_hash,
                ingress_mode: admin_ingress,
                updated_at: now,
            },
            accounts,
            min_client_version: None,
        }
    }

    fn persist_file(path: &Path, data: &RelayUsersFile) -> Result<(), String> {
        let json_str = serde_json::to_string_pretty(data)
            .map_err(|e| format!("序列化中继账号文件失败: {e}"))?;
        write_private_file_atomic(path, &format!("{json_str}\n"))
    }

    pub async fn admin_username(&self) -> String {
        self.state.read().await.admin.username.clone()
    }

    pub async fn min_client_version(&self) -> Option<String> {
        self.state.read().await.min_client_version.clone()
    }

    pub async fn set_min_client_version(
        &self,
        raw: Option<&str>,
    ) -> Result<Option<String>, RelayStoreError> {
        let normalized = match raw.map(str::trim).filter(|s| !s.is_empty()) {
            Some(v) => Some(
                crate::updater::normalize_semver(v)
                    .ok_or_else(|| RelayStoreError::bad_request("最低版本号格式非法（示例：2.1.0）"))?,
            ),
            None => None,
        };
        let _write_guard = self.write_lock.lock().await;
        let mut guard = self.state.write().await;
        let mut next = guard.clone();
        next.min_client_version = normalized.clone();
        Self::persist_file(&self.file_path, &next).map_err(RelayStoreError::internal)?;
        *guard = next;
        Ok(normalized)
    }

    pub async fn lookup_bearer(&self, raw_token: &str) -> Option<RelayAuthIdentity> {
        let trimmed = raw_token.trim();
        if trimmed.len() < 16 {
            return None;
        }
        let provided_hash = sha256_hex(trimmed);
        let guard = self.state.read().await;
        if !guard.admin.session_token_hash.is_empty()
            && safe_equal(&guard.admin.session_token_hash, &provided_hash)
        {
            return Some(RelayAuthIdentity {
                is_admin: true,
                key: String::new(),
                slug: String::new(),
                username: guard.admin.username.clone(),
                ingress_mode: guard.admin.ingress_mode,
            });
        }
        for acc in guard.accounts.values() {
            if acc.enabled
                && !acc.session_token_hash.is_empty()
                && safe_equal(&acc.session_token_hash, &provided_hash)
            {
                return Some(RelayAuthIdentity {
                    is_admin: false,
                    key: acc.slug.clone(),
                    slug: acc.slug.clone(),
                    username: acc.username.clone(),
                    ingress_mode: acc.ingress_mode,
                });
            }
        }
        None
    }

    pub async fn routing_ingress_for(&self, account_key: &str) -> Option<IngressMode> {
        let guard = self.state.read().await;
        if account_key.is_empty() {
            return Some(guard.admin.ingress_mode);
        }
        guard
            .accounts
            .get(account_key)
            .filter(|a| a.enabled)
            .map(|a| a.ingress_mode)
    }

    pub async fn set_ingress_mode(&self, account_key: &str, mode: IngressMode) {
        let _w = self.write_lock.lock().await;
        let mut guard = self.state.write().await;
        let mut next = guard.clone();
        let changed = if account_key.is_empty() {
            if next.admin.ingress_mode != mode {
                next.admin.ingress_mode = mode;
                next.admin.updated_at = now_ms();
                true
            } else {
                false
            }
        } else if let Some(acc) = next.accounts.get_mut(account_key) {
            if acc.ingress_mode != mode {
                acc.ingress_mode = mode;
                acc.updated_at = now_ms();
                true
            } else {
                false
            }
        } else {
            false
        };
        if changed && Self::persist_file(&self.file_path, &next).is_ok() {
            *guard = next;
        }
    }

    /// 仅校验用户名与口令（严格防枚举：单次 PBKDF2 恒定工作量 + 锁外校验），不轮换会话令牌、零写盘副作用。
    pub async fn verify_credentials(
        &self,
        username: &str,
        password: &str,
    ) -> Option<VerifiedRelayAccount> {
        let clean_user = username.trim().to_ascii_lowercase();
        if clean_user.is_empty() || password.is_empty() {
            dummy_verify_password_async(password.to_string()).await;
            return None;
        }

        enum Candidate {
            Admin {
                username: String,
                hash: String,
                ingress_mode: IngressMode,
            },
            Account {
                slug: String,
                username: String,
                hash: String,
                ingress_mode: IngressMode,
            },
            Missing,
        }

        let cand = {
            let guard = self.state.read().await;
            if guard.admin.username.eq_ignore_ascii_case(&clean_user)
                && !guard.admin.password_hash.is_empty()
            {
                Candidate::Admin {
                    username: guard.admin.username.clone(),
                    hash: guard.admin.password_hash.clone(),
                    ingress_mode: guard.admin.ingress_mode,
                }
            } else if let Some(acc) = guard
                .accounts
                .values()
                .find(|a| a.enabled && a.username.eq_ignore_ascii_case(&clean_user))
                .filter(|a| !a.password_hash.is_empty())
            {
                Candidate::Account {
                    slug: acc.slug.clone(),
                    username: acc.username.clone(),
                    hash: acc.password_hash.clone(),
                    ingress_mode: acc.ingress_mode,
                }
            } else {
                Candidate::Missing
            }
        };

        match cand {
            Candidate::Missing => {
                dummy_verify_password_async(password.to_string()).await;
                None
            }
            Candidate::Admin {
                username,
                hash,
                ingress_mode,
            } => {
                if !verify_password_async(password.to_string(), hash.clone()).await {
                    return None;
                }
                Some(VerifiedRelayAccount {
                    is_admin: true,
                    slug: String::new(),
                    username,
                    ingress_mode,
                    verified_password_hash: hash,
                })
            }
            Candidate::Account {
                slug,
                username,
                hash,
                ingress_mode,
            } => {
                if !verify_password_async(password.to_string(), hash.clone()).await {
                    return None;
                }
                Some(VerifiedRelayAccount {
                    is_admin: false,
                    slug,
                    username,
                    ingress_mode,
                    verified_password_hash: hash,
                })
            }
        }
    }

    /// 为已通过口令校验的账号签发并原子落盘新的会话令牌（同时使该账号旧令牌失效）。
    pub async fn issue_session_token(
        &self,
        verified: &VerifiedRelayAccount,
    ) -> Option<RelayLoginSuccess> {
        let _w = self.write_lock.lock().await;
        let mut guard = self.state.write().await;
        let mut next = guard.clone();
        let session_token = random_token_b64url("nxr_");
        let token_hash = sha256_hex(&session_token);
        let now = now_ms();

        let (username, slug, ingress_mode) = if verified.is_admin {
            if next.admin.password_hash != verified.verified_password_hash {
                return None;
            }
            next.admin.session_token_hash = token_hash;
            next.admin.updated_at = now;
            (
                next.admin.username.clone(),
                String::new(),
                next.admin.ingress_mode,
            )
        } else {
            let acc = next.accounts.get_mut(&verified.slug)?;
            if !acc.enabled || acc.password_hash != verified.verified_password_hash {
                return None;
            }
            acc.session_token_hash = token_hash;
            acc.updated_at = now;
            (acc.username.clone(), acc.slug.clone(), acc.ingress_mode)
        };

        Self::persist_file(&self.file_path, &next).ok()?;
        *guard = next;
        Some(RelayLoginSuccess {
            is_admin: verified.is_admin,
            slug,
            username,
            session_token,
            ingress_mode,
        })
    }

    /// 统一账号密码登录（严格防枚举：单次 PBKDF2 恒定工作量 + 锁外校验）。
    pub async fn authenticate(&self, username: &str, password: &str) -> Option<RelayLoginSuccess> {
        let verified = self.verify_credentials(username, password).await?;
        self.issue_session_token(&verified).await
    }

    pub async fn change_password(
        &self,
        identity: &RelayAuthIdentity,
        current_password: &str,
        new_password: &str,
    ) -> Result<String, RelayStoreError> {
        let now = now_ms();
        let scope_key = if identity.is_admin {
            "admin".to_string()
        } else {
            format!("acct:{}", identity.slug)
        };
        if is_change_pw_throttled(&scope_key, now) {
            return Err(RelayStoreError::too_many(
                "当前密码校验失败次数过多，请 1 分钟后再试",
            ));
        }
        if current_password.is_empty() || new_password.is_empty() {
            return Err(RelayStoreError::bad_request("请填写当前密码与新密码"));
        }
        if current_password == new_password {
            return Err(RelayStoreError::bad_request("新密码不能与当前密码相同"));
        }
        validate_password_for_user(new_password, Some(&identity.username))
            .map_err(RelayStoreError::bad_request)?;

        let expected_hash = {
            let guard = self.state.read().await;
            if identity.is_admin {
                guard.admin.password_hash.clone()
            } else {
                guard
                    .accounts
                    .get(&identity.slug)
                    .map(|a| a.password_hash.clone())
                    .unwrap_or_default()
            }
        };
        if expected_hash.is_empty() {
            return Err(RelayStoreError::bad_request("账号尚未配置密码"));
        }

        if !verify_password_async(current_password.to_string(), expected_hash.clone()).await {
            record_change_pw_failure(&scope_key, now_ms());
            return Err(RelayStoreError::unauthorized("当前密码不正确"));
        }
        clear_change_pw_failures(&scope_key);

        let new_hash = hash_password_async(new_password.to_string()).await;
        let new_session = random_token_b64url("nxr_");
        let new_session_hash = sha256_hex(&new_session);

        let _w = self.write_lock.lock().await;
        let mut guard = self.state.write().await;
        let mut next = guard.clone();
        if identity.is_admin {
            if next.admin.password_hash != expected_hash {
                return Err(RelayStoreError::bad_request("密码状态已变更，请重试"));
            }
            next.admin.password_hash = new_hash;
            next.admin.session_token_hash = new_session_hash;
            next.admin.updated_at = now_ms();
        } else {
            let acc = next
                .accounts
                .get_mut(&identity.slug)
                .ok_or_else(|| RelayStoreError::not_found("账号不存在"))?;
            if acc.password_hash != expected_hash {
                return Err(RelayStoreError::bad_request("密码状态已变更，请重试"));
            }
            acc.password_hash = new_hash;
            acc.session_token_hash = new_session_hash;
            acc.updated_at = now_ms();
        }
        Self::persist_file(&self.file_path, &next).map_err(RelayStoreError::internal)?;
        *guard = next;
        Ok(new_session)
    }

    pub async fn list_accounts(&self) -> Vec<RelayAccountPublic> {
        let guard = self.state.read().await;
        guard
            .accounts
            .values()
            .map(|a| RelayAccountPublic {
                slug: a.slug.clone(),
                username: a.username.clone(),
                label: a.label.clone(),
                note: a.note.clone(),
                enabled: a.enabled,
                ingress_mode: a.ingress_mode,
                created_at: a.created_at,
                updated_at: a.updated_at,
            })
            .collect()
    }

    pub async fn create_account(
        &self,
        raw_slug: &str,
        raw_password: Option<&str>,
        label: Option<&str>,
        note: Option<&str>,
        ingress_mode: IngressMode,
    ) -> Result<(RelayAccountPublic, String), RelayStoreError> {
        let slug = validate_tenant_slug(raw_slug).map_err(RelayStoreError::bad_request)?;
        let raw_pw_owned = match raw_password.map(str::trim).filter(|s| !s.is_empty()) {
            Some(p) => {
                validate_password_for_user(p, Some(&slug)).map_err(RelayStoreError::bad_request)?;
                p.to_string()
            }
            None => generate_readable_password(16),
        };
        let pw_hash = hash_password_async(raw_pw_owned.clone()).await;

        let _w = self.write_lock.lock().await;
        let mut guard = self.state.write().await;
        if guard.accounts.len() >= MAX_RELAY_ACCOUNTS {
            return Err(RelayStoreError::bad_request("子账号数量已达上限"));
        }
        if guard.admin.username.eq_ignore_ascii_case(&slug) {
            return Err(RelayStoreError::bad_request(
                "账号名不能与管理员账号冲突，请换一个名称",
            ));
        }
        if guard.accounts.contains_key(&slug)
            || guard
                .accounts
                .values()
                .any(|a| a.username.eq_ignore_ascii_case(&slug))
        {
            return Err(RelayStoreError::bad_request(format!(
                "账号 \"{slug}\" 已存在"
            )));
        }

        let now = now_ms();
        let clean_label = label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&slug)
            .chars()
            .take(48)
            .collect::<String>();
        let clean_note = note
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(160).collect::<String>());

        let rec = RelayAccountRecord {
            slug: slug.clone(),
            username: slug.clone(),
            label: clean_label.clone(),
            note: clean_note.clone(),
            password_hash: pw_hash,
            session_token_hash: String::new(),
            enabled: true,
            ingress_mode,
            created_at: now,
            updated_at: now,
        };
        let mut next = guard.clone();
        next.accounts.insert(slug.clone(), rec);
        Self::persist_file(&self.file_path, &next).map_err(RelayStoreError::internal)?;
        *guard = next;

        Ok((
            RelayAccountPublic {
                slug: slug.clone(),
                username: slug,
                label: clean_label,
                note: clean_note,
                enabled: true,
                ingress_mode,
                created_at: now,
                updated_at: now,
            },
            raw_pw_owned,
        ))
    }

    pub async fn update_account(
        &self,
        raw_slug: &str,
        enabled: Option<bool>,
        label: Option<&str>,
        note: Option<Option<&str>>,
        ingress_mode: Option<IngressMode>,
    ) -> Result<(RelayAccountPublic, bool /* should_kick */), RelayStoreError> {
        let slug = raw_slug.trim().to_ascii_lowercase();
        let _w = self.write_lock.lock().await;
        let mut guard = self.state.write().await;
        let mut next = guard.clone();
        let acc = next
            .accounts
            .get_mut(&slug)
            .ok_or_else(|| RelayStoreError::not_found("账号不存在"))?;
        let mut should_kick = false;
        if let Some(en) = enabled {
            if !en && acc.enabled {
                should_kick = true;
            }
            acc.enabled = en;
        }
        if let Some(l) = label.map(str::trim).filter(|s| !s.is_empty()) {
            acc.label = l.chars().take(48).collect();
        }
        if let Some(n_opt) = note {
            acc.note = n_opt
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(160).collect());
        }
        if let Some(m) = ingress_mode {
            acc.ingress_mode = m;
        }
        acc.updated_at = now_ms();
        let out = RelayAccountPublic {
            slug: acc.slug.clone(),
            username: acc.username.clone(),
            label: acc.label.clone(),
            note: acc.note.clone(),
            enabled: acc.enabled,
            ingress_mode: acc.ingress_mode,
            created_at: acc.created_at,
            updated_at: acc.updated_at,
        };
        Self::persist_file(&self.file_path, &next).map_err(RelayStoreError::internal)?;
        *guard = next;
        Ok((out, should_kick))
    }

    pub async fn reset_account_password(
        &self,
        raw_slug: &str,
        raw_password: Option<&str>,
    ) -> Result<(RelayAccountPublic, String), RelayStoreError> {
        let slug = raw_slug.trim().to_ascii_lowercase();
        let username = {
            let guard = self.state.read().await;
            guard
                .accounts
                .get(&slug)
                .map(|a| a.username.clone())
                .ok_or_else(|| RelayStoreError::not_found("账号不存在"))?
        };
        let next_pw = match raw_password.map(str::trim).filter(|s| !s.is_empty()) {
            Some(p) => {
                validate_password_for_user(p, Some(&username))
                    .map_err(RelayStoreError::bad_request)?;
                p.to_string()
            }
            None => generate_readable_password(16),
        };
        let pw_hash = hash_password_async(next_pw.clone()).await;

        let _w = self.write_lock.lock().await;
        let mut guard = self.state.write().await;
        let mut next = guard.clone();
        let acc = next
            .accounts
            .get_mut(&slug)
            .ok_or_else(|| RelayStoreError::not_found("账号不存在"))?;
        acc.password_hash = pw_hash;
        acc.session_token_hash = String::new();
        acc.updated_at = now_ms();
        let out = RelayAccountPublic {
            slug: acc.slug.clone(),
            username: acc.username.clone(),
            label: acc.label.clone(),
            note: acc.note.clone(),
            enabled: acc.enabled,
            ingress_mode: acc.ingress_mode,
            created_at: acc.created_at,
            updated_at: acc.updated_at,
        };
        Self::persist_file(&self.file_path, &next).map_err(RelayStoreError::internal)?;
        *guard = next;
        Ok((out, next_pw))
    }

    pub async fn delete_account(&self, raw_slug: &str) -> Result<(), RelayStoreError> {
        let slug = raw_slug.trim().to_ascii_lowercase();
        let _w = self.write_lock.lock().await;
        let mut guard = self.state.write().await;
        let mut next = guard.clone();
        if next.accounts.remove(&slug).is_none() {
            return Err(RelayStoreError::not_found("账号不存在"));
        }
        Self::persist_file(&self.file_path, &next).map_err(RelayStoreError::internal)?;
        *guard = next;
        Ok(())
    }

    pub fn format_account_summary(
        acc: &RelayAccountPublic,
        base_url: &str,
        online: bool,
        connected_at: Option<u64>,
    ) -> Value {
        let clean_base = base_url.trim_end_matches('/');
        let space_url = format!("{clean_base}/t/{}", acc.slug);
        let mcp_url = format!("{space_url}/mcp");
        json!({
            "slug": acc.slug,
            "username": acc.username,
            "label": acc.label,
            "note": acc.note,
            "enabled": acc.enabled,
            "hasPassword": true,
            "createdAt": acc.created_at,
            "updatedAt": acc.updated_at,
            "mcpUrl": mcp_url,
            "remoteUrl": space_url,
            "ingressMode": acc.ingress_mode.as_str(),
            "online": online,
            "connectedAt": connected_at,
            "pairingLocked": true,
            "authorizedClients": 0,
            "nodeCount": usize::from(online),
            "onlineNodeCount": usize::from(online),
            "targetCount": 0,
            "activeSessions": 0,
            "pendingApprovalsCount": 0,
        })
    }
}
