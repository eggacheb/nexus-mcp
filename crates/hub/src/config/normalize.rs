use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use nexus_executor::{CommandPolicySpec, PathGrant, ShellSpec};
use serde_json::{Map, Value};

use super::io::resolve_data_dir_from_config;
use super::types::{
    AppConfig, IngressMode, LogLevel, NodeConfig, TargetConfig, TunnelConfig, TunnelMode,
    UpstreamConfig, UpstreamMediaConfig,
};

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

pub(super) fn parse_config_map(raw: &Map<String, Value>, file: &Path) -> Result<AppConfig, String> {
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

    let mut command_policy: CommandPolicySpec = match raw.get("commandPolicy") {
        None | Some(Value::Null) => CommandPolicySpec::default(),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("config.json 的 commandPolicy 格式非法: {e}"))?,
    };
    command_policy.approval_timeout_sec = command_policy.approval_timeout_sec.clamp(15, 600);

    let history_retention_days: u32 = match raw.get("historyRetentionDays") {
        None | Some(Value::Null) => 7,
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&d| d <= 365)
            .ok_or_else(|| {
                "config.json 的 historyRetentionDays 必须是 0-365 的整数（0 表示关闭按天自动清理）"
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
        history_retention_days,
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
