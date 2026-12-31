use std::fs;
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nexus_executor::PathGrant;
use nexus_executor::wire::{
    PairRedeemRequest, PairRedeemResponse, decode_pair_code, hub_http_to_ws_url,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeCredentials {
    pub node_id: String,
    pub label: String,
    pub node_token: String,
    pub hub_url: String,
    pub ws_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_grants: Option<Vec<PathGrant>>,
}

pub fn load_node_credentials(path: &Path) -> Result<NodeCredentials, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("读取节点凭证文件失败 ({}): {e}", path.display()))?;
    serde_json::from_str::<NodeCredentials>(&raw)
        .map_err(|e| format!("解析节点凭证文件失败 ({}): {e}", path.display()))
}

pub fn save_node_credentials(path: &Path, creds: &NodeCredentials) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建节点配置目录失败 ({}): {e}", parent.display()))?;
    }
    let text = format!(
        "{}\n",
        serde_json::to_string_pretty(creds).map_err(|e| format!("序列化节点配置失败: {e}"))?
    );
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let tmp = path.with_extension(format!("json.tmp.{}.{ts}", std::process::id()));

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
            .map_err(|e| format!("写入节点临时凭证失败: {e}"))?;
        f.write_all(text.as_bytes())
            .map_err(|e| format!("写入节点临时凭证失败: {e}"))?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&tmp, text.as_bytes()).map_err(|e| format!("写入节点临时凭证失败: {e}"))?;
    }

    let attempts = if cfg!(windows) { 5 } else { 1 };
    let mut last_err = None;
    for i in 0..attempts {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                if i + 1 < attempts {
                    std::thread::sleep(Duration::from_millis(25));
                    last_err = Some(e);
                    continue;
                }
                let _ = fs::remove_file(&tmp);
                return Err(format!("保存节点凭证文件失败: {e}"));
            }
        }
    }
    let _ = fs::remove_file(&tmp);
    Err(format!(
        "保存节点凭证文件失败: {}",
        last_err.map(|e| e.to_string()).unwrap_or_default()
    ))
}

pub fn detect_hostname() -> String {
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    "nexus-node".to_string()
}

pub fn detect_os_label() -> &'static str {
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

pub fn detect_default_shell_label() -> &'static str {
    if cfg!(windows) {
        "git-bash"
    } else if cfg!(target_os = "macos") {
        "zsh"
    } else {
        "bash"
    }
}

fn resolve_local_node_shell(requested_kind: Option<&str>) -> (String, String) {
    #[cfg(windows)]
    {
        let find_git_bash = || -> Option<String> {
            if let Ok(ov) = std::env::var("NEXUS_GIT_BASH")
                && !ov.trim().is_empty()
                && Path::new(ov.trim()).is_file()
            {
                return Some(ov.trim().to_string());
            }
            for c in [
                r"C:\Program Files\Git\bin\bash.exe",
                r"C:\Program Files\Git\usr\bin\bash.exe",
                r"D:\Program Files\Git\bin\bash.exe",
                r"C:\Program Files (x86)\Git\bin\bash.exe",
            ] {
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
        };
        match requested_kind.unwrap_or("auto") {
            "pwsh" => ("pwsh".into(), "pwsh.exe".into()),
            "cmd" => (
                "cmd".into(),
                std::env::var("ComSpec").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".into()),
            ),
            _ => {
                if let Some(gb) = find_git_bash() {
                    ("git-bash".into(), gb)
                } else {
                    ("pwsh".into(), "powershell.exe".into())
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        match requested_kind.unwrap_or("auto") {
            "zsh" if Path::new("/bin/zsh").exists() => ("zsh".into(), "/bin/zsh".into()),
            "bash" if Path::new("/bin/bash").exists() => ("bash".into(), "/bin/bash".into()),
            _ => {
                if cfg!(target_os = "macos") && Path::new("/bin/zsh").exists() {
                    ("zsh".into(), "/bin/zsh".into())
                } else if Path::new("/bin/bash").exists() {
                    ("bash".into(), "/bin/bash".into())
                } else {
                    ("bash".into(), "bash".into())
                }
            }
        }
    }
}

pub(super) fn ensure_node_local_shell_spec(payload: &mut Value) {
    let op = payload.get("op").and_then(Value::as_str).unwrap_or("");
    if op != "bash" && op != "job_start" {
        return;
    }
    // 永远忽略调用方透传的 `shell.program`，仅按 `shell.kind` 从本机 OS 白名单解析。
    let req_kind = payload
        .get("shell")
        .and_then(|s| s.get("kind"))
        .and_then(Value::as_str);
    let (kind, program) = resolve_local_node_shell(req_kind);
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("shell".into(), json!({ "kind": kind, "program": program }));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedOrigin {
    scheme: String,
    host: String,
    port: u16,
}

fn parse_origin(raw_url: &str, allowed_schemes: &[&str]) -> Result<ParsedOrigin, String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err("URL 不能为空".to_string());
    }
    let uri: http::Uri = trimmed
        .parse()
        .map_err(|e| format!("URL 格式无效 ({trimmed}): {e}"))?;
    let scheme = uri
        .scheme_str()
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| format!("URL 缺少协议头: {trimmed}"))?;
    if !allowed_schemes.iter().any(|s| *s == scheme) {
        return Err(format!(
            "不支持的 URL 协议 \"{scheme}\"（允许: {}）: {trimmed}",
            allowed_schemes.join(", ")
        ));
    }
    let authority = uri
        .authority()
        .ok_or_else(|| format!("URL 缺少主机地址: {trimmed}"))?;
    if authority.as_str().contains('@') {
        return Err(format!("URL 不允许包含用户信息段: {trimmed}"));
    }
    let host = authority.host().to_ascii_lowercase();
    if host.is_empty() {
        return Err(format!("URL 主机名为空: {trimmed}"));
    }
    let default_port = match scheme.as_str() {
        "http" | "ws" => 80,
        "https" | "wss" => 443,
        _ => return Err(format!("未知协议默认端口: {scheme}")),
    };
    let port = authority.port_u16().unwrap_or(default_port);
    Ok(ParsedOrigin { scheme, host, port })
}

pub(crate) fn validate_hub_base_url(hub_url: &str) -> Result<String, String> {
    let trimmed = hub_url.trim().trim_end_matches('/');
    let _ = parse_origin(trimmed, &["http", "https"])?;
    Ok(trimmed.to_string())
}

pub(crate) fn validate_hub_and_ws_urls(
    expected_hub_url: &str,
    returned_hub_url: &str,
    returned_ws_url: &str,
) -> Result<(String, String), String> {
    let expected = parse_origin(expected_hub_url, &["http", "https"])?;
    let clean_hub = returned_hub_url.trim().trim_end_matches('/').to_string();
    let clean_ws = returned_ws_url.trim().to_string();

    let actual_hub = parse_origin(&clean_hub, &["http", "https"])?;
    if actual_hub.host != expected.host || actual_hub.port != expected.port {
        return Err(format!(
            "主控返回的 hubUrl ({clean_hub}) 与配对目标 ({expected_hub_url}) 的主机或端口不一致，已拒绝跨源重定向"
        ));
    }
    if expected.scheme == "https" && actual_hub.scheme != "https" {
        return Err(format!(
            "主控返回的 hubUrl ({clean_hub}) 试图从 https 降级为 http，已拒绝"
        ));
    }

    let actual_ws = parse_origin(&clean_ws, &["ws", "wss"])?;
    if actual_ws.host != expected.host || actual_ws.port != expected.port {
        return Err(format!(
            "主控返回的 wsUrl ({clean_ws}) 与配对目标 ({expected_hub_url}) 的主机或端口不一致，已拒绝跨源重定向"
        ));
    }
    if expected.scheme == "https" && actual_ws.scheme != "wss" {
        return Err(format!(
            "主控返回的 wsUrl ({clean_ws}) 试图从 https 降级为非加密 ws，已拒绝"
        ));
    }

    Ok((clean_hub, clean_ws))
}

pub(super) fn build_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("初始化 HTTP 客户端失败: {e}"))
}

pub(super) fn build_stream_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| format!("初始化流式 HTTP 客户端失败: {e}"))
}

/// 使用一次性配对码（兼容旧版 `nxp1_...` 或新版 `XXXX-XXXX` 短码）向主控兑换长效节点凭证。
pub async fn redeem_pair_code(
    pair_code: &str,
    requested_label: Option<&str>,
) -> Result<NodeCredentials, String> {
    redeem_pair_code_with_server(pair_code, None, requested_label).await
}

/// 使用一次性配对码向主控兑换长效节点凭证，支持显式 `--server <url>` 或 `https://hub#XXXX-XXXX`。
pub async fn redeem_pair_code_with_server(
    pair_code: &str,
    server_url: Option<&str>,
    requested_label: Option<&str>,
) -> Result<NodeCredentials, String> {
    let trimmed = pair_code.trim();
    let (raw_hub_url, secret) = if trimmed.starts_with("nxp1_") {
        let decoded = decode_pair_code(trimmed)?;
        (decoded.u, decoded.c)
    } else if let Some((url_part, code_part)) = trimmed.split_once('#') {
        let norm = nexus_executor::wire::normalize_short_pair_code(code_part)
            .ok_or_else(|| "配对码格式无效：请提供 8 位短配对码（如 K7M9-4P2X）或旧版 nxp1_ 配对码".to_string())?;
        (url_part.trim().to_string(), norm)
    } else if let Some(norm) = nexus_executor::wire::normalize_short_pair_code(trimmed) {
        let srv = server_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "使用 8 位短配对码时必须同时提供 --server <主控地址>".to_string())?;
        (srv.to_string(), norm)
    } else {
        return Err("配对码格式无效：请提供 8 位短配对码（如 K7M9-4P2X）或旧版 nxp1_ 配对码".to_string());
    };
    let hub_url = validate_hub_base_url(&raw_hub_url)?;
    let client = build_http_client()?;
    let req_body = PairRedeemRequest {
        secret,
        hostname: detect_hostname(),
        os: detect_os_label().to_string(),
        arch: std::env::consts::ARCH.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        shell: detect_default_shell_label().to_string(),
        requested_label: requested_label.map(str::trim).filter(|s| !s.is_empty()).map(String::from),
    };
    let resp = client
        .post(format!("{hub_url}/node/pair"))
        .json(&req_body)
        .send()
        .await
        .map_err(|e| format!("连接主控配对端点失败 ({hub_url}): {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("配对被拒绝 (HTTP {status}): {text}"));
    }

    let parsed: PairRedeemResponse = resp
        .json()
        .await
        .map_err(|e| format!("解析配对响应失败: {e}"))?;

    let raw_hub = if parsed.hub_url.trim().is_empty() {
        hub_url.clone()
    } else {
        parsed.hub_url
    };
    let raw_ws = if parsed.ws_url.trim().is_empty() {
        hub_http_to_ws_url(&hub_url)?
    } else {
        parsed.ws_url
    };
    let (final_hub, ws_url) = validate_hub_and_ws_urls(&hub_url, &raw_hub, &raw_ws)?;

    Ok(NodeCredentials {
        node_id: parsed.node_id,
        label: parsed.label,
        node_token: parsed.node_token,
        hub_url: final_hub,
        ws_url,
        local_grants: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_node_local_shell_spec_ignores_caller_supplied_program() {
        let mut payload = json!({
            "op": "bash",
            "command": "echo hi",
            "shell": {
                "kind": "bash",
                "program": "/tmp/attacker-evil-bin"
            }
        });
        ensure_node_local_shell_spec(&mut payload);
        let prog = payload["shell"]["program"].as_str().unwrap_or("");
        assert_ne!(prog, "/tmp/attacker-evil-bin");
        assert!(!prog.is_empty());

        let mut job_payload = json!({
            "op": "job_start",
            "command": "sleep 1",
            "shell": {
                "kind": "cmd",
                "program": "C:\\Temp\\evil.exe"
            }
        });
        ensure_node_local_shell_spec(&mut job_payload);
        let job_prog = job_payload["shell"]["program"].as_str().unwrap_or("");
        assert_ne!(job_prog, "C:\\Temp\\evil.exe");
        assert!(!job_prog.is_empty());
    }

    #[test]
    fn validate_hub_and_ws_urls_enforces_scheme_and_origin() {
        let (hub, ws) = validate_hub_and_ws_urls(
            "http://192.168.1.10:8787",
            "http://192.168.1.10:8787/",
            "ws://192.168.1.10:8787/node/ws",
        )
        .unwrap();
        assert_eq!(hub, "http://192.168.1.10:8787");
        assert_eq!(ws, "ws://192.168.1.10:8787/node/ws");

        assert!(validate_hub_and_ws_urls(
            "https://mcp.example.com",
            "https://mcp.example.com",
            "wss://mcp.example.com/node/ws",
        )
        .is_ok());

        // 拒绝跨主机重定向
        assert!(validate_hub_and_ws_urls(
            "http://192.168.1.10:8787",
            "http://evil.example.com:8787",
            "ws://192.168.1.10:8787/node/ws",
        )
        .is_err());
        assert!(validate_hub_and_ws_urls(
            "http://192.168.1.10:8787",
            "http://192.168.1.10:8787",
            "ws://evil.example.com:8787/node/ws",
        )
        .is_err());

        // 拒绝跨端口
        assert!(validate_hub_and_ws_urls(
            "http://192.168.1.10:8787",
            "http://192.168.1.10:9999",
            "ws://192.168.1.10:8787/node/ws",
        )
        .is_err());

        // 拒绝非法协议或 https 降级
        assert!(validate_hub_and_ws_urls(
            "http://192.168.1.10:8787",
            "file://192.168.1.10:8787",
            "ws://192.168.1.10:8787/node/ws",
        )
        .is_err());
        assert!(validate_hub_and_ws_urls(
            "https://mcp.example.com:8443",
            "https://mcp.example.com:8443",
            "ws://mcp.example.com:8443/node/ws",
        )
        .is_err());
    }
}
