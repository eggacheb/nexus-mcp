use std::collections::BTreeMap;
use std::fs;
use std::sync::OnceLock;

use chrono::{SecondsFormat, Utc};
use nexus_executor::{CommandPolicySpec, PathGrant};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REMOTE_ADMIN_TOKEN_MIN_LEN: usize = 16;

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
    Relay,
    External,
    Quick,
    Tailscale,
    Named,
}

impl TunnelMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Relay => "relay",
            Self::External => "external",
            Self::Quick => "quick",
            Self::Tailscale => "tailscale",
            Self::Named => "named",
        }
    }

    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "none" => Ok(Self::None),
            "relay" => Ok(Self::Relay),
            "external" => Ok(Self::External),
            "quick" => Ok(Self::Quick),
            "tailscale" => Ok(Self::Tailscale),
            "named" => Ok(Self::Named),
            other => Err(format!(
                "config.json 的 tunnelMode 只支持 \"none\" / \"relay\" / \"external\" / \"quick\" / \"tailscale\" / \"named\"，收到 {other:?}"
            )),
        }
    }
}

/// 桌面端连接极简云端纯中继服务的持久化凭据（反向出站 WSS 隧道配置）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayConfig {
    pub server_url: String,
    pub username: String,
    #[serde(default = "default_relay_role")]
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_url: Option<String>,
    pub session_token: String,
}

fn default_relay_role() -> String {
    "user".to_string()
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ToolAnnotationMode {
    Standard,
    #[default]
    Balanced,
    Full,
}

impl ToolAnnotationMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Balanced => "balanced",
            Self::Full => "full",
        }
    }

    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "standard" => Ok(Self::Standard),
            "balanced" => Ok(Self::Balanced),
            "full" => Ok(Self::Full),
            other => Err(format!(
                "toolAnnotationMode 只支持 \"standard\" / \"balanced\" / \"full\"，收到 {other:?}"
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    pub root: String,
    pub transport: String,
    pub port: u16,
    pub panel_port: u16,
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_admin_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_password_hash: Option<String>,
    pub shell: String,
    pub max_output_bytes: u64,
    pub default_timeout_ms: u64,
    pub log_level: LogLevel,
    pub ingress_mode: IngressMode,
    #[serde(default)]
    pub tool_annotation_mode: ToolAnnotationMode,
    pub command_policy: CommandPolicySpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_retention_days: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_retention_days: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_archive_idle_hours: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_mode: Option<TunnelMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel: Option<TunnelConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<RelayConfig>,
    #[serde(default)]
    pub upstreams: BTreeMap<String, UpstreamConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_media: Option<UpstreamMediaConfig>,
    #[serde(default)]
    pub targets: BTreeMap<String, TargetConfig>,
    #[serde(default)]
    pub allowed_paths: Vec<PathGrant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_target_binding: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_local_executor: Option<bool>,
    #[serde(default = "default_true", rename = "localAutoAllowNonSensitive")]
    pub local_auto_allow_non_sensitive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_node_dist: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted_proxies: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lan_discovery: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
    #[serde(default)]
    pub nodes: BTreeMap<String, NodeConfig>,
}

pub type HubConfig = AppConfig;

impl AppConfig {
    pub fn effective_history_retention_days(&self) -> u32 {
        self.history_retention_days.unwrap_or(7).min(3650)
    }

    pub fn effective_log_retention_days(&self) -> u32 {
        self.log_retention_days.unwrap_or(7).clamp(1, 365)
    }

    pub fn effective_auto_archive_idle_hours(&self) -> u32 {
        self.auto_archive_idle_hours.unwrap_or(24).min(8760)
    }

    pub fn external_public_url(&self) -> Option<&str> {
        self.public_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.tunnel_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
    }

    pub fn effective_tunnel_mode(&self) -> TunnelMode {
        if let Some(m) = self.tunnel_mode {
            m
        } else if self.tunnel.is_some() {
            TunnelMode::Named
        } else if self.external_public_url().is_some() {
            TunnelMode::External
        } else {
            TunnelMode::None
        }
    }

    pub fn resolved_upstream_media(&self) -> UpstreamMediaConfig {
        self.upstream_media.clone().unwrap_or_default()
    }

    pub fn effective_lan_discovery(&self) -> bool {
        self.lan_discovery.unwrap_or(true)
    }

    pub fn effective_disable_local_executor(&self) -> bool {
        self.disable_local_executor == Some(true)
    }

    pub fn effective_disable_node_dist(&self) -> bool {
        self.disable_node_dist == Some(true)
    }

    pub fn effective_require_target_binding(&self) -> bool {
        self.require_target_binding == Some(true) || self.effective_disable_local_executor()
    }

    /// 校验独立的远程管理令牌（ADR-0020）：
    /// - 缺省或为空：`Ok(None)`（关闭远程管理）；
    /// - 与 MCP 令牌相同或不足 16 字符：`Err(reason)`（记错日志并强制按关闭处理）；
    /// - 合法独立密钥：`Ok(Some(token))`。
    pub fn validated_remote_admin_token(&self) -> Result<Option<&str>, &'static str> {
        let Some(raw) = self.remote_admin_token.as_deref() else {
            return Ok(None);
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let mcp_tok = self.token.trim();
        if !mcp_tok.is_empty() && crate::oauth::safe_equal(trimmed, mcp_tok) {
            return Err("remoteAdminToken 与 MCP 令牌（token）相同，已强制关闭远程管理接口");
        }
        if trimmed.chars().count() < REMOTE_ADMIN_TOKEN_MIN_LEN {
            return Err("remoteAdminToken 长度不足 16 个字符，已强制关闭远程管理接口");
        }
        Ok(Some(trimmed))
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
