//! 配置模型、路径解析、跨平台 Shell 探测与未知字段无损写盘（100% 兼容既有 `config.json` 并扩展 `nodes`）。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{SecondsFormat, Utc};
use nexus_executor::{CommandPolicySpec, PathGrant, ShellSpec};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

pub const VERSION: &str = "0.7.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Debug,
    #[default]
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }

    pub fn upper_label(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "debug" => Some(Self::Debug),
            "info" => Some(Self::Info),
            "warn" => Some(Self::Warn),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TunnelMode {
    #[default]
    None,
    Quick,
    Tailscale,
    Named,
}

impl TunnelMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Quick => "quick",
            Self::Tailscale => "tailscale",
            Self::Named => "named",
        }
    }

    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "none" => Ok(Self::None),
            "quick" => Ok(Self::Quick),
            "tailscale" => Ok(Self::Tailscale),
            "named" => Ok(Self::Named),
            other => Err(format!(
                "config.json 的 tunnelMode 只支持 \"none\" / \"quick\" / \"tailscale\" / \"named\"，收到 {other:?}"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum IngressMode {
    #[default]
    Google,
    Any,
}

impl IngressMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::Any => "any",
        }
    }

    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "google" => Ok(Self::Google),
            "any" => Ok(Self::Any),
            other => Err(format!(
                "ingressMode 只支持 \"google\" / \"any\"，收到 {other:?}"
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TunnelConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloudflared_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_start: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_restart: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics_port: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum UpstreamTransport {
    #[default]
    #[serde(rename = "streamable-http")]
    StreamableHttp,
    #[serde(rename = "sse")]
    Sse,
}

impl UpstreamTransport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StreamableHttp => "streamable-http",
            Self::Sse => "sse",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamConfig {
    pub url: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub transport: UpstreamTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny: Option<Vec<String>>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamMediaConfig {
    #[serde(default = "default_max_image_mb")]
    pub max_image_mb: u64,
    #[serde(default = "default_max_total_mb")]
    pub max_total_mb: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_text_kb: Option<u64>,
}

fn default_max_image_mb() -> u64 {
    20
}
fn default_max_total_mb() -> u64 {
    128
}

impl Default for UpstreamMediaConfig {
    fn default() -> Self {
        Self {
            max_image_mb: 20,
            max_total_mb: 128,
            max_text_kb: Some(64),
        }
    }
}

impl UpstreamMediaConfig {
    pub fn resolved_max_image_bytes(&self) -> usize {
        (self.max_image_mb.clamp(1, 40) as usize) * 1024 * 1024
    }

    pub fn resolved_max_total_bytes(&self) -> usize {
        (self.max_total_mb.clamp(1, 512) as usize) * 1024 * 1024
    }

    pub fn resolved_max_text_bytes(&self) -> usize {
        (self.max_text_kb.unwrap_or(64).clamp(4, 1024) as usize) * 1024
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetConfig {
    #[serde(default)]
    pub id: String,
    #[serde(default = "default_local_node_id")]
    pub node_id: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

fn default_local_node_id() -> String {
    "local".to_string()
}

/// 已配对的远端设备节点持久化记录（仅保存 `tokenHash` SHA-256 十六进制摘要，绝不明文落盘）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeConfig {
    #[serde(default)]
    pub id: String,
    pub label: String,
    pub token_hash: String,
    #[serde(default)]
    pub restricted: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<PathGrant>,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConfig {
    pub root: String,
    pub transport: String,
    pub port: u16,
    pub panel_port: u16,
    pub token: String,
    pub shell: String,
    pub max_output_bytes: u64,
    pub default_timeout_ms: u64,
    pub log_level: LogLevel,
    pub ingress_mode: IngressMode,
    pub command_policy: CommandPolicySpec,
    pub tunnel_url: Option<String>,
    pub tailscale_url: Option<String>,
    pub tunnel_mode: Option<TunnelMode>,
    pub tunnel: Option<TunnelConfig>,
    pub upstreams: BTreeMap<String, UpstreamConfig>,
    pub upstream_media: Option<UpstreamMediaConfig>,
    pub targets: BTreeMap<String, TargetConfig>,
    pub allowed_paths: Vec<PathGrant>,
    pub require_target_binding: Option<bool>,
    pub public_url: Option<String>,
    pub nodes: BTreeMap<String, NodeConfig>,
}

impl AppConfig {
    pub fn effective_tunnel_mode(&self) -> TunnelMode {
        if let Some(m) = self.tunnel_mode {
            m
        } else if self.tunnel.is_some() {
            TunnelMode::Named
        } else {
            TunnelMode::None
        }
    }

    pub fn resolved_upstream_media(&self) -> UpstreamMediaConfig {
        self.upstream_media.clone().unwrap_or_default()
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeIdentity {
    pub version: &'static str,
    pub build_id: String,
    pub started_at: String,
    pub pid: u32,
}

pub fn get_runtime_identity() -> &'static RuntimeIdentity {
    static IDENTITY: OnceLock<RuntimeIdentity> = OnceLock::new();
    IDENTITY.get_or_init(|| {
        let build_id = std::env::current_exe()
            .ok()
            .and_then(|p| fs::read(p).ok())
            .map(|bytes| {
                let mut hasher = Sha256::new();
                hasher.update(&bytes);
                let hex = format!("{:x}", hasher.finalize());
                hex[..8].to_string()
            })
            .unwrap_or_else(|| "rust-dev".to_string());
        RuntimeIdentity {
            version: VERSION,
            build_id,
            started_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
            pid: std::process::id(),
        }
    })
}

pub fn default_data_dir() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    #[cfg(target_os = "macos")]
    {
        let s = exe_dir.to_string_lossy();
        if s.ends_with(".app/Contents/MacOS")
            && let Some(home) = std::env::var_os("HOME")
        {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("nexus-mcp");
        }
    }

    // 若位于 target/debug 或 target/release 开发目录，优先看当前工作目录是否有 config.json / package.json
    if let Ok(cwd) = std::env::current_dir()
        && (cwd.join("config.json").exists() || cwd.join("crates").is_dir())
    {
        return cwd;
    }
    exe_dir
}

pub fn config_file_path() -> PathBuf {
    if let Ok(override_path) = std::env::var("NEXUS_MCP_CONFIG") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    default_data_dir().join("config.json")
}

pub fn resolve_data_dir_from_config(cfg_path: &Path) -> PathBuf {
    cfg_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(default_data_dir)
}

pub fn resolve_log_dir(cfg_path: &Path) -> PathBuf {
    if let Ok(override_dir) = std::env::var("NEXUS_MCP_LOG_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    resolve_data_dir_from_config(cfg_path).join("logs")
}

pub fn write_private_file_atomic(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建目录失败 ({}): {e}", parent.display()))?;
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "data.json".to_string());
    let tmp = path.with_file_name(format!("{file_name}.tmp.{}.{ts}", std::process::id()));

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("写入临时文件失败: {e}"))?;
        f.write_all(content.as_bytes())
            .map_err(|e| format!("写入临时文件失败: {e}"))?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&tmp, content.as_bytes()).map_err(|e| format!("写入临时文件失败: {e}"))?;
    }

    let attempts = if cfg!(windows) { 5 } else { 1 };
    let mut last_err = None;
    for i in 0..attempts {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(err) => {
                if i + 1 < attempts {
                    std::thread::sleep(Duration::from_millis(30));
                    last_err = Some(err);
                    continue;
                }
                let _ = fs::remove_file(&tmp);
                return Err(format!("替换文件失败 ({}): {err}", path.display()));
            }
        }
    }
    let _ = fs::remove_file(&tmp);
    Err(format!(
        "替换文件失败: {}",
        last_err.map(|e| e.to_string()).unwrap_or_default()
    ))
}

fn generate_hex_token(bytes_len: usize) -> String {
    let mut buf = vec![0u8; bytes_len];
    rand::thread_rng().fill_bytes(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn supported_shells_for_platform() -> Vec<&'static str> {
    if cfg!(windows) {
        vec!["auto", "git-bash", "pwsh", "cmd"]
    } else if cfg!(target_os = "macos") {
        vec!["auto", "zsh", "bash"]
    } else {
        vec!["auto", "bash", "zsh", "sh"]
    }
}

pub fn validate_shell(shell: &str) -> Result<(), String> {
    let supported = supported_shells_for_platform();
    if supported.contains(&shell) {
        Ok(())
    } else {
        Err(format!(
            "当前平台不支持 shell={shell:?}，可选值：{}",
            supported.join(" / ")
        ))
    }
}

#[cfg(windows)]
fn find_git_bash_windows() -> Option<String> {
    if let Ok(override_path) = std::env::var("NEXUS_GIT_BASH") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() && Path::new(trimmed).is_file() {
            return Some(trimmed.to_string());
        }
    }
    let candidates = [
        r"C:\Program Files\Git\bin\bash.exe",
        r"C:\Program Files\Git\usr\bin\bash.exe",
        r"D:\Program Files\Git\bin\bash.exe",
        r"C:\Program Files (x86)\Git\bin\bash.exe",
    ];
    for c in candidates {
        if Path::new(c).is_file() {
            return Some(c.to_string());
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let p = PathBuf::from(local).join(r"Programs\Git\bin\bash.exe");
        if p.is_file() {
            return Some(p.to_string_lossy().into_owned());
        }
    }
    None
}

fn find_in_path(binary: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

/// 解析传给 `nexus_executor` 的具体 Shell 二进制与种类。
pub fn resolve_shell_spec(configured: &str) -> ShellSpec {
    #[cfg(windows)]
    {
        match configured {
            "git-bash" => {
                let prog = find_git_bash_windows().unwrap_or_else(|| "bash.exe".to_string());
                ShellSpec {
                    kind: "git-bash".to_string(),
                    program: prog,
                }
            }
            "pwsh" => {
                let prog = find_in_path("pwsh.exe").unwrap_or_else(|| "powershell.exe".to_string());
                ShellSpec {
                    kind: "pwsh".to_string(),
                    program: prog,
                }
            }
            "cmd" => {
                let prog = std::env::var("ComSpec").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".to_string());
                ShellSpec {
                    kind: "cmd".to_string(),
                    program: prog,
                }
            }
            _ => {
                if let Some(bash) = find_git_bash_windows() {
                    ShellSpec {
                        kind: "git-bash".to_string(),
                        program: bash,
                    }
                } else if let Some(pwsh) = find_in_path("pwsh.exe") {
                    ShellSpec {
                        kind: "pwsh".to_string(),
                        program: pwsh,
                    }
                } else {
                    ShellSpec {
                        kind: "pwsh".to_string(),
                        program: "powershell.exe".to_string(),
                    }
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        match configured {
            "zsh" => ShellSpec {
                kind: "zsh".to_string(),
                program: if Path::new("/bin/zsh").exists() {
                    "/bin/zsh".to_string()
                } else {
                    "zsh".to_string()
                },
            },
            "bash" => ShellSpec {
                kind: "bash".to_string(),
                program: if Path::new("/bin/bash").exists() {
                    "/bin/bash".to_string()
                } else {
                    "bash".to_string()
                },
            },
            "sh" => ShellSpec {
                kind: "sh".to_string(),
                program: "/bin/sh".to_string(),
            },
            _ => {
                if cfg!(target_os = "macos") && Path::new("/bin/zsh").exists() {
                    ShellSpec {
                        kind: "zsh".to_string(),
                        program: "/bin/zsh".to_string(),
                    }
                } else if Path::new("/bin/bash").exists() {
                    ShellSpec {
                        kind: "bash".to_string(),
                        program: "/bin/bash".to_string(),
                    }
                } else {
                    ShellSpec {
                        kind: "sh".to_string(),
                        program: "/bin/sh".to_string(),
                    }
                }
            }
        }
    }
}

pub fn configured_shell_label(configured: &str) -> String {
    resolve_shell_spec(configured).kind
}

pub fn host_os_label() -> &'static str {
    if cfg!(windows) {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else {
        std::env::consts::OS
    }
}

pub fn validate_target_id(id: &str) -> Result<(), String> {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 || !bytes[0].is_ascii_alphanumeric() {
        return Err(format!(
            "targetId {id:?} 非法：必须以字母或数字开头，长度 1-64，仅允许字母、数字、点、下划线与连字符"
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(format!(
            "targetId {id:?} 非法：仅允许字母、数字、点、下划线与连字符"
        ));
    }
    Ok(())
}

pub fn validate_node_id(id: &str) -> Result<(), String> {
    let trimmed = id.trim();
    if trimmed.eq_ignore_ascii_case("local") {
        return Err("nodeId 不能为保留字 \"local\"".to_string());
    }
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 || !bytes[0].is_ascii_alphanumeric() {
        return Err(format!(
            "nodeId {id:?} 非法：必须以字母或数字开头，长度 1-64，禁止包含冒号或斜杠"
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(format!(
            "nodeId {id:?} 非法：仅允许字母、数字、点、下划线与连字符"
        ));
    }
    Ok(())
}

pub fn validate_upstream_id(id: &str) -> Result<(), String> {
    let bytes = id.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 32
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(format!(
            "upstreamId {id:?} 非法：只允许 1-32 位字母、数字、下划线与连字符"
        ));
    }
    Ok(())
}

pub fn normalize_public_url(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(s) = raw else {
        return Ok(None);
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("publicUrl 不能包含空白字符".to_string());
    }
    let parsed = url::Url::parse(trimmed).map_err(|_| "publicUrl 不是合法 URL".to_string())?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err("publicUrl 仅支持 http:// 或 https:// 协议".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("publicUrl 禁止内嵌凭据（username/password）".to_string());
    }
    Ok(Some(trimmed.trim_end_matches('/').to_string()))
}

pub fn load_config_from_path(file: &Path) -> Result<AppConfig, String> {
    let raw_map: Map<String, Value> = if file.exists() {
        let content = fs::read_to_string(file)
            .map_err(|e| format!("读取 config.json 失败 ({}): {e}", file.display()))?;
        let val: Value = serde_json::from_str(&content)
            .map_err(|e| format!("config.json 解析失败 ({}): {e}", file.display()))?;
        val.as_object()
            .cloned()
            .ok_or_else(|| format!("config.json 顶层必须是 JSON 对象 ({})", file.display()))?
    } else {
        let data_dir = resolve_data_dir_from_config(file);
        let default_root = data_dir.join("workspace");
        let _ = fs::create_dir_all(&default_root);
        let token = generate_hex_token(16);
        let initial = json!({
            "root": default_root.to_string_lossy(),
            "transport": "http",
            "port": 8787,
            "panelPort": 8788,
            "token": token,
            "shell": "auto",
            "maxOutputBytes": 65536,
            "defaultTimeoutMs": 45000,
            "commandPolicy": { "allow": [], "deny": [], "onUnmatched": "deny" }
        });
        let _ = write_private_file_atomic(
            file,
            &format!("{}\n", serde_json::to_string_pretty(&initial).unwrap_or_default()),
        );
        initial.as_object().cloned().unwrap_or_default()
    };

    parse_config_map(&raw_map, file)
}

pub fn load_config() -> Result<AppConfig, String> {
    load_config_from_path(&config_file_path())
}

fn parse_config_map(raw: &Map<String, Value>, file: &Path) -> Result<AppConfig, String> {
    let env_root = std::env::var("NEXUS_MCP_ROOT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let file_root = match raw.get("root") {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Some(_) => return Err("config.json 的 root 必须是非空字符串".to_string()),
        None => None,
    };
    let fallback_root = resolve_data_dir_from_config(file);
    let raw_root_path = PathBuf::from(
        env_root
            .or(file_root)
            .unwrap_or_else(|| fallback_root.to_string_lossy().into_owned()),
    );
    let abs_root = if raw_root_path.is_absolute() {
        raw_root_path
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(raw_root_path)
    };
    let root = abs_root.to_string_lossy().into_owned();

    let transport = match raw.get("transport") {
        None => "http".to_string(),
        Some(Value::String(s)) if s == "http" || s == "stdio" => s.clone(),
        Some(other) => {
            return Err(format!(
                "config.json 的 transport 只支持 \"http\" 或 \"stdio\"，收到 {other}"
            ))
        }
    };

    let file_token = match raw.get("token") {
        None => String::new(),
        Some(Value::String(s)) => {
            if !s.is_empty() && s.chars().any(char::is_whitespace) {
                return Err("config.json 的 token 不能包含空白字符".to_string());
            }
            s.clone()
        }
        Some(_) => return Err("config.json 的 token 必须是字符串".to_string()),
    };
    let token = match std::env::var("NEXUS_MCP_TOKEN") {
        Ok(env_tok) if !env_tok.is_empty() => {
            if env_tok.chars().any(char::is_whitespace) {
                return Err("环境变量 NEXUS_MCP_TOKEN 不能包含空白字符".to_string());
            }
            env_tok
        }
        _ => file_token,
    };

    let port: u16 = if let Ok(env_p) = std::env::var("NEXUS_MCP_PORT")
        && !env_p.trim().is_empty()
    {
        env_p
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| "NEXUS_MCP_PORT 必须是 1-65535 的整数".to_string())?
    } else {
        match raw.get("port") {
            None => 8787,
            Some(v) => v
                .as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .filter(|&p| p > 0)
                .ok_or_else(|| "config.json 的 port 必须是 1-65535 的整数".to_string())?,
        }
    };

    let panel_port: u16 = match raw.get("panelPort") {
        None => {
            if port == 65535 {
                return Err(
                    "config.json 的 port 为 65535 时无法自动推导 panelPort，请显式指定 panelPort"
                        .to_string(),
                );
            }
            port + 1
        }
        Some(v) => v
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .filter(|&p| p > 0)
            .ok_or_else(|| "config.json 的 panelPort 必须是 1-65535 的整数".to_string())?,
    };
    if panel_port == port {
        return Err(format!("config.json 的 port 与 panelPort 不能相同（均为 {port}）"));
    }

    let shell = match raw.get("shell") {
        None => "auto".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err("config.json 的 shell 必须是字符串".to_string()),
    };
    validate_shell(&shell)?;

    let max_output_bytes = match raw.get("maxOutputBytes") {
        None => 64 * 1024,
        Some(v) => v
            .as_u64()
            .filter(|&n| n > 0)
            .ok_or_else(|| "config.json 的 maxOutputBytes 必须是正整数".to_string())?,
    };

    let default_timeout_ms = match raw.get("defaultTimeoutMs") {
        None => 45_000,
        Some(v) => v
            .as_u64()
            .filter(|&n| n > 0)
            .ok_or_else(|| "config.json 的 defaultTimeoutMs 必须是正整数".to_string())?,
    };

    let file_log_level = match raw.get("logLevel") {
        None => LogLevel::Info,
        Some(Value::String(s)) => LogLevel::parse_str(s).ok_or_else(|| {
            format!("config.json 的 logLevel 只支持 debug / info / warn / error，收到 {s:?}")
        })?,
        Some(other) => return Err(format!("config.json 的 logLevel 非法: {other}")),
    };
    let log_level = if let Ok(env_lvl) = std::env::var("NEXUS_MCP_LOG_LEVEL")
        && !env_lvl.trim().is_empty()
    {
        LogLevel::parse_str(&env_lvl)
            .ok_or_else(|| format!("环境变量 NEXUS_MCP_LOG_LEVEL 非法: {env_lvl:?}"))?
    } else {
        file_log_level
    };

    let ingress_mode = match raw.get("ingressMode") {
        None => IngressMode::Google,
        Some(Value::String(s)) => IngressMode::parse_str(s)?,
        Some(other) => return Err(format!("config.json 的 ingressMode 非法: {other}")),
    };

    let command_policy: CommandPolicySpec = match raw.get("commandPolicy") {
        None | Some(Value::Null) => CommandPolicySpec::default(),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("config.json 的 commandPolicy 格式非法: {e}"))?,
    };

    let norm_opt_url = |key: &str| -> Result<Option<String>, String> {
        match raw.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => {
                let t = s.trim();
                if t.is_empty() {
                    Ok(None)
                } else if t.chars().any(char::is_whitespace) {
                    Err(format!("config.json 的 {key} 不能包含空白字符"))
                } else {
                    Ok(Some(t.to_string()))
                }
            }
            Some(_) => Err(format!("config.json 的 {key} 必须是字符串")),
        }
    };

    let tunnel_url = norm_opt_url("tunnelUrl")?;
    let tailscale_url = norm_opt_url("tailscaleUrl")?;
    let tunnel_mode = match raw.get("tunnelMode") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::String(s)) => Some(TunnelMode::parse_str(s)?),
        Some(other) => return Err(format!("config.json 的 tunnelMode 非法: {other}")),
    };

    let tunnel: Option<TunnelConfig> = match raw.get("tunnel") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            serde_json::from_value(v.clone())
                .map_err(|e| format!("config.json 的 tunnel 格式非法: {e}"))?,
        ),
    };

    let mut upstreams = BTreeMap::new();
    if let Some(v) = raw.get("upstreams")
        && !v.is_null()
    {
        let obj = v
            .as_object()
            .ok_or_else(|| "config.json 的 upstreams 必须是对象映射".to_string())?;
        for (id, item) in obj {
            validate_upstream_id(id)?;
            let cfg: UpstreamConfig = serde_json::from_value(item.clone())
                .map_err(|e| format!("config.json 的 upstreams.{id} 格式非法: {e}"))?;
            upstreams.insert(id.clone(), cfg);
        }
    }

    let upstream_media: Option<UpstreamMediaConfig> = match raw.get("upstreamMedia") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            serde_json::from_value(v.clone())
                .map_err(|e| format!("config.json 的 upstreamMedia 格式非法: {e}"))?,
        ),
    };

    let mut targets = BTreeMap::new();
    if let Some(v) = raw.get("targets")
        && !v.is_null()
    {
        let obj = v
            .as_object()
            .ok_or_else(|| "config.json 的 targets 必须是对象映射".to_string())?;
        for (id, item) in obj {
            validate_target_id(id)?;
            let mut t: TargetConfig = serde_json::from_value(item.clone())
                .map_err(|e| format!("config.json 的 targets.{id} 格式非法: {e}"))?;
            t.id = id.clone();
            let norm_nid = t.node_id.trim();
            if norm_nid.is_empty() || norm_nid.eq_ignore_ascii_case("local") {
                t.node_id = "local".to_string();
            } else {
                validate_node_id(norm_nid)?;
                t.node_id = norm_nid.to_string();
            }
            targets.insert(id.clone(), t);
        }
    }

    let allowed_paths: Vec<PathGrant> = match raw.get("allowedPaths") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => {
            let mut grants = Vec::with_capacity(arr.len());
            for (idx, entry) in arr.iter().enumerate() {
                let mut patched = entry.clone();
                // 兼容既有 TS 版 config.json：allowedPaths 省略 readonly 字段时默认安全只读（true）
                if let Some(obj) = patched.as_object_mut()
                    && !obj.contains_key("readonly")
                {
                    obj.insert("readonly".to_string(), Value::Bool(true));
                }
                let g: PathGrant = serde_json::from_value(patched)
                    .map_err(|e| format!("config.json 的 allowedPaths[{idx}] 格式非法: {e}"))?;
                grants.push(g);
            }
            grants
        }
        Some(_) => return Err("config.json 的 allowedPaths 必须是数组".to_string()),
    };

    let require_target_binding = match raw.get("requireTargetBinding") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err("config.json 的 requireTargetBinding 必须是布尔值".to_string()),
    };

    let public_url = match raw.get("publicUrl") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => normalize_public_url(Some(s))?,
        Some(_) => return Err("config.json 的 publicUrl 必须是字符串".to_string()),
    };

    let mut nodes = BTreeMap::new();
    if let Some(v) = raw.get("nodes")
        && !v.is_null()
    {
        let obj = v
            .as_object()
            .ok_or_else(|| "config.json 的 nodes 必须是对象映射".to_string())?;
        for (id, item) in obj {
            validate_node_id(id)?;
            let mut n: NodeConfig = serde_json::from_value(item.clone())
                .map_err(|e| format!("config.json 的 nodes.{id} 格式非法: {e}"))?;
            n.id = id.clone();
            nodes.insert(id.clone(), n);
        }
    }

    Ok(AppConfig {
        root,
        transport,
        port,
        panel_port,
        token,
        shell,
        max_output_bytes,
        default_timeout_ms,
        log_level,
        ingress_mode,
        command_policy,
        tunnel_url,
        tailscale_url,
        tunnel_mode,
        tunnel,
        upstreams,
        upstream_media,
        targets,
        allowed_paths,
        require_target_binding,
        public_url,
        nodes,
    })
}

/// 将 `AppConfig` 无损写回 `config.json`（保留外部扩展写入的未知顶层键）。
pub fn save_config_to_path(file: &Path, config: &AppConfig) -> Result<(), String> {
    let mut map: Map<String, Value> = if file.exists() {
        fs::read_to_string(file)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    } else {
        Map::new()
    };

    map.insert("root".into(), json!(config.root));
    map.insert("transport".into(), json!(config.transport));
    map.insert("port".into(), json!(config.port));
    map.insert("panelPort".into(), json!(config.panel_port));
    map.insert("token".into(), json!(config.token));
    map.insert("shell".into(), json!(config.shell));
    map.insert("maxOutputBytes".into(), json!(config.max_output_bytes));
    map.insert("defaultTimeoutMs".into(), json!(config.default_timeout_ms));
    map.insert("logLevel".into(), json!(config.log_level.as_str()));
    map.insert("ingressMode".into(), json!(config.ingress_mode.as_str()));
    map.insert(
        "commandPolicy".into(),
        serde_json::to_value(&config.command_policy).unwrap_or_else(|_| json!({})),
    );

    let set_or_remove = |m: &mut Map<String, Value>, key: &str, opt: Option<Value>| {
        if let Some(v) = opt {
            m.insert(key.to_string(), v);
        } else {
            m.remove(key);
        }
    };

    set_or_remove(&mut map, "tunnelUrl", config.tunnel_url.as_ref().map(|s| json!(s)));
    set_or_remove(
        &mut map,
        "tailscaleUrl",
        config.tailscale_url.as_ref().map(|s| json!(s)),
    );
    set_or_remove(
        &mut map,
        "tunnelMode",
        config.tunnel_mode.map(|m| json!(m.as_str())),
    );
    set_or_remove(
        &mut map,
        "tunnel",
        config
            .tunnel
            .as_ref()
            .and_then(|t| serde_json::to_value(t).ok()),
    );
    set_or_remove(
        &mut map,
        "upstreams",
        if config.upstreams.is_empty() {
            None
        } else {
            serde_json::to_value(&config.upstreams).ok()
        },
    );
    set_or_remove(
        &mut map,
        "upstreamMedia",
        config
            .upstream_media
            .as_ref()
            .and_then(|u| serde_json::to_value(u).ok()),
    );
    set_or_remove(
        &mut map,
        "targets",
        if config.targets.is_empty() {
            None
        } else {
            serde_json::to_value(&config.targets).ok()
        },
    );
    set_or_remove(
        &mut map,
        "allowedPaths",
        if config.allowed_paths.is_empty() {
            None
        } else {
            serde_json::to_value(&config.allowed_paths).ok()
        },
    );
    set_or_remove(
        &mut map,
        "requireTargetBinding",
        config.require_target_binding.map(|b| json!(b)),
    );
    set_or_remove(&mut map, "publicUrl", config.public_url.as_ref().map(|s| json!(s)));
    set_or_remove(
        &mut map,
        "nodes",
        if config.nodes.is_empty() {
            None
        } else {
            serde_json::to_value(&config.nodes).ok()
        },
    );

    let serialized = serde_json::to_string_pretty(&Value::Object(map))
        .map_err(|e| format!("序列化 config.json 失败: {e}"))?;
    write_private_file_atomic(file, &format!("{serialized}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_and_save_preserves_unknown_keys_and_nodes() {
        let dir = std::env::temp_dir().join(format!("nexus-hub-cfg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.json");
        fs::write(
            &file,
            r#"{
  "root": "D:/Github/nexus-mcp",
  "transport": "http",
  "port": 8787,
  "panelPort": 8788,
  "token": "tok_secret_123",
  "shell": "auto",
  "maxOutputBytes": 65536,
  "defaultTimeoutMs": 45000,
  "customExtensionField": { "keep": true }
}"#,
        )
        .unwrap();

        let mut cfg = load_config_from_path(&file).unwrap();
        assert_eq!(cfg.port, 8787);
        assert_eq!(cfg.panel_port, 8788);
        cfg.nodes.insert(
            "node_1".into(),
            NodeConfig {
                id: "node_1".into(),
                label: "MacBook".into(),
                token_hash: "abc123hash".into(),
                restricted: false,
                grants: vec![],
                created_at: 1000,
                last_seen_at: None,
                hostname: Some("mbp".into()),
                os: Some("macOS".into()),
                arch: Some("aarch64".into()),
            },
        );
        save_config_to_path(&file, &cfg).unwrap();

        let saved_raw: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(saved_raw["customExtensionField"]["keep"], json!(true));
        assert_eq!(saved_raw["nodes"]["node_1"]["label"], json!("MacBook"));

        let _ = fs::remove_dir_all(&dir);
    }
}
