use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use regex::Regex;
use serde_json::{Value, json};
use tokio::process::Command;

use crate::config::AppConfig;
use crate::log_store::LogStore;
use crate::oauth::now_ms;

use super::cloudflared_bin::configure_hidden_command;
use super::{TailscaleInfo, TunnelOpError, TunnelStartResult, TunnelStatus};

const TAILSCALE_CACHE_TTL_MS: u64 = 3_000;

// ============================================================================
// Tailscale Funnel State
// ============================================================================

fn resolve_tailscale_binary() -> Option<PathBuf> {
    if let Ok(env_bin) = std::env::var("NEXUS_TAILSCALE_BIN") {
        let trimmed = env_bin.trim();
        if trimmed == "missing" {
            return None;
        }
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    let bin_name = if cfg!(windows) {
        "tailscale.exe"
    } else {
        "tailscale"
    };
    let mut candidates: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    {
        let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
        let pf86 =
            std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into());
        candidates.push(PathBuf::from(pf).join("Tailscale").join(bin_name));
        candidates.push(PathBuf::from(pf86).join("Tailscale").join(bin_name));
    }
    #[cfg(target_os = "macos")]
    {
        candidates.push(PathBuf::from(
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        ));
        candidates.push(PathBuf::from("/opt/homebrew/bin/tailscale"));
        candidates.push(PathBuf::from("/usr/local/bin/tailscale"));
    }
    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            if !dir.as_os_str().is_empty() {
                candidates.push(dir.join(bin_name));
            }
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

async fn run_tailscale_cmd(bin: &Path, args: &[&str], timeout: Duration) -> (i32, String, String) {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_hidden_command(&mut cmd);
    match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(Ok(out)) => (
            out.status.code().unwrap_or(if out.status.success() { 0 } else { 1 }),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ),
        Ok(Err(e)) => (-1, String::new(), e.to_string()),
        Err(_) => (-1, String::new(), "tailscale 命令超时".to_string()),
    }
}

fn parse_funnel_active(output: &str, local_port: u16) -> bool {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return false;
    }
    let port_suffix = format!(":{local_port}");
    if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
        let has_allow = parsed
            .get("AllowFunnel")
            .and_then(Value::as_object)
            .is_some_and(|m| m.values().any(|v| v.as_bool() == Some(true)));
        if !has_allow {
            return false;
        }
        let Some(web) = parsed.get("Web").and_then(Value::as_object) else {
            return true;
        };
        for host_entry in web.values() {
            if let Some(handlers) = host_entry.get("Handlers").and_then(Value::as_object) {
                for h in handlers.values() {
                    if h.get("Proxy")
                        .and_then(Value::as_str)
                        .is_some_and(|p| p.contains(&port_suffix))
                    {
                        return true;
                    }
                }
            }
        }
        false
    } else {
        trimmed.to_ascii_lowercase().contains("funnel on") && trimmed.contains(&port_suffix)
    }
}

async fn detect_tailscale_env(local_port: u16) -> TailscaleInfo {
    let Some(bin) = resolve_tailscale_binary() else {
        return TailscaleInfo {
            installed: false,
            logged_in: false,
            funnel_active: false,
            ..Default::default()
        };
    };
    let bin_str = Some(bin.to_string_lossy().into_owned());

    let (code, stdout, stderr) =
        run_tailscale_cmd(&bin, &["status", "--json"], Duration::from_secs(6)).await;
    if code != 0 || stdout.trim().is_empty() {
        return TailscaleInfo {
            installed: true,
            logged_in: false,
            funnel_active: false,
            binary_path: bin_str,
            error: Some(if stderr.trim().is_empty() {
                "无法读取 Tailscale 状态".to_string()
            } else {
                stderr.trim().to_string()
            }),
            ..Default::default()
        };
    }

    let Ok(parsed) = serde_json::from_str::<Value>(&stdout) else {
        return TailscaleInfo {
            installed: true,
            logged_in: false,
            funnel_active: false,
            binary_path: bin_str,
            error: Some("tailscale status --json 输出解析失败".to_string()),
            ..Default::default()
        };
    };

    let running = parsed.get("BackendState").and_then(Value::as_str) == Some("Running");
    let dns_name = parsed
        .get("Self")
        .and_then(|s| s.get("DNSName"))
        .and_then(Value::as_str)
        .map(|s| s.trim().trim_end_matches('.').to_string())
        .filter(|s| !s.is_empty());

    let Some(dns) = dns_name.filter(|_| running) else {
        return TailscaleInfo {
            installed: true,
            logged_in: false,
            funnel_active: false,
            binary_path: bin_str,
            ..Default::default()
        };
    };

    let (f_code, f_out, _) =
        run_tailscale_cmd(&bin, &["funnel", "status", "--json"], Duration::from_secs(6)).await;
    let funnel_active = f_code == 0 && parse_funnel_active(&f_out, local_port);
    let url = format!("https://{dns}");

    TailscaleInfo {
        installed: true,
        logged_in: true,
        funnel_active,
        dns_name: Some(dns),
        url: Some(url),
        approval_url: None,
        error: None,
        binary_path: bin_str,
    }
}

pub(super) struct TailscaleManager {
    cached: Mutex<Option<(TailscaleInfo, u64)>>,
    logs: Arc<LogStore>,
}

impl TailscaleManager {
    pub(super) fn new(logs: Arc<LogStore>) -> Self {
        Self {
            cached: Mutex::new(None),
            logs,
        }
    }

    pub(super) fn cached_info(&self) -> Option<TailscaleInfo> {
        self.cached
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|(i, _)| i.clone()))
    }

    pub(super) async fn detect(&self, local_port: u16) -> TailscaleInfo {
        let info = detect_tailscale_env(local_port).await;
        if let Ok(mut g) = self.cached.lock() {
            *g = Some((info.clone(), now_ms()));
        }
        info
    }

    pub(super) async fn start(&self, local_port: u16) -> Result<TunnelStartResult, TunnelOpError> {
        let detected = detect_tailscale_env(local_port).await;
        if !detected.installed {
            return Err(TunnelOpError::runtime(
                "未检测到 Tailscale，请先安装并登录 Tailscale 客户端",
            ));
        }
        let Some(ref url) = detected.url.clone().filter(|_| detected.logged_in) else {
            return Err(TunnelOpError::runtime(
                "Tailscale 尚未登录，请先在 Tailscale 客户端完成登录",
            ));
        };
        let Some(bin) = resolve_tailscale_binary() else {
            return Err(TunnelOpError::runtime("找不到 tailscale 可执行文件"));
        };

        let port_str = local_port.to_string();
        let (code, stdout, stderr) =
            run_tailscale_cmd(&bin, &["funnel", "--bg", &port_str], Duration::from_secs(15)).await;
        let combined = format!("{stdout}\n{stderr}");
        let approval_re = Regex::new(r"(?i)https://login\.tailscale\.com/[^\s\x22'<>]+")
            .expect("tailscale 授权正则合法");
        if let Some(m) = approval_re.find(&combined) {
            let approval = m.as_str().to_string();
            self.logs
                .info("tailscale.funnel_approval_required", &[("url", json!(approval))]);
            let next = TailscaleInfo {
                funnel_active: false,
                approval_url: Some(approval),
                error: Some("需先在 Tailscale 后台点一下启用 Funnel，完成后再点「启动隧道」".to_string()),
                ..detected
            };
            if let Ok(mut g) = self.cached.lock() {
                *g = Some((next, now_ms()));
            }
            return Ok(TunnelStartResult {
                started: Some(false),
                active: Some(false),
                ..Default::default()
            });
        }
        if code != 0 {
            let detail = if !stderr.trim().is_empty() {
                stderr.trim().to_string()
            } else if !stdout.trim().is_empty() {
                stdout.trim().to_string()
            } else {
                format!("退出码 {code}")
            };
            return Err(TunnelOpError::runtime(format!(
                "开启 Tailscale Funnel 失败：{detail}"
            )));
        }

        self.logs
            .info("tailscale.funnel_enabled", &[("port", json!(local_port))]);
        let next = TailscaleInfo {
            funnel_active: true,
            approval_url: None,
            error: None,
            ..detected
        };
        if let Ok(mut g) = self.cached.lock() {
            *g = Some((next, now_ms()));
        }
        Ok(TunnelStartResult {
            started: Some(true),
            active: Some(true),
            tailscale_url: Some(url.clone()),
            ..Default::default()
        })
    }

    pub(super) async fn stop(&self) {
        if let Some(bin) = resolve_tailscale_binary() {
            let _ = run_tailscale_cmd(&bin, &["funnel", "--https=443", "off"], Duration::from_secs(10)).await;
            let _ = run_tailscale_cmd(&bin, &["funnel", "reset"], Duration::from_secs(10)).await;
        }
        if let Ok(mut g) = self.cached.lock() {
            *g = None;
        }
    }

    pub(super) async fn status(&self, local_port: u16, config: &AppConfig) -> TunnelStatus {
        let should_refresh = {
            let Ok(g) = self.cached.lock() else {
                return TunnelStatus {
                    mode: "tailscale".to_string(),
                    state: "unavailable".to_string(),
                    label: "不可用".to_string(),
                    detail: None,
                    ephemeral: None,
                    url: None,
                    public_url: None,
                    process: None,
                    quick: None,
                    tailscale: None,
                };
            };
            match *g {
                None => true,
                Some((ref info, ts)) => {
                    info.approval_url.is_none() && now_ms().saturating_sub(ts) > TAILSCALE_CACHE_TTL_MS
                }
            }
        };
        if should_refresh {
            let _ = self.detect(local_port).await;
        }

        let ts = self.cached_info().unwrap_or_default();
        let ts_url = ts
            .url
            .clone()
            .or_else(|| config.tailscale_url.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from));

        if ts.approval_url.is_some() {
            return TunnelStatus {
                mode: "tailscale".to_string(),
                state: "connecting".to_string(),
                label: "待授权".to_string(),
                detail: Some("请先在 Tailscale 后台点一下启用 Funnel，再点「启动隧道」".to_string()),
                ephemeral: None,
                url: ts_url.clone(),
                public_url: ts_url,
                process: None,
                quick: None,
                tailscale: Some(ts),
            };
        }
        if !ts.installed {
            return TunnelStatus {
                mode: "tailscale".to_string(),
                state: "unavailable".to_string(),
                label: "未安装".to_string(),
                detail: Some("未检测到 Tailscale，请先安装并登录客户端".to_string()),
                ephemeral: None,
                url: None,
                public_url: None,
                process: None,
                quick: None,
                tailscale: Some(ts),
            };
        }
        if !ts.logged_in {
            let detail = ts
                .error
                .clone()
                .unwrap_or_else(|| "Tailscale 客户端尚未登录".to_string());
            return TunnelStatus {
                mode: "tailscale".to_string(),
                state: "unavailable".to_string(),
                label: "未登录".to_string(),
                detail: Some(detail),
                ephemeral: None,
                url: None,
                public_url: None,
                process: None,
                quick: None,
                tailscale: Some(ts),
            };
        }
        if ts.funnel_active
            && let Some(ref u) = ts_url
        {
            return TunnelStatus {
                mode: "tailscale".to_string(),
                state: "up".to_string(),
                label: "Funnel 在线".to_string(),
                detail: Some("Tailscale Funnel 固定域名".to_string()),
                ephemeral: None,
                url: Some(u.clone()),
                public_url: Some(u.clone()),
                process: None,
                quick: None,
                tailscale: Some(ts),
            };
        }

        let detail = ts
            .error
            .clone()
            .unwrap_or_else(|| "Tailscale Funnel 未开启，点「启动隧道」一键启用".to_string());
        TunnelStatus {
            mode: "tailscale".to_string(),
            state: "down".to_string(),
            label: "未开启".to_string(),
            detail: Some(detail),
            ephemeral: None,
            url: ts_url.clone(),
            public_url: ts_url,
            process: None,
            quick: None,
            tailscale: Some(ts),
        }
    }
}
