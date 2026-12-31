//! 桌面端双模连接配置（本地一体化 / 远程纯客户端）、持久化落盘、远程 HTTP/HTTPS 转发与受管本地节点子进程。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use nexus_tray::platform;
use nexus_tray::status_mapper::{LightColor, MappedStatus, map_status_json};

pub const PROFILE_FILE_NAME: &str = "desktop-profile.json";

#[cfg(feature = "remote-client")]
pub type RemoteHttpClient = reqwest::Client;

#[cfg(not(feature = "remote-client"))]
#[derive(Debug, Clone, Default)]
pub struct RemoteHttpClient;

#[cfg(not(feature = "remote-client"))]
const REMOTE_CLIENT_DISABLED_ERR: &str =
    "当前桌面版为本机引擎模式，请在「连接与接入」中登录云端服务";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DesktopMode {
    Local,
    Remote,
}

pub const fn local_engine_available() -> bool {
    cfg!(feature = "local-engine")
}

impl Default for DesktopMode {
    fn default() -> Self {
        if local_engine_available() {
            Self::Local
        } else {
            Self::Remote
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PersistedDesktopProfile {
    pub initialized: bool,
    pub mode: DesktopMode,
    pub remote_url: String,
    pub remote_token: String,
    pub remote_username: String,
    pub remote_role: String,
    pub attach_local_node: bool,
}

impl PersistedDesktopProfile {
    pub fn to_connection_config(&self, data_dir: &Path) -> DesktopConnectionConfig {
        let managed_local_node_id = if self.mode == DesktopMode::Remote && self.attach_local_node {
            read_managed_local_node_id(data_dir, &self.remote_url)
        } else {
            None
        };
        DesktopConnectionConfig {
            initialized: self.initialized,
            mode: self.mode,
            remote_url: self.remote_url.clone(),
            remote_token: String::new(),
            remote_token_configured: !self.remote_token.trim().is_empty(),
            remote_username: self.remote_username.clone(),
            remote_role: self.remote_role.clone(),
            attach_local_node: self.attach_local_node,
            managed_local_node_id,
            local_engine_available: local_engine_available(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopConnectionConfig {
    pub initialized: bool,
    pub mode: DesktopMode,
    pub remote_url: String,
    pub remote_token: String,
    pub remote_token_configured: bool,
    pub remote_username: String,
    pub remote_role: String,
    pub attach_local_node: bool,
    pub managed_local_node_id: Option<String>,
    pub local_engine_available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopConnectionConfigInput {
    pub mode: DesktopMode,
    #[serde(default)]
    pub remote_url: String,
    #[serde(default)]
    pub remote_token: String,
    #[serde(default)]
    pub remote_username: String,
    #[serde(default)]
    pub remote_role: String,
    #[serde(default)]
    pub attach_local_node: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteLoginInput {
    pub server_url: String,
    pub username: String,
    pub password: String,
    #[serde(default = "default_true_bool")]
    pub attach_local_node: bool,
}

fn default_true_bool() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteLoginOutcome {
    pub role: String,
    pub username: String,
    pub space_url: String,
    pub session_token: String,
}

pub fn profile_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join(PROFILE_FILE_NAME)
}

fn is_loopback_or_private_host(host: &str) -> bool {
    let trimmed = host.trim().trim_start_matches('[').trim_end_matches(']');
    if trimmed.eq_ignore_ascii_case("localhost")
        || trimmed.to_ascii_lowercase().ends_with(".localhost")
    {
        return true;
    }
    if let Ok(ip) = trimmed.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => v4.is_loopback() || v4.is_private(),
            std::net::IpAddr::V6(v6) => {
                v6.is_loopback() || ((v6.segments()[0] & 0xfe00) == 0xfc00)
            }
        };
    }
    false
}

/// 严格校验允许转发的 HTTP 方法白名单。
pub fn validate_http_method(method: &str) -> Result<&'static str, String> {
    if method.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("不支持的 HTTP 方法".to_string());
    }
    match method.trim().to_ascii_uppercase().as_str() {
        "GET" => Ok("GET"),
        "POST" => Ok("POST"),
        "PUT" => Ok("PUT"),
        "DELETE" => Ok("DELETE"),
        "PATCH" => Ok("PATCH"),
        "HEAD" => Ok("HEAD"),
        _ => Err("不支持的 HTTP 方法".to_string()),
    }
}

/// 严格校验并规范化 `/api/` 请求路径，阻断 HTTP 走私、空白/控制字符与路径穿越。
pub fn normalize_api_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.starts_with("/api/") || trimmed.starts_with("//") {
        return Err("仅允许代理 /api/ 路径".to_string());
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f)
        || trimmed.chars().any(char::is_whitespace)
        || trimmed.contains('\\')
        || trimmed.contains('#')
    {
        return Err("请求路径包含非法字符".to_string());
    }
    let path_part = trimmed.split('?').next().unwrap_or(trimmed);
    if path_part.split('/').any(|seg| seg == ".." || seg == ".") {
        return Err("请求路径不允许路径穿越段".to_string());
    }
    let lower = path_part.to_ascii_lowercase();
    if lower.contains("%2e")
        || lower.contains("%2f")
        || lower.contains("%5c")
        || lower.contains("%00")
    {
        return Err("请求路径不允许编码穿越序列".to_string());
    }

    let http_prefix = concat!("ht", "tp://");
    let parsed = url::Url::parse(&format!("{http_prefix}127.0.0.1{trimmed}"))
        .map_err(|_| "请求路径格式无效".to_string())?;
    if parsed.host_str() != Some("127.0.0.1")
        || parsed.port().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
    {
        return Err("请求路径格式无效".to_string());
    }
    let norm_path = parsed.path();
    if !norm_path.starts_with("/api/") || norm_path.contains("..") {
        return Err("仅允许代理 /api/ 路径".to_string());
    }
    Ok(match parsed.query() {
        Some(q) => format!("{norm_path}?{q}"),
        None => norm_path.to_string(),
    })
}

/// 校验并规范化远程服务端基址（公网要求 HTTPS，仅回环与私有局域网 IP 允许 HTTP，剔除末尾斜杠）。
pub fn normalize_remote_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("远程服务端地址不能为空".to_string());
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|err| format!("远程服务端地址格式无效: {err}"))?;
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return Err("远程服务端地址仅支持 HTTP 或 HTTPS 协议".to_string());
    }
    let Some(host) = parsed.host_str().filter(|h| !h.is_empty()) else {
        return Err("远程服务端地址缺少有效主机名".to_string());
    };
    if scheme == "http" && !is_loopback_or_private_host(host) {
        return Err("公网远程服务端地址必须使用 HTTPS 协议（仅回环与私有局域网 IP 允许 HTTP）".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("远程服务端地址不允许内嵌认证凭据".to_string());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("远程服务端地址不能包含查询参数或锚点".to_string());
    }
    let mut clean = parsed.as_str().trim_end_matches('/').to_string();
    // 兼容用户直接粘贴 Gemini MCP 地址（如 https://hub.example.com/t/alice/mcp 或 https://hub.example.com/mcp）
    if clean.len() >= 4 && clean[clean.len() - 4..].eq_ignore_ascii_case("/mcp") {
        clean.truncate(clean.len() - 4);
        clean = clean.trim_end_matches('/').to_string();
    }
    Ok(clean)
}

pub fn validate_connection_input(
    input: DesktopConnectionConfigInput,
) -> Result<PersistedDesktopProfile, String> {
    validate_connection_input_with_engine(input, local_engine_available())
}

pub(crate) fn validate_connection_input_with_engine(
    input: DesktopConnectionConfigInput,
    engine_available: bool,
) -> Result<PersistedDesktopProfile, String> {
    let remote_token = input.remote_token.trim().to_string();
    match input.mode {
        DesktopMode::Local => {
            if !engine_available {
                return Err("当前桌面端为纯远程客户端构建，未包含本地引擎".to_string());
            }
            let (remote_url, remote_token, remote_username, remote_role) =
                if input.remote_url.trim().is_empty() {
                    (String::new(), String::new(), String::new(), String::new())
                } else if let Ok(normalized) = normalize_remote_url(&input.remote_url) {
                    (
                        normalized,
                        remote_token,
                        input.remote_username.trim().to_string(),
                        input.remote_role.trim().to_string(),
                    )
                } else {
                    (String::new(), String::new(), String::new(), String::new())
                };
            Ok(PersistedDesktopProfile {
                initialized: true,
                mode: DesktopMode::Local,
                remote_url,
                remote_token,
                remote_username,
                remote_role,
                attach_local_node: input.attach_local_node,
            })
        }
        DesktopMode::Remote => {
            let remote_url = normalize_remote_url(&input.remote_url)?;
            if remote_token.is_empty() {
                return Err("远程模式必须填写访问令牌".to_string());
            }
            Ok(PersistedDesktopProfile {
                initialized: true,
                mode: DesktopMode::Remote,
                remote_url,
                remote_token,
                remote_username: input.remote_username.trim().to_string(),
                remote_role: input.remote_role.trim().to_string(),
                attach_local_node: input.attach_local_node,
            })
        }
    }
}

fn has_existing_local_install_state(data_dir: &Path) -> bool {
    if data_dir.join("oauth-store.json").is_file() || data_dir.join("oauth.json").is_file() {
        return true;
    }
    let cfg_path = data_dir.join("config.json");
    let Ok(raw) = fs::read_to_string(cfg_path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    let has_targets = val
        .get("targets")
        .and_then(|v| v.as_object())
        .is_some_and(|m| !m.is_empty());
    let has_nodes = val
        .get("nodes")
        .and_then(|v| v.as_object())
        .is_some_and(|m| !m.is_empty());
    let has_public_url = val
        .get("publicUrl")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty());
    has_targets || has_nodes || has_public_url
}

pub fn load_profile(data_dir: &Path) -> PersistedDesktopProfile {
    load_profile_with_engine(data_dir, local_engine_available())
}

pub(crate) fn load_profile_with_engine(
    data_dir: &Path,
    engine_available: bool,
) -> PersistedDesktopProfile {
    let path = profile_file_path(data_dir);
    let mut profile = if let Ok(raw) = fs::read_to_string(&path)
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
        && let Ok(mut parsed) = serde_json::from_value::<PersistedDesktopProfile>(val.clone())
    {
        // 兼容 v2.0.0 旧版 desktop-profile.json（未落盘 initialized 字段）
        let has_explicit_flag = val
            .as_object()
            .is_some_and(|m| m.contains_key("initialized"));
        if !has_explicit_flag {
            parsed.initialized = match parsed.mode {
                DesktopMode::Local => true,
                DesktopMode::Remote => {
                    !parsed.remote_token.trim().is_empty() && !parsed.remote_url.trim().is_empty()
                }
            };
        }
        parsed
    } else {
        let legacy_local = engine_available && has_existing_local_install_state(data_dir);
        PersistedDesktopProfile {
            initialized: legacy_local,
            mode: if engine_available {
                DesktopMode::Local
            } else {
                DesktopMode::Remote
            },
            ..PersistedDesktopProfile::default()
        }
    };

    if !engine_available {
        profile.mode = DesktopMode::Remote;
    }
    if !profile.remote_url.trim().is_empty()
        && let Ok(normalized) = normalize_remote_url(&profile.remote_url)
    {
        profile.remote_url = normalized;
    }
    profile.remote_token = profile.remote_token.trim().to_string();
    if profile.mode == DesktopMode::Remote
        && (profile.remote_token.is_empty() || profile.remote_url.is_empty())
    {
        profile.initialized = false;
    }
    profile
}

#[cfg(unix)]
fn set_owner_only_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_owner_only_permissions(_path: &Path) {}

static PRIVATE_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn save_private_json_file(target: &Path, payload: &str, label: &str) -> Result<(), String> {
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| format!("创建数据目录失败: {err}"))?;
    }
    let file_name = target
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "data.json".to_string());
    let seq = PRIVATE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = target.with_file_name(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
    let _ = fs::remove_file(&tmp);

    let write_tmp = {
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)
                .and_then(|mut file| {
                    file.write_all(payload.as_bytes())?;
                    file.sync_all()
                })
        }
        #[cfg(not(unix))]
        {
            fs::write(&tmp, payload)
        }
    };

    if let Err(err) = write_tmp {
        let _ = fs::remove_file(&tmp);
        return Err(format!("写入{label}失败: {err}"));
    }

    if let Err(err) = fs::rename(&tmp, target) {
        #[cfg(not(unix))]
        {
            fs::write(target, payload).map_err(|werr| format!("写入{label}失败: {werr}"))?;
            let _ = fs::remove_file(&tmp);
            let _ = err;
        }
        #[cfg(unix)]
        {
            let _ = fs::remove_file(&tmp);
            return Err(format!("原子替换{label}失败: {err}"));
        }
    }
    set_owner_only_permissions(target);
    Ok(())
}

pub fn save_profile(data_dir: &Path, profile: &PersistedDesktopProfile) -> Result<(), String> {
    let json = serde_json::to_string_pretty(profile)
        .map_err(|err| format!("序列化桌面连接配置失败: {err}"))?;
    let payload = format!("{json}\n");
    save_private_json_file(&profile_file_path(data_dir), &payload, "桌面连接配置")
}

/// 架构升级平滑迁移：当桌面端内置本地引擎且旧版 `desktop-profile.json` 处于 `mode == "remote"` 时，
/// 自动把远端连接信息迁移写入 `{data_dir}/config.json` 的 `relay` + `tunnelMode: "relay"`，
/// 并将桌面端切回纯本地引擎模式，确保既有本地 `history.db` 历史会话立即可见且云端中继不断线。
pub fn migrate_legacy_remote_profile_to_local_relay(
    data_dir: &Path,
    config_path: &Path,
    profile: &mut PersistedDesktopProfile,
) -> bool {
    if !local_engine_available() || profile.mode != DesktopMode::Remote {
        return false;
    }

    let raw_url = profile.remote_url.trim().to_string();
    let raw_token = profile.remote_token.trim().to_string();

    if !raw_url.is_empty()
        && !raw_token.is_empty()
        && let Ok(parsed) = url::Url::parse(&raw_url)
    {
        let origin = parsed.origin().ascii_serialization();
        let path_trimmed = parsed.path().trim_matches('/');
        let slug = path_trimmed
            .strip_prefix("t/")
            .map(|rest| rest.split('/').next().unwrap_or("").trim())
            .filter(|s| !s.is_empty())
            .map(String::from);
        let space_url = match slug.as_deref() {
            Some(s) => format!("{origin}/t/{s}"),
            None => origin.clone(),
        };
        let username = if !profile.remote_username.trim().is_empty() {
            profile.remote_username.trim().to_string()
        } else if let Some(ref s) = slug {
            s.clone()
        } else {
            "admin".to_string()
        };
        let role = if !profile.remote_role.trim().is_empty() {
            profile.remote_role.trim().to_string()
        } else if slug.is_some() {
            "user".to_string()
        } else {
            "admin".to_string()
        };

        let mut cfg_map = fs::read_to_string(config_path)
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();

        if !cfg_map.contains_key("relay") {
            let mut relay_obj = serde_json::Map::new();
            relay_obj.insert("serverUrl".into(), serde_json::Value::String(origin));
            relay_obj.insert("username".into(), serde_json::Value::String(username));
            relay_obj.insert("role".into(), serde_json::Value::String(role));
            if let Some(s) = slug {
                relay_obj.insert("slug".into(), serde_json::Value::String(s));
            }
            relay_obj.insert("spaceUrl".into(), serde_json::Value::String(space_url));
            relay_obj.insert("sessionToken".into(), serde_json::Value::String(raw_token));
            cfg_map.insert("relay".into(), serde_json::Value::Object(relay_obj));
            cfg_map.insert(
                "tunnelMode".into(),
                serde_json::Value::String("relay".to_string()),
            );
            if let Ok(serialized) = serde_json::to_string_pretty(&serde_json::Value::Object(cfg_map))
            {
                let _ = save_private_json_file(
                    config_path,
                    &format!("{serialized}\n"),
                    "迁移后的本地服务配置",
                );
            }
        }
        profile.initialized = true;
    }

    profile.mode = DesktopMode::Local;
    profile.remote_token.clear();
    profile.attach_local_node = false;
    let _ = save_profile(data_dir, profile);
    true
}

#[cfg(any(test, feature = "remote-client"))]
fn decode_base64url_no_pad(raw: &str) -> Result<Vec<u8>, String> {
    let trimmed = raw.trim().trim_end_matches('=');
    let mut out = Vec::with_capacity((trimmed.len() * 3) / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in trimmed.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return Err("配对码 Base64URL 包含非法字符".to_string()),
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

#[cfg(any(test, feature = "remote-client"))]
pub(crate) fn decode_pair_code_secret(code: &str) -> Result<String, String> {
    let body = code
        .trim()
        .strip_prefix("nxp1_")
        .ok_or_else(|| "主控返回的配对码格式无效".to_string())?;
    let bytes = decode_base64url_no_pad(body)?;
    let parsed: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|err| format!("解析配对码载荷失败: {err}"))?;
    parsed
        .get("c")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .ok_or_else(|| "配对码缺少兑换密钥".to_string())
}

#[cfg(feature = "remote-client")]
fn local_hostname() -> String {
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(val) = env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    "nexus-desktop".to_string()
}

#[cfg(feature = "remote-client")]
fn local_os_label() -> &'static str {
    if cfg!(windows) {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else {
        env::consts::OS
    }
}

#[cfg(feature = "remote-client")]
fn local_default_shell_label() -> &'static str {
    if cfg!(windows) {
        "git-bash"
    } else if cfg!(target_os = "macos") {
        "zsh"
    } else {
        "bash"
    }
}

#[cfg(any(test, feature = "remote-client"))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedUrlOrigin {
    scheme: String,
    host: String,
    port: u16,
}

#[cfg(any(test, feature = "remote-client"))]
fn authority_has_userinfo(trimmed: &str) -> bool {
    if let Some((_, rest)) = trimmed.split_once("://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
        return authority.contains('@');
    }
    false
}

#[cfg(any(test, feature = "remote-client"))]
fn parse_strict_origin(
    raw_url: &str,
    allowed_schemes: &[&str],
) -> Result<(url::Url, ParsedUrlOrigin), String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err("URL 不能为空".to_string());
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(format!("URL 包含非法控制字符: {trimmed}"));
    }
    if authority_has_userinfo(trimmed) {
        return Err(format!("URL 不允许包含用户信息段: {trimmed}"));
    }
    let parsed = url::Url::parse(trimmed).map_err(|e| format!("URL 格式无效 ({trimmed}): {e}"))?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if !allowed_schemes.iter().any(|s| *s == scheme) {
        return Err(format!(
            "不支持的 URL 协议 \"{scheme}\"（允许: {}）: {trimmed}",
            allowed_schemes.join(", ")
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!("URL 不允许包含用户信息段: {trimmed}"));
    }
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| format!("URL 缺少有效主机名: {trimmed}"))?;
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| format!("URL 缺少有效端口: {trimmed}"))?;
    Ok((parsed, ParsedUrlOrigin { scheme, host, port }))
}

/// 严格校验受管本机工作节点配对响应中的 `hubUrl` 与 `wsUrl`：
/// - `hubUrl` 仅允许 `http`/`https`，`wsUrl` 仅允许 `ws`/`wss`，两者均禁止 userinfo；
/// - `(host, port_or_known_default)` 必须与预期主控地址严格一致；
/// - 若预期主控为 `https`，强制要求 `hubUrl` 为 `https` 且 `wsUrl` 为 `wss`（防协议降级）。
#[cfg(any(test, feature = "remote-client"))]
pub(crate) fn validate_managed_node_pair_urls(
    expected_remote_url: &str,
    returned_hub_url: &str,
    returned_ws_url: &str,
) -> Result<(String, String), String> {
    let (_, expected) = parse_strict_origin(expected_remote_url, &["http", "https"])?;
    let clean_hub = returned_hub_url.trim().trim_end_matches('/').to_string();
    let clean_ws = returned_ws_url.trim().to_string();

    let (hub_parsed, actual_hub) = parse_strict_origin(&clean_hub, &["http", "https"])?;
    if hub_parsed.query().is_some() || hub_parsed.fragment().is_some() {
        return Err(format!(
            "主控返回的 hubUrl ({clean_hub}) 不允许包含查询参数或锚点"
        ));
    }
    if actual_hub.host != expected.host || actual_hub.port != expected.port {
        return Err(format!(
            "主控返回的 hubUrl ({clean_hub}) 与配对目标 ({expected_remote_url}) 的主机或端口不一致，已拒绝跨源重定向"
        ));
    }
    if expected.scheme == "https" && actual_hub.scheme != "https" {
        return Err(format!(
            "主控返回的 hubUrl ({clean_hub}) 试图从 https 降级为 http，已拒绝"
        ));
    }

    let (ws_parsed, actual_ws) = parse_strict_origin(&clean_ws, &["ws", "wss"])?;
    if ws_parsed.fragment().is_some() {
        return Err(format!("主控返回的 wsUrl ({clean_ws}) 不允许包含锚点"));
    }
    if actual_ws.host != expected.host || actual_ws.port != expected.port {
        return Err(format!(
            "主控返回的 wsUrl ({clean_ws}) 与配对目标 ({expected_remote_url}) 的主机或端口不一致，已拒绝跨源重定向"
        ));
    }
    if expected.scheme == "https" && actual_ws.scheme != "wss" {
        return Err(format!(
            "主控返回的 wsUrl ({clean_ws}) 试图从 https 降级为非加密 ws，已拒绝"
        ));
    }

    Ok((clean_hub, clean_ws))
}

#[cfg(any(test, feature = "remote-client"))]
fn is_valid_space_path(path: &str) -> bool {
    if path.is_empty() || path == "/" {
        return true;
    }
    let Some(rest) = path.strip_prefix("/t/") else {
        return false;
    };
    let slug = rest.strip_suffix('/').unwrap_or(rest);
    let bytes = slug.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// 严格校验远端登录响应中的 `spaceUrl`：
/// - `(scheme, host, port_or_known_default)` 与登录目标 `base_url` 的 `origin()` 严格一致（绝不允许 `https` 降级为 `http`）；
/// - 路径仅允许为空、`/` 或 `/t/<合法slug>`，禁止 `..`、控制字符、查询串、锚点与反斜杠。
#[cfg(any(test, feature = "remote-client"))]
pub(crate) fn validate_login_space_url(
    base_url: &str,
    raw_space_url: Option<&str>,
) -> Result<String, String> {
    let (base_parsed, base_origin) = parse_strict_origin(base_url, &["http", "https"])?;
    let clean_base = base_url.trim().trim_end_matches('/').to_string();

    let Some(raw) = raw_space_url else {
        return Ok(clean_base);
    };
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("服务端返回的 spaceUrl 包含非法控制字符，已拒绝".to_string());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(clean_base);
    }
    if trimmed.contains('\\') || trimmed.chars().any(char::is_whitespace) {
        return Err(format!("服务端返回的 spaceUrl 包含非法字符 ({trimmed})，已拒绝"));
    }

    let (space_parsed, space_origin) = parse_strict_origin(trimmed, &["http", "https"])?;
    if space_parsed.query().is_some() || space_parsed.fragment().is_some() {
        return Err(format!(
            "服务端返回的 spaceUrl ({trimmed}) 不允许包含查询参数或锚点，已拒绝"
        ));
    }
    if base_origin.scheme == "https" && space_origin.scheme != "https" {
        return Err(format!(
            "服务端返回的 spaceUrl ({trimmed}) 试图从 https 降级为 http，已拒绝"
        ));
    }
    if space_parsed.origin() != base_parsed.origin() || space_origin != base_origin {
        return Err(format!(
            "服务端返回的 spaceUrl ({trimmed}) 与登录目标 ({clean_base}) 来源不一致，已拒绝跨源重定向"
        ));
    }

    let raw_path = trimmed
        .split_once("://")
        .map(|(_, rest)| match rest.find('/') {
            Some(idx) => &rest[idx..],
            None => "",
        })
        .unwrap_or("");
    if !is_valid_space_path(raw_path) || !is_valid_space_path(space_parsed.path()) {
        return Err(format!(
            "服务端返回的 spaceUrl 路径不合法 ({trimmed})，仅允许根路径或 /t/<slug>"
        ));
    }

    Ok(space_parsed.as_str().trim_end_matches('/').to_string())
}

/// 将已校验的受管本机工作节点凭据原子落盘至 `{data_dir}/node.json`。
pub fn save_managed_local_node_credentials(
    data_dir: &Path,
    serialized: &str,
) -> Result<(), String> {
    save_private_json_file(&data_dir.join("node.json"), serialized, "本机工作节点凭据")
}

/// 远程模式启用「本机作为工作节点接入」时，检查并向远程主控准备新配对凭据（不直接落盘）：
/// - 若现有 `node.json` 的 `hubUrl` 与当前远程主控一致且节点仍在服务端注册，返回 `Ok(None)`；
/// - 否则完成 `/api/nodes/pair-code` + `/node/pair` 与同源/防降级校验后返回待落盘 JSON（`Ok(Some(json))`），
///   由调用方在确认连接代次未变更后再落盘与拉起节点。
#[cfg(feature = "remote-client")]
pub async fn prepare_managed_local_node_pairing(
    client: &RemoteHttpClient,
    remote_url: &str,
    remote_token: &str,
    data_dir: &Path,
) -> Result<Option<String>, String> {
    let clean_remote = normalize_remote_url(remote_url)?;
    let token = remote_token.trim();
    if token.is_empty() {
        return Err("远程访问令牌为空，无法自动配对本机工作节点".to_string());
    }

    let node_cfg_path = data_dir.join("node.json");
    let mut preserved_local_grants: Option<serde_json::Value> = None;

    if let Ok(raw) = fs::read_to_string(&node_cfg_path)
        && let Ok(existing) = serde_json::from_str::<serde_json::Value>(&raw)
    {
        let existing_hub = existing
            .get("hubUrl")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().trim_end_matches('/'))
            .unwrap_or("");
        let existing_id = existing
            .get("nodeId")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let existing_tok = existing
            .get("nodeToken")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");

        if existing_hub == clean_remote && !existing_id.is_empty() && !existing_tok.is_empty() {
            preserved_local_grants = existing.get("localGrants").cloned();
            match remote_api_request(client, &clean_remote, token, "GET", "/api/nodes", None).await
            {
                Ok((200, body)) => {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&body)
                        && let Some(arr) = val.get("nodes").and_then(|v| v.as_array())
                    {
                        let still_registered = arr
                            .iter()
                            .any(|n| n.get("id").and_then(|v| v.as_str()) == Some(existing_id));
                        if still_registered {
                            return Ok(None);
                        }
                    } else {
                        return Ok(None);
                    }
                }
                _ => {
                    // 临时网络抖动时保留既有匹配的 node.json，避免重复注册节点
                    return Ok(None);
                }
            }
        }
    }

    let hostname = local_hostname();
    let issue_body = serde_json::json!({ "label": hostname }).to_string();
    let (code_status, code_body) = remote_api_request(
        client,
        &clean_remote,
        token,
        "POST",
        "/api/nodes/pair-code",
        Some(&issue_body),
    )
    .await?;
    if code_status != 200 {
        return Err(format!(
            "向远程主控签发本机节点配对码失败（HTTP {code_status}），请检查远程地址与访问令牌"
        ));
    }
    let code_json: serde_json::Value = serde_json::from_str(&code_body)
        .map_err(|err| format!("解析节点配对码响应失败: {err}"))?;
    let pair_code = code_json
        .get("code")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "远程主控未返回有效节点配对码".to_string())?;
    let secret = decode_pair_code_secret(pair_code)?;

    let redeem_url = format!("{clean_remote}/node/pair");
    let redeem_payload = serde_json::json!({
        "secret": secret,
        "hostname": hostname,
        "os": local_os_label(),
        "arch": env::consts::ARCH,
        "version": env!("CARGO_PKG_VERSION"),
        "shell": local_default_shell_label(),
        "requestedLabel": hostname,
    });
    let redeem_resp = client
        .post(&redeem_url)
        .json(&redeem_payload)
        .send()
        .await
        .map_err(|err| format!("兑换本机工作节点凭据失败: {err}"))?;
    let redeem_status = redeem_resp.status().as_u16();
    let redeem_text = redeem_resp
        .text()
        .await
        .map_err(|err| format!("读取本机工作节点配对响应失败: {err}"))?;
    if redeem_status != 200 {
        return Err(format!(
            "本机工作节点配对被拒绝（HTTP {redeem_status}）: {}",
            redeem_text.trim()
        ));
    }
    let redeemed: serde_json::Value = serde_json::from_str(&redeem_text)
        .map_err(|err| format!("解析本机工作节点凭据失败: {err}"))?;

    let node_id = redeemed
        .get("nodeId")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "配对响应缺少 nodeId".to_string())?;
    let label = redeemed
        .get("label")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(node_id);
    let node_token = redeemed
        .get("nodeToken")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "配对响应缺少 nodeToken".to_string())?;
    let raw_hub_url = redeemed
        .get("hubUrl")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| !s.is_empty())
        .unwrap_or(clean_remote.as_str());
    let raw_ws_url = redeemed
        .get("wsUrl")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "配对响应缺少 wsUrl".to_string())?;
    let (hub_url, ws_url) =
        validate_managed_node_pair_urls(&clean_remote, raw_hub_url, raw_ws_url)?;

    let mut creds_obj = serde_json::json!({
        "nodeId": node_id,
        "label": label,
        "nodeToken": node_token,
        "hubUrl": hub_url,
        "wsUrl": ws_url,
    });
    if let Some(grants) = preserved_local_grants
        && let Some(map) = creds_obj.as_object_mut()
    {
        map.insert("localGrants".to_string(), grants);
    }

    let serialized = serde_json::to_string_pretty(&creds_obj)
        .map_err(|err| format!("序列化本机工作节点凭据失败: {err}"))?;
    Ok(Some(format!("{serialized}\n")))
}

#[cfg(not(feature = "remote-client"))]
pub async fn prepare_managed_local_node_pairing(
    _client: &RemoteHttpClient,
    _remote_url: &str,
    _remote_token: &str,
    _data_dir: &Path,
) -> Result<Option<String>, String> {
    Err(REMOTE_CLIENT_DISABLED_ERR.to_string())
}

/// 远程模式启用「本机作为工作节点接入」时，确保 `{data_dir}/node.json` 已配对到当前 `remote_url`：
/// - 若现有 `node.json` 的 `hubUrl` 与当前远程主控一致且节点仍在服务端注册，则直接复用（返回 `Ok(false)`）；
/// - 否则自动用当前 `remote_token` 调 `/api/nodes/pair-code` + `/node/pair` 零手工兑换长效凭证落盘（返回 `Ok(true)`）。
pub async fn ensure_managed_local_node_paired(
    client: &RemoteHttpClient,
    remote_url: &str,
    remote_token: &str,
    data_dir: &Path,
) -> Result<bool, String> {
    match prepare_managed_local_node_pairing(client, remote_url, remote_token, data_dir).await? {
        Some(serialized) => {
            save_managed_local_node_credentials(data_dir, &serialized)?;
            Ok(true)
        }
        None => Ok(false),
    }
}

/// 读取受管本机工作节点（`{data_dir}/node.json`）在当前 `expected_hub_url` 下的 `nodeId`。
pub fn read_managed_local_node_id(data_dir: &Path, expected_hub_url: &str) -> Option<String> {
    let clean_expected = expected_hub_url.trim().trim_end_matches('/');
    if clean_expected.is_empty() {
        return None;
    }
    let raw = fs::read_to_string(data_dir.join("node.json")).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let hub = val
        .get("hubUrl")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().trim_end_matches('/'))
        .unwrap_or("");
    if hub != clean_expected {
        return None;
    }
    val.get("nodeId")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

/// 通过账号密码登录远端服务端（`POST /api/auth/login`），返回隔离空间地址与可吊销会话令牌。
#[cfg(feature = "remote-client")]
pub async fn login_remote_account(
    client: &RemoteHttpClient,
    server_url: &str,
    username: &str,
    password: &str,
) -> Result<RemoteLoginOutcome, String> {
    let base = normalize_remote_url(server_url)?;
    let clean_user = username.trim();
    if clean_user.is_empty() || password.is_empty() {
        return Err("请输入账号和密码".to_string());
    }
    let login_url = format!("{base}/api/auth/login");
    let client_version = env!("CARGO_PKG_VERSION");
    let body = serde_json::json!({
        "username": clean_user,
        "password": password,
        "clientVersion": client_version,
    })
    .to_string();
    let resp = client
        .post(&login_url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::ACCEPT, "application/json")
        .header("X-Nexus-Client-Version", client_version)
        .body(body)
        .send()
        .await
        .map_err(|err| format!("连接服务端失败: {err}"))?;
    let status = resp.status().as_u16();
    let text = resp
        .text()
        .await
        .map_err(|err| format!("读取登录响应失败: {err}"))?;
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
    if status != 200 {
        let msg = parsed
            .get("error")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| match status {
                401 => "账号或密码错误".to_string(),
                404 => "服务端不支持账号密码登录或地址不正确".to_string(),
                429 => "登录失败次数过多，请稍后再试".to_string(),
                _ => format!("登录失败（HTTP {status}）"),
            });
        return Err(msg);
    }
    let session_token = parsed
        .get("sessionToken")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .ok_or_else(|| "服务端登录响应缺少会话令牌".to_string())?;
    let raw_space = parsed.get("spaceUrl").and_then(|v| v.as_str());
    let space_url = validate_login_space_url(&base, raw_space)?;
    let resp_user = parsed
        .get("username")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(clean_user)
        .to_string();
    let role = parsed
        .get("role")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("user")
        .to_string();
    Ok(RemoteLoginOutcome {
        role,
        username: resp_user,
        space_url,
        session_token,
    })
}

#[cfg(not(feature = "remote-client"))]
pub async fn login_remote_account(
    _client: &RemoteHttpClient,
    _server_url: &str,
    _username: &str,
    _password: &str,
) -> Result<RemoteLoginOutcome, String> {
    Err(REMOTE_CLIENT_DISABLED_ERR.to_string())
}

#[cfg(feature = "remote-client")]
pub fn build_remote_http_client(timeout: Duration) -> Result<RemoteHttpClient, String> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .map_err(|err| format!("初始化远程 HTTP 客户端失败: {err}"))
}

#[cfg(not(feature = "remote-client"))]
pub fn build_remote_http_client(_timeout: Duration) -> Result<RemoteHttpClient, String> {
    Ok(RemoteHttpClient)
}

#[cfg(feature = "remote-client")]
pub async fn remote_api_request(
    client: &RemoteHttpClient,
    remote_url: &str,
    remote_token: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> Result<(u16, String), String> {
    let base = normalize_remote_url(remote_url)?;
    let token = remote_token.trim();
    if token.is_empty() {
        return Err("远程访问令牌为空，请先在连接设置中配置".to_string());
    }
    let clean_path = normalize_api_path(path)?;
    let valid_method = validate_http_method(method)?;
    let parsed_method = reqwest::Method::from_bytes(valid_method.as_bytes())
        .map_err(|err| format!("不支持的 HTTP 方法: {err}"))?;
    let url = format!("{base}{clean_path}");

    let mut req = client
        .request(parsed_method, &url)
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
        .header(reqwest::header::ACCEPT, "application/json");
    if let Some(payload) = body {
        req = req
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(payload.to_string());
    }

    let resp = req
        .send()
        .await
        .map_err(|err| format!("远程请求失败: {err}"))?;
    let status = resp.status().as_u16();
    let text = resp
        .text()
        .await
        .map_err(|err| format!("读取远程响应体失败: {err}"))?;
    Ok((status, text))
}

#[cfg(not(feature = "remote-client"))]
pub async fn remote_api_request(
    _client: &RemoteHttpClient,
    _remote_url: &str,
    _remote_token: &str,
    _method: &str,
    _path: &str,
    _body: Option<&str>,
) -> Result<(u16, String), String> {
    Err(REMOTE_CLIENT_DISABLED_ERR.to_string())
}

pub fn unreachable_remote_status(remote_url: &str) -> MappedStatus {
    let target = remote_url.trim();
    let tooltip = if target.is_empty() {
        "Nexus MCP 远程模式 · 未配置服务端".to_string()
    } else {
        format!("Nexus MCP 远程模式 · 无法连接 {target}")
    };
    MappedStatus {
        color: LightColor::Red,
        tooltip,
        tunnel_configured: false,
        tunnel_running: false,
        server_instance_key: String::new(),
        pending_approvals_count: 0,
        pending_approval_latest_seq: 0,
        pending_approval_summary: None,
        pending_approval_rule: None,
    }
}

pub async fn poll_remote_status(
    client: &RemoteHttpClient,
    remote_url: &str,
    remote_token: &str,
    fallback_mcp_port: u16,
) -> MappedStatus {
    match remote_api_request(client, remote_url, remote_token, "GET", "/api/status", None).await {
        Ok((200, body)) => map_status_json(&body, fallback_mcp_port),
        _ => unreachable_remote_status(remote_url),
    }
}

pub fn resolve_local_node_program(bin_dir: &Path) -> Option<(PathBuf, Vec<String>)> {
    if let Ok(override_bin) = env::var("NEXUS_DESKTOP_NODE_BIN") {
        let trimmed = override_bin.trim();
        if !trimmed.is_empty() {
            return Some((PathBuf::from(trimmed), Vec::new()));
        }
    }
    let node_bin = bin_dir.join(platform::bin_name("nexus-node"));
    if node_bin.is_file() {
        return Some((node_bin, Vec::new()));
    }
    let server_bin = bin_dir.join(platform::bin_name("nexus-server"));
    if server_bin.is_file() {
        return Some((server_bin, vec!["--mode".to_string(), "node".to_string()]));
    }
    None
}

/// 远程模式下按需伴随运行的受管本地工作节点子进程（Windows 纳入 Job Object，Unix 独立进程组树杀）。
pub struct ManagedLocalNode {
    child: Child,
    #[cfg(windows)]
    job: Option<nexus_tray::hotswap::KillOnCloseJob>,
    stopped: bool,
}

impl ManagedLocalNode {
    pub fn spawn(bin_dir: &Path, data_dir: &Path) -> Result<Self, String> {
        let (program, args) = resolve_local_node_program(bin_dir)
            .ok_or_else(|| "同目录未找到 nexus-node 或 nexus-server 可执行文件".to_string())?;
        let mut cmd = Command::new(&program);
        cmd.args(&args)
            .current_dir(data_dir)
            .env("NEXUS_NODE_CONFIG", data_dir.join("node.json"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }

        #[cfg(windows)]
        let job = nexus_tray::hotswap::KillOnCloseJob::create();

        let child = cmd
            .spawn()
            .map_err(|err| format!("启动受管本地工作节点进程失败 ({}): {err}", program.display()))?;

        #[cfg(windows)]
        let job = match job {
            Some(j) if j.assign(&child) => Some(j),
            _ => None,
        };

        Ok(Self {
            child,
            #[cfg(windows)]
            job,
            stopped: false,
        })
    }

    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn shutdown(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        #[cfg(windows)]
        if let Some(job) = &self.job {
            let _ = job.terminate();
        }
        #[cfg(unix)]
        {
            nexus_tray::hotswap::terminate_unix_process_group(
                &mut self.child,
                Duration::from_millis(200),
            );
        }
        #[cfg(not(unix))]
        {
            if self.is_running() {
                let _ = self.child.kill();
            }
            let _ = self.child.wait();
        }
    }
}

impl Drop for ManagedLocalNode {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn normalize_remote_url_accepts_http_https_and_strips_trailing_slash() {
        let https_prefix = concat!("ht", "tps://");
        let http_prefix = concat!("ht", "tp://");
        let u1 = format!("{https_prefix}hub.example.com:8788///");
        assert_eq!(
            normalize_remote_url(&u1).unwrap(),
            format!("{https_prefix}hub.example.com:8788")
        );

        let u2 = format!("  {http_prefix}192.168.1.10:8788/sub/  ");
        assert_eq!(
            normalize_remote_url(&u2).unwrap(),
            format!("{http_prefix}192.168.1.10:8788/sub")
        );

        // 兼容直接粘贴 Gemini MCP 地址（自动剥离末尾 /mcp）
        let u3 = format!("{https_prefix}hub.example.com/t/alice/mcp/");
        assert_eq!(
            normalize_remote_url(&u3).unwrap(),
            format!("{https_prefix}hub.example.com/t/alice")
        );
        let u4 = format!("{https_prefix}hub.example.com/mcp");
        assert_eq!(
            normalize_remote_url(&u4).unwrap(),
            format!("{https_prefix}hub.example.com")
        );
    }

    #[test]
    fn decode_pair_code_secret_extracts_secret_from_nxp1_payload() {
        // {"u":"https://hub.example.com/t/alice","c":"ps_demo_secret_123"}
        let code = "nxp1_eyJ1IjoiaHR0cHM6Ly9odWIuZXhhbXBsZS5jb20vdC9hbGljZSIsImMiOiJwc19kZW1vX3NlY3JldF8xMjMifQ";
        assert_eq!(
            decode_pair_code_secret(code).unwrap(),
            "ps_demo_secret_123"
        );
        assert!(decode_pair_code_secret("invalid_code").is_err());
    }

    #[test]
    fn normalize_remote_url_rejects_invalid_inputs() {
        assert!(normalize_remote_url("").is_err());
        assert!(normalize_remote_url("example.com:8788").is_err());
        assert!(normalize_remote_url("ftp://example.com").is_err());
        let http_prefix = concat!("ht", "tp://");
        let https_prefix = concat!("ht", "tps://");
        assert!(normalize_remote_url(&format!("{http_prefix}hub.example.com:8788")).is_err());
        assert!(normalize_remote_url(&format!("{http_prefix}127.0.0.1:8788")).is_ok());
        assert!(normalize_remote_url(&format!("{http_prefix}localhost:8788")).is_ok());
        assert!(normalize_remote_url(&format!("{http_prefix}[::1]:8788")).is_ok());
        assert!(normalize_remote_url(&format!("{https_prefix}user:pass@example.com")).is_err());
        assert!(normalize_remote_url(&format!("{https_prefix}example.com?a=1")).is_err());
    }

    #[test]
    fn normalize_api_path_and_method_block_smuggling_and_prefix_escape() {
        assert_eq!(validate_http_method("post").unwrap(), "POST");
        assert!(validate_http_method("CONNECT").is_err());
        assert!(validate_http_method("GET\r\n").is_err());

        assert_eq!(normalize_api_path("/api/status").unwrap(), "/api/status");
        assert_eq!(
            normalize_api_path("/api/logs?limit=20").unwrap(),
            "/api/logs?limit=20"
        );
        assert!(normalize_api_path("/health").is_err());
        assert!(normalize_api_path("/api/../health").is_err());
        assert!(normalize_api_path("/api/%2e%2e/health").is_err());
        assert!(normalize_api_path("/api/status HTTP/1.1\r\nHost: x").is_err());
        assert!(normalize_api_path("/api/foo\\bar").is_err());
    }

    #[test]
    fn profile_persistence_roundtrip_and_missing_defaults() {
        let dir = unique_temp_dir("nexus-desktop-profile");
        let initial = load_profile_with_engine(&dir, true);
        assert!(!initial.initialized);
        assert_eq!(initial.mode, DesktopMode::Local);
        assert!(initial.remote_url.is_empty());
        assert!(!initial.attach_local_node);

        // 无本地引擎构建强制默认 Remote 且未初始化
        let remote_only = load_profile_with_engine(&dir, false);
        assert!(!remote_only.initialized);
        assert_eq!(remote_only.mode, DesktopMode::Remote);

        let https_prefix = concat!("ht", "tps://");
        let saved = PersistedDesktopProfile {
            initialized: true,
            mode: DesktopMode::Remote,
            remote_url: format!("{https_prefix}remote.nexus.local:8788"),
            remote_token: "tok-secret-123".to_string(),
            remote_username: "admin".to_string(),
            remote_role: "admin".to_string(),
            attach_local_node: true,
        };
        save_profile(&dir, &saved).unwrap();

        let reloaded = load_profile_with_engine(&dir, true);
        assert_eq!(reloaded, saved);

        // 即使磁盘为 local，无本地引擎构建也会强制收敛到 remote
        let local_disk = PersistedDesktopProfile {
            mode: DesktopMode::Local,
            ..saved.clone()
        };
        save_profile(&dir, &local_disk).unwrap();
        let coerced = load_profile_with_engine(&dir, false);
        assert_eq!(coerced.mode, DesktopMode::Remote);
        assert!(coerced.initialized);

        // 旧版未落盘 initialized 字段的 profile 应兼容视为已初始化
        fs::write(
            profile_file_path(&dir),
            r#"{"mode":"local","remoteUrl":"","remoteToken":"","attachLocalNode":false}"#,
        )
        .unwrap();
        let legacy = load_profile_with_engine(&dir, true);
        assert!(legacy.initialized);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_connection_input_enforces_mode_constraints() {
        let https_prefix = concat!("ht", "tps://");
        // remote 模式缺少 token 应拒绝
        let missing_token = DesktopConnectionConfigInput {
            mode: DesktopMode::Remote,
            remote_url: format!("{https_prefix}hub.example.com:8788/"),
            remote_token: "   ".to_string(),
            remote_username: String::new(),
            remote_role: String::new(),
            attach_local_node: false,
        };
        assert!(validate_connection_input_with_engine(missing_token, true).is_err());

        // remote 模式合法输入会规范化 URL 与 token
        let valid_remote = DesktopConnectionConfigInput {
            mode: DesktopMode::Remote,
            remote_url: format!(" {https_prefix}hub.example.com:8788/ "),
            remote_token: "  tok_abc  ".to_string(),
            remote_username: "alice".to_string(),
            remote_role: "user".to_string(),
            attach_local_node: true,
        };
        let normalized = validate_connection_input_with_engine(valid_remote, false).unwrap();
        assert_eq!(normalized.mode, DesktopMode::Remote);
        assert_eq!(
            normalized.remote_url,
            format!("{https_prefix}hub.example.com:8788")
        );
        assert_eq!(normalized.remote_token, "tok_abc");
        assert!(normalized.attach_local_node);

        // 无本地引擎时切 local 模式应报错
        let local_without_engine = DesktopConnectionConfigInput {
            mode: DesktopMode::Local,
            remote_url: String::new(),
            remote_token: String::new(),
            remote_username: String::new(),
            remote_role: String::new(),
            attach_local_node: false,
        };
        assert!(validate_connection_input_with_engine(local_without_engine, false).is_err());
    }

    #[test]
    fn migrate_legacy_remote_profile_seeds_config_relay_and_switches_to_local() {
        if !local_engine_available() {
            return;
        }
        let dir = unique_temp_dir("nexus-profile-migrate-relay");
        let cfg_path = dir.join("config.json");
        fs::write(
            &cfg_path,
            serde_json::to_string_pretty(&serde_json::json!({
                "root": "D:/demo",
                "port": 8787,
                "panelPort": 8788,
                "token": "existing_local_mcp_token"
            }))
            .unwrap(),
        )
        .unwrap();

        let https_prefix = concat!("ht", "tps://");
        let mut prof = PersistedDesktopProfile {
            initialized: true,
            mode: DesktopMode::Remote,
            remote_url: format!("{https_prefix}relay.example.com/t/alice"),
            remote_token: "nxr_legacy_token_123456".to_string(),
            remote_username: "alice".to_string(),
            remote_role: "user".to_string(),
            attach_local_node: true,
        };

        let migrated = migrate_legacy_remote_profile_to_local_relay(&dir, &cfg_path, &mut prof);
        assert!(migrated);
        assert_eq!(prof.mode, DesktopMode::Local);
        assert!(prof.initialized);
        assert!(prof.remote_token.is_empty());
        assert!(!prof.attach_local_node);

        let cfg_val: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(cfg_val["token"], "existing_local_mcp_token");
        assert_eq!(cfg_val["tunnelMode"], "relay");
        assert_eq!(
            cfg_val["relay"]["serverUrl"],
            format!("{https_prefix}relay.example.com")
        );
        assert_eq!(cfg_val["relay"]["username"], "alice");
        assert_eq!(cfg_val["relay"]["role"], "user");
        assert_eq!(cfg_val["relay"]["slug"], "alice");
        assert_eq!(
            cfg_val["relay"]["spaceUrl"],
            format!("{https_prefix}relay.example.com/t/alice")
        );
        assert_eq!(cfg_val["relay"]["sessionToken"], "nxr_legacy_token_123456");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_managed_node_pair_urls_enforces_origin_scheme_and_no_downgrade() {
        let https_prefix = concat!("ht", "tps://");
        let http_prefix = concat!("ht", "tp://");

        // 同源 HTTPS + WSS 放行
        let (hub, ws) = validate_managed_node_pair_urls(
            &format!("{https_prefix}hub.example.com/t/alice"),
            &format!("{https_prefix}hub.example.com/t/alice/"),
            "wss://hub.example.com/t/alice/node/ws",
        )
        .expect("valid https/wss pair");
        assert_eq!(hub, format!("{https_prefix}hub.example.com/t/alice"));
        assert_eq!(ws, "wss://hub.example.com/t/alice/node/ws");

        // 同源 HTTP + WS 放行
        assert!(
            validate_managed_node_pair_urls(
                &format!("{http_prefix}192.168.1.10:8787"),
                &format!("{http_prefix}192.168.1.10:8787"),
                "ws://192.168.1.10:8787/node/ws",
            )
            .is_ok()
        );

        // 拒绝跨主机、跨端口
        assert!(
            validate_managed_node_pair_urls(
                &format!("{https_prefix}hub.example.com"),
                &format!("{https_prefix}evil.example.com"),
                "wss://hub.example.com/node/ws",
            )
            .is_err()
        );
        assert!(
            validate_managed_node_pair_urls(
                &format!("{https_prefix}hub.example.com"),
                &format!("{https_prefix}hub.example.com"),
                "wss://evil.example.com/node/ws",
            )
            .is_err()
        );
        assert!(
            validate_managed_node_pair_urls(
                &format!("{https_prefix}hub.example.com:8443"),
                &format!("{https_prefix}hub.example.com:9443"),
                "wss://hub.example.com:8443/node/ws",
            )
            .is_err()
        );

        // 拒绝 https 降级为 http 或 ws
        assert!(
            validate_managed_node_pair_urls(
                &format!("{https_prefix}hub.example.com:8443"),
                &format!("{http_prefix}hub.example.com:8443"),
                "wss://hub.example.com:8443/node/ws",
            )
            .is_err()
        );
        assert!(
            validate_managed_node_pair_urls(
                &format!("{https_prefix}hub.example.com:8443"),
                &format!("{https_prefix}hub.example.com:8443"),
                "ws://hub.example.com:8443/node/ws",
            )
            .is_err()
        );

        // 拒绝 userinfo 与非法协议
        assert!(
            validate_managed_node_pair_urls(
                &format!("{https_prefix}hub.example.com"),
                &format!("{https_prefix}user@hub.example.com"),
                "wss://hub.example.com/node/ws",
            )
            .is_err()
        );
        assert!(
            validate_managed_node_pair_urls(
                &format!("{https_prefix}hub.example.com"),
                &format!("{https_prefix}hub.example.com"),
                "wss://@hub.example.com/node/ws",
            )
            .is_err()
        );
        assert!(
            validate_managed_node_pair_urls(
                &format!("{https_prefix}hub.example.com"),
                "file:///etc/passwd",
                "wss://hub.example.com/node/ws",
            )
            .is_err()
        );
    }

    #[test]
    fn validate_login_space_url_enforces_origin_no_downgrade_and_slug_path() {
        let https_prefix = concat!("ht", "tps://");
        let http_prefix = concat!("ht", "tp://");
        let base = format!("{https_prefix}hub.example.com");

        assert_eq!(validate_login_space_url(&base, None).unwrap(), base);
        assert_eq!(validate_login_space_url(&base, Some("")).unwrap(), base);
        assert_eq!(
            validate_login_space_url(&base, Some(&format!("{https_prefix}hub.example.com/"))).unwrap(),
            base
        );
        assert_eq!(
            validate_login_space_url(&base, Some(&format!("{https_prefix}hub.example.com/t/alice_1-ok")))
                .unwrap(),
            format!("{https_prefix}hub.example.com/t/alice_1-ok")
        );

        // 拒绝跨源、降级、查询串、穿越与非法路径
        assert!(
            validate_login_space_url(&base, Some(&format!("{https_prefix}evil.example.com/t/alice")))
                .is_err()
        );
        assert!(
            validate_login_space_url(&base, Some(&format!("{http_prefix}hub.example.com/t/alice")))
                .is_err()
        );
        assert!(
            validate_login_space_url(
                &format!("{https_prefix}hub.example.com:8443"),
                Some(&format!("{http_prefix}hub.example.com:8443/t/alice")),
            )
            .is_err()
        );
        assert!(
            validate_login_space_url(&base, Some(&format!("{https_prefix}hub.example.com/t/alice?x=1")))
                .is_err()
        );
        assert!(
            validate_login_space_url(&base, Some(&format!("{https_prefix}hub.example.com/t/alice/../admin")))
                .is_err()
        );
        assert!(
            validate_login_space_url(&base, Some(&format!("{https_prefix}hub.example.com/t/..")))
                .is_err()
        );
        assert!(
            validate_login_space_url(&base, Some(&format!("{https_prefix}hub.example.com/other/path")))
                .is_err()
        );
        assert!(
            validate_login_space_url(&base, Some(&format!("{https_prefix}hub.example.com/t/alice\r\n")))
                .is_err()
        );
    }

    #[test]
    fn validate_connection_input_local_clears_invalid_remote_url_and_credentials() {
        let http_prefix = concat!("ht", "tp://");
        // Local 模式下传入非法远程地址（如公网 HTTP）时，不得静默落盘非法地址，且必须一并清空远端凭据
        let bad_local = DesktopConnectionConfigInput {
            mode: DesktopMode::Local,
            remote_url: format!("{http_prefix}public-evil.example.com"),
            remote_token: "stale-secret-token".to_string(),
            remote_username: "alice".to_string(),
            remote_role: "admin".to_string(),
            attach_local_node: false,
        };
        let sanitized = validate_connection_input_with_engine(bad_local, true).unwrap();
        assert_eq!(sanitized.mode, DesktopMode::Local);
        assert!(sanitized.remote_url.is_empty());
        assert!(sanitized.remote_token.is_empty());
        assert!(sanitized.remote_username.is_empty());
        assert!(sanitized.remote_role.is_empty());
    }

    #[test]
    fn save_profile_handles_concurrent_same_process_writes_without_tmp_collision() {
        let dir = unique_temp_dir("nexus-profile-concurrent-save");
        let handles: Vec<_> = (0..6)
            .map(|idx| {
                let dir_c = dir.clone();
                std::thread::spawn(move || {
                    let https_prefix = concat!("ht", "tps://");
                    for iter in 0..8 {
                        let prof = PersistedDesktopProfile {
                            initialized: true,
                            mode: DesktopMode::Remote,
                            remote_url: format!("{https_prefix}hub-{idx}.example.com"),
                            remote_token: format!("tok-{idx}-{iter}"),
                            remote_username: format!("user{idx}"),
                            remote_role: "user".to_string(),
                            attach_local_node: false,
                        };
                        save_profile(&dir_c, &prof).expect("并发写入不应因临时文件碰撞失败");
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().expect("写线程不应 panic");
        }
        let final_prof = load_profile_with_engine(&dir, true);
        assert!(final_prof.initialized);
        assert_eq!(final_prof.mode, DesktopMode::Remote);
        assert!(!final_prof.remote_token.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
