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
    let needs_resolve = match payload.get("shell") {
        None => true,
        Some(sh) => {
            let kind = sh.get("kind").and_then(Value::as_str).unwrap_or("auto");
            let prog = sh.get("program").and_then(Value::as_str).unwrap_or("");
            kind == "auto" || prog.trim().is_empty()
        }
    };
    if needs_resolve {
        let req_kind = payload
            .get("shell")
            .and_then(|s| s.get("kind"))
            .and_then(Value::as_str);
        let (kind, program) = resolve_local_node_shell(req_kind);
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("shell".into(), json!({ "kind": kind, "program": program }));
        }
    }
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

/// 使用一次性配对码 `nxp1_...` 向主控兑换长效节点凭证。
pub async fn redeem_pair_code(
    pair_code: &str,
    requested_label: Option<&str>,
) -> Result<NodeCredentials, String> {
    let decoded = decode_pair_code(pair_code)?;
    let hub_url = decoded.u.trim_end_matches('/').to_string();
    let client = build_http_client()?;
    let req_body = PairRedeemRequest {
        secret: decoded.c,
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

    let ws_url = if parsed.ws_url.trim().is_empty() {
        hub_http_to_ws_url(&hub_url)?
    } else {
        parsed.ws_url
    };
    let final_hub = if parsed.hub_url.trim().is_empty() {
        hub_url
    } else {
        parsed.hub_url
    };

    Ok(NodeCredentials {
        node_id: parsed.node_id,
        label: parsed.label,
        node_token: parsed.node_token,
        hub_url: final_hub,
        ws_url,
        local_grants: None,
    })
}
