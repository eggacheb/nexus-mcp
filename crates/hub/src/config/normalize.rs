use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use nexus_executor::{CommandPolicySpec, PathGrant};
use serde_json::{Map, Value};

use super::io::resolve_data_dir_from_config;
use super::shell::validate_shell;
use super::types::{
    AppConfig, IngressMode, LogLevel, NodeConfig, RelayConfig, TargetConfig, ToolAnnotationMode,
    TunnelConfig, TunnelMode, UpstreamConfig, UpstreamMediaConfig, UpstreamTransport,
};

pub const DEFAULT_HISTORY_RETENTION_DAYS: u32 = 7;
pub const MAX_HISTORY_RETENTION_DAYS: u32 = 3650;
pub const DEFAULT_LOG_RETENTION_DAYS: u32 = 7;
pub const MIN_LOG_RETENTION_DAYS: u32 = 1;
pub const MAX_LOG_RETENTION_DAYS: u32 = 365;
pub const DEFAULT_AUTO_ARCHIVE_IDLE_HOURS: u32 = 24;
pub const MAX_AUTO_ARCHIVE_IDLE_HOURS: u32 = 8760;

pub fn normalize_history_retention_days(raw: u64) -> u32 {
    raw.min(MAX_HISTORY_RETENTION_DAYS as u64) as u32
}

pub fn normalize_log_retention_days(raw: u64) -> u32 {
    raw.clamp(MIN_LOG_RETENTION_DAYS as u64, MAX_LOG_RETENTION_DAYS as u64) as u32
}

pub fn normalize_auto_archive_idle_hours(raw: u64) -> u32 {
    raw.min(MAX_AUTO_ARCHIVE_IDLE_HOURS as u64) as u32
}

pub const RESERVED_DEFAULT_TARGET_ID: &str = "default";

pub fn is_reserved_default_target_id(id: &str) -> bool {
    id.trim().eq_ignore_ascii_case(RESERVED_DEFAULT_TARGET_ID)
}

pub fn validate_target_id(id: &str) -> Result<(), String> {
    if is_reserved_default_target_id(id) {
        return Err("targetId 不能为保留字 \"default\"".to_string());
    }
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

pub const MAX_UPSTREAM_HEADERS: usize = 32;
pub const MAX_UPSTREAM_HEADER_NAME_LEN: usize = 128;
pub const MAX_UPSTREAM_HEADER_VALUE_LEN: usize = 8192;

const RESERVED_UPSTREAM_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "content-type",
];

/// 按 ADR-0017 校验上游 MCP 端点 URL：仅放行 `https://` 与本机回环 `http://`，禁止内嵌凭据。
pub fn validate_upstream_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("上游 MCP url 不能为空".to_string());
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("上游 MCP url 不能包含空白字符".to_string());
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|_| "上游 MCP url 不是合法的 URL 地址".to_string())?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("上游 MCP url 禁止内嵌凭据（username/password）".to_string());
    }
    match parsed.scheme() {
        "https" => {}
        "http" => {
            let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
            let is_loopback = matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]" | "::1");
            if !is_loopback {
                return Err(
                    "上游 MCP url 仅允许 https://，明文 http:// 仅限本机回环地址（127.0.0.1 / localhost / [::1]）"
                        .to_string(),
                );
            }
        }
        _ => {
            return Err("上游 MCP url 仅支持 https:// 或本机回环 http:// 地址".to_string());
        }
    }
    if parsed.host_str().is_none() {
        return Err("上游 MCP url 缺少有效主机名".to_string());
    }
    Ok(trimmed.to_string())
}

/// 按 ADR-0017 校验上游自定义请求头：禁止覆盖协议保留头、禁止控制字符与超限头。
pub fn validate_upstream_headers(headers: &BTreeMap<String, String>) -> Result<(), String> {
    if headers.len() > MAX_UPSTREAM_HEADERS {
        return Err(format!("上游自定义请求头数量超出上限（最多 {MAX_UPSTREAM_HEADERS} 个）"));
    }
    for (k, v) in headers {
        let k_trim = k.trim();
        if k_trim.is_empty() || k_trim.len() > MAX_UPSTREAM_HEADER_NAME_LEN {
            return Err(format!("上游请求头名称长度非法: {k:?}"));
        }
        if k_trim.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(format!("上游请求头名称包含非法控制字符: {k:?}"));
        }
        if http::header::HeaderName::from_bytes(k_trim.as_bytes()).is_err() {
            return Err(format!("上游请求头名称不合法: {k:?}"));
        }
        let lower = k_trim.to_ascii_lowercase();
        if RESERVED_UPSTREAM_HEADERS.contains(&lower.as_str()) {
            return Err(format!("上游请求头禁止覆盖协议保留头: {k_trim}"));
        }
        if v.len() > MAX_UPSTREAM_HEADER_VALUE_LEN {
            return Err(format!(
                "上游请求头 {k_trim} 值长度超出上限（最大 {MAX_UPSTREAM_HEADER_VALUE_LEN} 字节）"
            ));
        }
        if v.bytes().any(|b| (b < 0x20 && b != b'\t') || b == 0x7f) {
            return Err(format!("上游请求头 {k_trim} 值包含非法控制字符"));
        }
        if http::header::HeaderValue::from_str(v).is_err() {
            return Err(format!("上游请求头 {k_trim} 值包含非法字符"));
        }
    }
    Ok(())
}

/// 按 ADR-0017 校验上游媒体预算区间：单图 1-40 MiB、总预算 1-512 MiB 且总预算 >= 单图、文本 4-1024 KiB。
pub fn validate_upstream_media(media: &UpstreamMediaConfig) -> Result<(), String> {
    if !(1..=40).contains(&media.max_image_mb) {
        return Err("upstreamMedia.maxImageMb 必须在 1..=40 MiB 之间".to_string());
    }
    if !(1..=512).contains(&media.max_total_mb) || media.max_total_mb < media.max_image_mb {
        return Err(
            "upstreamMedia.maxTotalMb 必须在 1..=512 MiB 之间且不小于 maxImageMb".to_string(),
        );
    }
    if let Some(kb) = media.max_text_kb
        && !(4..=1024).contains(&kb)
    {
        return Err("upstreamMedia.maxTextKb 必须在 4..=1024 KiB 之间".to_string());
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
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("publicUrl 不能包含空白或控制字符".to_string());
    }
    if trimmed.starts_with("//") {
        return Err("publicUrl 不是合法 URL".to_string());
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else if trimmed.starts_with('[') {
        format!("https://{trimmed}")
    } else if let Some((_, after_colon)) = trimmed.split_once(':') {
        // 区分 host:port 与非 http 协议（如 javascript: / mailto: / ftp:）
        if after_colon.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            format!("https://{trimmed}")
        } else {
            return Err("publicUrl 仅支持 http:// 或 https:// 协议".to_string());
        }
    } else {
        format!("https://{trimmed}")
    };
    let parsed = url::Url::parse(&candidate).map_err(|_| "publicUrl 不是合法 URL".to_string())?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err("publicUrl 仅支持 http:// 或 https:// 协议".to_string());
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err("publicUrl 缺少合法主机名".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("publicUrl 禁止内嵌凭据（username/password）".to_string());
    }
    if parsed.path() != "/" || parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("publicUrl 仅支持根域名/原点地址，不能包含路径、查询参数或片段".to_string());
    }
    Ok(Some(parsed.origin().ascii_serialization()))
}

pub(super) fn parse_config_map(
    raw: &Map<String, Value>,
    file: &Path,
    apply_env_overrides: bool,
) -> Result<AppConfig, String> {
    let env_root = if apply_env_overrides {
        std::env::var("NEXUS_MCP_ROOT")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    };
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
    let token = if apply_env_overrides {
        match std::env::var("NEXUS_MCP_TOKEN") {
            Ok(env_tok) if !env_tok.is_empty() => {
                if env_tok.chars().any(char::is_whitespace) {
                    return Err("环境变量 NEXUS_MCP_TOKEN 不能包含空白字符".to_string());
                }
                env_tok
            }
            _ => file_token,
        }
    } else {
        file_token
    };

    let file_remote_admin_token = match raw.get("remoteAdminToken") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            if s.is_empty() {
                None
            } else if s.chars().any(char::is_whitespace) {
                return Err("config.json 的 remoteAdminToken 不能包含空白字符".to_string());
            } else {
                Some(s.clone())
            }
        }
        Some(_) => return Err("config.json 的 remoteAdminToken 必须是字符串".to_string()),
    };
    let remote_admin_token = if apply_env_overrides {
        match std::env::var("NEXUS_REMOTE_ADMIN_TOKEN") {
            Ok(env_tok) if !env_tok.is_empty() => {
                if env_tok.chars().any(char::is_whitespace) {
                    return Err("环境变量 NEXUS_REMOTE_ADMIN_TOKEN 不能包含空白字符".to_string());
                }
                Some(env_tok)
            }
            _ => file_remote_admin_token,
        }
    } else {
        file_remote_admin_token
    };

    let file_admin_username = match raw.get("adminUsername") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(crate::auth::validate_username(s)?),
        Some(_) => return Err("config.json 的 adminUsername 必须是字符串".to_string()),
    };
    let admin_username = if apply_env_overrides
        && let Ok(env_user) = std::env::var("NEXUS_ADMIN_USERNAME")
        && !env_user.trim().is_empty()
    {
        Some(
            crate::auth::validate_username(&env_user)
                .map_err(|e| format!("环境变量 NEXUS_ADMIN_USERNAME 非法: {e}"))?,
        )
    } else {
        file_admin_username
    };

    let file_admin_password_hash = match raw.get("adminPasswordHash") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(crate::auth::validate_password_hash_format(s)?),
        Some(_) => return Err("config.json 的 adminPasswordHash 必须是字符串".to_string()),
    };
    let admin_password_hash = if apply_env_overrides {
        if let Ok(env_hash) = std::env::var("NEXUS_ADMIN_PASSWORD_HASH")
            && !env_hash.trim().is_empty()
        {
            Some(
                crate::auth::validate_password_hash_format(&env_hash)
                    .map_err(|e| format!("环境变量 NEXUS_ADMIN_PASSWORD_HASH 非法: {e}"))?,
            )
        } else if let Ok(env_pw) = std::env::var("NEXUS_ADMIN_PASSWORD")
            && !env_pw.is_empty()
        {
            crate::auth::validate_password(&env_pw)
                .map_err(|e| format!("环境变量 NEXUS_ADMIN_PASSWORD 非法: {e}"))?;
            // 若磁盘已有匹配该明文的哈希则沿用原盐值，避免重启无谓重算/覆盖
            if let Some(ref existing_hash) = file_admin_password_hash
                && crate::auth::verify_password(&env_pw, existing_hash)
            {
                Some(existing_hash.clone())
            } else {
                Some(crate::auth::hash_password(&env_pw))
            }
        } else {
            file_admin_password_hash
        }
    } else {
        file_admin_password_hash
    };

    let port: u16 = if apply_env_overrides
        && let Ok(env_p) = std::env::var("NEXUS_MCP_PORT")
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
    let log_level = if apply_env_overrides
        && let Ok(env_lvl) = std::env::var("NEXUS_MCP_LOG_LEVEL")
        && !env_lvl.trim().is_empty()
    {
        LogLevel::parse_str(&env_lvl)
            .ok_or_else(|| format!("环境变量 NEXUS_MCP_LOG_LEVEL 非法: {env_lvl:?}"))?
    } else {
        file_log_level
    };

    let file_ingress_mode = match raw.get("ingressMode") {
        None => IngressMode::Google,
        Some(Value::String(s)) => IngressMode::parse_str(s)?,
        Some(other) => return Err(format!("config.json 的 ingressMode 非法: {other}")),
    };
    let ingress_mode = if apply_env_overrides
        && let Ok(env_im) = std::env::var("NEXUS_INGRESS_MODE")
        && !env_im.trim().is_empty()
    {
        IngressMode::parse_str(env_im.trim())
            .map_err(|e| format!("环境变量 NEXUS_INGRESS_MODE 非法: {e}"))?
    } else {
        file_ingress_mode
    };

    let tool_annotation_mode = match raw.get("toolAnnotationMode") {
        None | Some(Value::Null) => ToolAnnotationMode::Balanced,
        Some(Value::String(s)) => ToolAnnotationMode::parse_str(s)?,
        Some(other) => return Err(format!("config.json 的 toolAnnotationMode 非法: {other}")),
    };

    let mut command_policy: CommandPolicySpec = match raw.get("commandPolicy") {
        None | Some(Value::Null) => CommandPolicySpec::default(),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("config.json 的 commandPolicy 格式非法: {e}"))?,
    };
    command_policy.approval_timeout_sec = command_policy.approval_timeout_sec.clamp(15, 600);

    let history_retention_days: Option<u32> = match raw.get("historyRetentionDays") {
        None | Some(Value::Null) => Some(DEFAULT_HISTORY_RETENTION_DAYS),
        Some(v) => v
            .as_u64()
            .map(normalize_history_retention_days)
            .map(Some)
            .ok_or_else(|| {
                "config.json 的 historyRetentionDays 必须是 0-3650 的非负整数（0 表示关闭历史自动清理）"
                    .to_string()
            })?,
    };

    let log_retention_days: Option<u32> = match raw.get("logRetentionDays") {
        None | Some(Value::Null) => Some(DEFAULT_LOG_RETENTION_DAYS),
        Some(v) => v
            .as_u64()
            .map(normalize_log_retention_days)
            .map(Some)
            .ok_or_else(|| {
                "config.json 的 logRetentionDays 必须是非负整数（归一化范围 1-365）".to_string()
            })?,
    };

    let auto_archive_idle_hours: Option<u32> = match raw.get("autoArchiveIdleHours") {
        None | Some(Value::Null) => Some(DEFAULT_AUTO_ARCHIVE_IDLE_HOURS),
        Some(v) => v
            .as_u64()
            .map(normalize_auto_archive_idle_hours)
            .map(Some)
            .ok_or_else(|| {
                "config.json 的 autoArchiveIdleHours 必须是 0-8760 的非负整数（0 表示关闭空闲自动归档）"
                    .to_string()
            })?,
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
    let file_tunnel_mode = match raw.get("tunnelMode") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::String(s)) => Some(TunnelMode::parse_str(s)?),
        Some(other) => return Err(format!("config.json 的 tunnelMode 非法: {other}")),
    };
    let tunnel_mode = if apply_env_overrides
        && let Ok(env_tm) = std::env::var("NEXUS_TUNNEL_MODE")
        && !env_tm.trim().is_empty()
    {
        Some(
            TunnelMode::parse_str(env_tm.trim())
                .map_err(|e| format!("环境变量 NEXUS_TUNNEL_MODE 非法: {e}"))?,
        )
    } else {
        file_tunnel_mode
    };

    let tunnel: Option<TunnelConfig> = match raw.get("tunnel") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            serde_json::from_value(v.clone())
                .map_err(|e| format!("config.json 的 tunnel 格式非法: {e}"))?,
        ),
    };

    let relay: Option<RelayConfig> = match raw.get("relay") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let mut r: RelayConfig = serde_json::from_value(v.clone())
                .map_err(|e| format!("config.json 的 relay 格式非法: {e}"))?;
            let norm_server = normalize_public_url(Some(&r.server_url))
                .map_err(|e| format!("config.json 的 relay.serverUrl 非法: {e}"))?
                .ok_or_else(|| "config.json 的 relay.serverUrl 不能为空".to_string())?;
            r.server_url = norm_server;
            r.username = r.username.trim().to_string();
            r.session_token = r.session_token.trim().to_string();
            if r.username.is_empty() || r.session_token.is_empty() {
                None
            } else {
                Some(r)
            }
        }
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
            let mut cfg: UpstreamConfig = serde_json::from_value(item.clone())
                .map_err(|e| format!("config.json 的 upstreams.{id} 格式非法: {e}"))?;
            // 按 ADR-0017：旧配置中的 sse 上游记告警并跳过，不阻断整体启动与内置工具
            if cfg.transport == UpstreamTransport::Sse {
                eprintln!(
                    "[nexus-hub] 警告: upstreams.{id} 使用已移除的 transport=\"sse\"，按 ADR-0017 已跳过加载（请改为 streamable-http）"
                );
                continue;
            }
            cfg.url = validate_upstream_url(&cfg.url)
                .map_err(|e| format!("config.json 的 upstreams.{id} 校验失败: {e}"))?;
            if let Some(ref hdrs) = cfg.headers {
                validate_upstream_headers(hdrs)
                    .map_err(|e| format!("config.json 的 upstreams.{id} 校验失败: {e}"))?;
            }
            upstreams.insert(id.clone(), cfg);
        }
    }

    let upstream_media: Option<UpstreamMediaConfig> = match raw.get("upstreamMedia") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let media: UpstreamMediaConfig = serde_json::from_value(v.clone())
                .map_err(|e| format!("config.json 的 upstreamMedia 格式非法: {e}"))?;
            validate_upstream_media(&media)
                .map_err(|e| format!("config.json 的 upstreamMedia 校验失败: {e}"))?;
            Some(media)
        }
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

    let file_disable_local = match raw.get("disableLocalExecutor") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err("config.json 的 disableLocalExecutor 必须是布尔值".to_string()),
    };
    let disable_local_executor = if apply_env_overrides {
        match std::env::var("NEXUS_DISABLE_LOCAL_EXECUTOR") {
            Ok(env_val) if !env_val.trim().is_empty() => {
                match env_val.trim().to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" | "on" => Some(true),
                    "0" | "false" | "no" | "off" => Some(false),
                    _ => {
                        return Err(format!(
                            "环境变量 NEXUS_DISABLE_LOCAL_EXECUTOR 非法（仅支持 1/0/true/false），收到 {env_val:?}"
                        ));
                    }
                }
            }
            _ => file_disable_local,
        }
    } else {
        file_disable_local
    };

    let file_disable_node_dist = match raw.get("disableNodeDist") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err("config.json 的 disableNodeDist 必须是布尔值".to_string()),
    };
    let disable_node_dist = if apply_env_overrides {
        match std::env::var("NEXUS_DISABLE_NODE_DIST") {
            Ok(env_val) if !env_val.trim().is_empty() => {
                match env_val.trim().to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" | "on" => Some(true),
                    "0" | "false" | "no" | "off" => Some(false),
                    _ => {
                        return Err(format!(
                            "环境变量 NEXUS_DISABLE_NODE_DIST 非法（仅支持 1/0/true/false），收到 {env_val:?}"
                        ));
                    }
                }
            }
            _ => file_disable_node_dist,
        }
    } else {
        file_disable_node_dist
    };

    let mut trusted_proxies: Vec<String> = match raw.get("trustedProxies") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for (idx, item) in arr.iter().enumerate() {
                let Some(raw_s) = item.as_str() else {
                    return Err(format!("config.json 的 trustedProxies[{idx}] 必须是字符串"));
                };
                out.push(crate::ingress::validate_trusted_proxy_entry(raw_s)?);
            }
            out
        }
        Some(_) => return Err("config.json 的 trustedProxies 必须是字符串数组".to_string()),
    };
    if apply_env_overrides
        && let Ok(env_tp) = std::env::var("NEXUS_TRUSTED_PROXIES")
        && !env_tp.trim().is_empty()
    {
        for raw_item in env_tp.split([',', ';', ' ', '\t', '\r', '\n']) {
            let trimmed = raw_item.trim();
            if trimmed.is_empty() {
                continue;
            }
            let valid = crate::ingress::validate_trusted_proxy_entry(trimmed)?;
            if !trusted_proxies.iter().any(|existing| existing == &valid) {
                trusted_proxies.push(valid);
            }
        }
    }

    let local_auto_allow_non_sensitive = match raw.get("localAutoAllowNonSensitive") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("config.json 的 localAutoAllowNonSensitive 必须是布尔值".to_string()),
    };

    let lan_discovery = match raw.get("lanDiscovery") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err("config.json 的 lanDiscovery 必须是布尔值".to_string()),
    };

    let file_public_url = match raw.get("publicUrl") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => normalize_public_url(Some(s))?,
        Some(_) => return Err("config.json 的 publicUrl 必须是字符串".to_string()),
    };
    let public_url = if apply_env_overrides
        && let Ok(env_pub) = std::env::var("NEXUS_PUBLIC_URL")
        && !env_pub.trim().is_empty()
    {
        normalize_public_url(Some(env_pub.trim()))
            .map_err(|e| format!("环境变量 NEXUS_PUBLIC_URL 非法: {e}"))?
    } else {
        file_public_url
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
        remote_admin_token,
        admin_username,
        admin_password_hash,
        shell,
        max_output_bytes,
        default_timeout_ms,
        log_level,
        ingress_mode,
        tool_annotation_mode,
        command_policy,
        history_retention_days,
        log_retention_days,
        auto_archive_idle_hours,
        tunnel_url,
        tailscale_url,
        tunnel_mode,
        tunnel,
        relay,
        upstreams,
        upstream_media,
        targets,
        allowed_paths,
        require_target_binding,
        disable_local_executor,
        local_auto_allow_non_sensitive,
        disable_node_dist,
        trusted_proxies,
        lan_discovery,
        public_url,
        nodes,
    })
}
