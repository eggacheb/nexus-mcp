//! 桌面端双模连接配置（本地一体化 / 远程纯客户端）、持久化落盘、远程 HTTP/HTTPS 转发与受管本地节点子进程。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use nexus_tray::platform;
use nexus_tray::status_mapper::{LightColor, MappedStatus, map_status_json};

pub const PROFILE_FILE_NAME: &str = "desktop-profile.json";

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
    pub mode: DesktopMode,
    pub remote_url: String,
    pub remote_token: String,
    pub attach_local_node: bool,
}

impl PersistedDesktopProfile {
    pub fn to_connection_config(&self) -> DesktopConnectionConfig {
        DesktopConnectionConfig {
            mode: self.mode,
            remote_url: self.remote_url.clone(),
            remote_token: String::new(),
            remote_token_configured: !self.remote_token.trim().is_empty(),
            attach_local_node: self.attach_local_node,
            local_engine_available: local_engine_available(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopConnectionConfig {
    pub mode: DesktopMode,
    pub remote_url: String,
    pub remote_token: String,
    pub remote_token_configured: bool,
    pub attach_local_node: bool,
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
    pub attach_local_node: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteConnectionTestResult {
    pub ok: bool,
    pub version: Option<String>,
    pub mcp_port: Option<u16>,
    pub node_count: Option<usize>,
    pub latency_ms: u64,
    pub error: Option<String>,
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
    let parsed = reqwest::Url::parse(&format!("{http_prefix}127.0.0.1{trimmed}"))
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
    let parsed = reqwest::Url::parse(trimmed)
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
    Ok(parsed.as_str().trim_end_matches('/').to_string())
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
            let remote_url = if input.remote_url.trim().is_empty() {
                String::new()
            } else {
                normalize_remote_url(&input.remote_url).unwrap_or_else(|_| {
                    input.remote_url.trim().trim_end_matches('/').to_string()
                })
            };
            Ok(PersistedDesktopProfile {
                mode: DesktopMode::Local,
                remote_url,
                remote_token,
                attach_local_node: input.attach_local_node,
            })
        }
        DesktopMode::Remote => {
            let remote_url = normalize_remote_url(&input.remote_url)?;
            if remote_token.is_empty() {
                return Err("远程模式必须填写访问令牌".to_string());
            }
            Ok(PersistedDesktopProfile {
                mode: DesktopMode::Remote,
                remote_url,
                remote_token,
                attach_local_node: input.attach_local_node,
            })
        }
    }
}

pub fn load_profile(data_dir: &Path) -> PersistedDesktopProfile {
    load_profile_with_engine(data_dir, local_engine_available())
}

pub(crate) fn load_profile_with_engine(
    data_dir: &Path,
    engine_available: bool,
) -> PersistedDesktopProfile {
    let path = profile_file_path(data_dir);
    let mut profile = fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<PersistedDesktopProfile>(&raw).ok())
        .unwrap_or_else(|| PersistedDesktopProfile {
            mode: if engine_available {
                DesktopMode::Local
            } else {
                DesktopMode::Remote
            },
            ..PersistedDesktopProfile::default()
        });

    if !engine_available {
        profile.mode = DesktopMode::Remote;
    }
    if !profile.remote_url.trim().is_empty()
        && let Ok(normalized) = normalize_remote_url(&profile.remote_url)
    {
        profile.remote_url = normalized;
    }
    profile.remote_token = profile.remote_token.trim().to_string();
    profile
}

#[cfg(unix)]
fn set_owner_only_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_owner_only_permissions(_path: &Path) {}

pub fn save_profile(data_dir: &Path, profile: &PersistedDesktopProfile) -> Result<(), String> {
    fs::create_dir_all(data_dir).map_err(|err| format!("创建数据目录失败: {err}"))?;
    let json = serde_json::to_string_pretty(profile)
        .map_err(|err| format!("序列化桌面连接配置失败: {err}"))?;
    let payload = format!("{json}\n");
    let target = profile_file_path(data_dir);
    let tmp = data_dir.join(format!(".{PROFILE_FILE_NAME}.tmp.{}", std::process::id()));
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
            fs::write(&tmp, &payload)
        }
    };

    if let Err(err) = write_tmp {
        let _ = fs::remove_file(&tmp);
        return Err(format!("写入桌面连接配置失败: {err}"));
    }

    if let Err(err) = fs::rename(&tmp, &target) {
        #[cfg(not(unix))]
        {
            fs::write(&target, &payload)
                .map_err(|werr| format!("写入桌面连接配置失败: {werr}"))?;
            let _ = fs::remove_file(&tmp);
            let _ = err;
        }
        #[cfg(unix)]
        {
            let _ = fs::remove_file(&tmp);
            return Err(format!("原子替换桌面连接配置失败: {err}"));
        }
    }
    set_owner_only_permissions(&target);
    Ok(())
}

pub fn build_remote_http_client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .map_err(|err| format!("初始化远程 HTTP 客户端失败: {err}"))
}

pub async fn remote_api_request(
    client: &reqwest::Client,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteStatusSummary {
    pub version: Option<String>,
    pub mcp_port: Option<u16>,
    pub node_count: Option<usize>,
}

pub fn parse_remote_status_summary(raw: &str) -> Result<RemoteStatusSummary, String> {
    let val: serde_json::Value =
        serde_json::from_str(raw).map_err(|err| format!("远程 /api/status 响应不是有效 JSON: {err}"))?;
    let version = val
        .get("version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let mcp_port = val
        .get("service")
        .and_then(|s| s.get("port"))
        .and_then(|v| v.as_u64())
        .and_then(|n| u16::try_from(n).ok());
    let node_count = val
        .get("nodeCount")
        .and_then(|v| v.as_u64())
        .and_then(|n| usize::try_from(n).ok());
    Ok(RemoteStatusSummary {
        version,
        mcp_port,
        node_count,
    })
}

pub async fn test_remote_connection(
    remote_url: &str,
    remote_token: &str,
) -> Result<RemoteConnectionTestResult, String> {
    let base = match normalize_remote_url(remote_url) {
        Ok(url) => url,
        Err(err) => {
            return Ok(RemoteConnectionTestResult {
                ok: false,
                version: None,
                mcp_port: None,
                node_count: None,
                latency_ms: 0,
                error: Some(err),
            });
        }
    };
    let token = remote_token.trim();
    if token.is_empty() {
        return Ok(RemoteConnectionTestResult {
            ok: false,
            version: None,
            mcp_port: None,
            node_count: None,
            latency_ms: 0,
            error: Some("远程访问令牌不能为空".to_string()),
        });
    }

    let client = build_remote_http_client(Duration::from_secs(8))?;
    let started = Instant::now();
    let result = remote_api_request(&client, &base, token, "GET", "/api/status", None).await;
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    match result {
        Ok((200, body)) => match parse_remote_status_summary(&body) {
            Ok(summary) => Ok(RemoteConnectionTestResult {
                ok: true,
                version: summary.version,
                mcp_port: summary.mcp_port,
                node_count: summary.node_count,
                latency_ms,
                error: None,
            }),
            Err(err) => Ok(RemoteConnectionTestResult {
                ok: false,
                version: None,
                mcp_port: None,
                node_count: None,
                latency_ms,
                error: Some(err),
            }),
        },
        Ok((401 | 403, _)) => Ok(RemoteConnectionTestResult {
            ok: false,
            version: None,
            mcp_port: None,
            node_count: None,
            latency_ms,
            error: Some("远程主控鉴权失败，请检查访问令牌".to_string()),
        }),
        Ok((status, _)) => {
            let msg = match status {
                404 => format!("远程主控返回 HTTP {status}（接口不存在，请检查服务端地址）"),
                500..=599 => format!("远程主控返回 HTTP {status}（服务端内部错误）"),
                _ => format!("远程主控返回 HTTP {status}（连接校验未通过）"),
            };
            Ok(RemoteConnectionTestResult {
                ok: false,
                version: None,
                mcp_port: None,
                node_count: None,
                latency_ms,
                error: Some(msg),
            })
        }
        Err(err) => Ok(RemoteConnectionTestResult {
            ok: false,
            version: None,
            mcp_port: None,
            node_count: None,
            latency_ms,
            error: Some(err),
        }),
    }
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
    client: &reqwest::Client,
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

/// 远程模式下按需伴随运行的受管本地节点子进程。
pub struct ManagedLocalNode {
    child: Child,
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

        let child = cmd
            .spawn()
            .map_err(|err| format!("启动受管本地节点进程失败 ({}): {err}", program.display()))?;
        Ok(Self { child })
    }

    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn shutdown(&mut self) {
        if !self.is_running() {
            return;
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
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
        assert_eq!(initial.mode, DesktopMode::Local);
        assert!(initial.remote_url.is_empty());
        assert!(!initial.attach_local_node);

        // 无本地引擎构建强制默认 Remote
        let remote_only = load_profile_with_engine(&dir, false);
        assert_eq!(remote_only.mode, DesktopMode::Remote);

        let https_prefix = concat!("ht", "tps://");
        let saved = PersistedDesktopProfile {
            mode: DesktopMode::Remote,
            remote_url: format!("{https_prefix}remote.nexus.local:8788"),
            remote_token: "tok-secret-123".to_string(),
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
            attach_local_node: false,
        };
        assert!(validate_connection_input_with_engine(missing_token, true).is_err());

        // remote 模式合法输入会规范化 URL 与 token
        let valid_remote = DesktopConnectionConfigInput {
            mode: DesktopMode::Remote,
            remote_url: format!(" {https_prefix}hub.example.com:8788/ "),
            remote_token: "  tok_abc  ".to_string(),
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
            attach_local_node: false,
        };
        assert!(validate_connection_input_with_engine(local_without_engine, false).is_err());
    }

    #[test]
    fn parse_remote_status_summary_extracts_version_port_and_nodes() {
        let body = r#"{
            "version": "0.7.0",
            "service": { "state": "running", "port": 8787 },
            "nodeCount": 3
        }"#;
        let summary = parse_remote_status_summary(body).unwrap();
        assert_eq!(summary.version.as_deref(), Some("0.7.0"));
        assert_eq!(summary.mcp_port, Some(8787));
        assert_eq!(summary.node_count, Some(3));
    }
}
