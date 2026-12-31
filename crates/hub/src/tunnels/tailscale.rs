use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use regex::Regex;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::config::AppConfig;
use crate::log_store::{LogStore, sanitize_single_line};
use crate::oauth::now_ms;

use super::cloudflared_bin::configure_hidden_command;
use super::{TailscaleInfo, TunnelOpError, TunnelStartResult, TunnelStatus};

const TAILSCALE_CACHE_TTL_MS: u64 = 3_000;
const TAILSCALE_APPROVAL_REFRESH_TTL_MS: u64 = 15_000;

fn approval_url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)https://login\.tailscale\.com/[^\s\x22'<>]+")
            .expect("tailscale 授权正则合法")
    })
}

fn clean_approval_url(raw: &str) -> String {
    raw.trim_end_matches(['.', ',', ')', ']', ';']).to_string()
}

async fn kill_child_tree(child: &mut tokio::process::Child) {
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        let mut killer = Command::new("taskkill");
        killer
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_hidden_command(&mut killer);
        let _ = tokio::time::timeout(Duration::from_secs(2), killer.status()).await;
    }
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_millis(300), child.wait()).await;
}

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
        .stderr(Stdio::piped())
        .kill_on_drop(true);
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

enum FunnelEnableOutcome {
    Enabled,
    ApprovalRequired(String),
    Failed(String),
}

async fn run_tailscale_funnel_enable(
    bin: &Path,
    local_port: u16,
    timeout: Duration,
) -> FunnelEnableOutcome {
    let port_str = local_port.to_string();
    let mut cmd = Command::new(bin);
    cmd.args(["funnel", "--bg", &port_str])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    configure_hidden_command(&mut cmd);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return FunnelEnableOutcome::Failed(e.to_string()),
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let (line_tx, mut line_rx) = tokio::sync::mpsc::unbounded_channel::<(bool, String)>();
    fn spawn_stream_reader<R>(
        stream_opt: Option<R>,
        is_stderr: bool,
        tx: tokio::sync::mpsc::UnboundedSender<(bool, String)>,
    ) -> Option<tokio::task::JoinHandle<()>>
    where
        R: tokio::io::AsyncRead + Unpin + Send + 'static,
    {
        stream_opt.map(|stream| {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stream).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let _ = tx.send((is_stderr, line));
                }
            })
        })
    }

    let mut out_handle = spawn_stream_reader(stdout, false, line_tx.clone());
    let mut err_handle = spawn_stream_reader(stderr, true, line_tx);

    let mut stdout_lines: Vec<String> = Vec::new();
    let mut stderr_lines: Vec<String> = Vec::new();
    let approval_re = approval_url_regex();
    let deadline = tokio::time::Instant::now() + timeout;
    let mut channel_closed = false;

    loop {
        tokio::select! {
            maybe_line = line_rx.recv(), if !channel_closed => {
                match maybe_line {
                    Some((is_stderr, line)) => {
                        if let Some(m) = approval_re.find(&line) {
                            let approval = clean_approval_url(m.as_str());
                            kill_child_tree(&mut child).await;
                            if let Some(h) = out_handle.take() {
                                h.abort();
                            }
                            if let Some(h) = err_handle.take() {
                                h.abort();
                            }
                            return FunnelEnableOutcome::ApprovalRequired(approval);
                        }
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            if is_stderr {
                                stderr_lines.push(trimmed.to_string());
                            } else {
                                stdout_lines.push(trimmed.to_string());
                            }
                        }
                    }
                    None => {
                        channel_closed = true;
                    }
                }
            }
            status_res = child.wait() => {
                if let Some(h) = out_handle.take() {
                    let _ = tokio::time::timeout(Duration::from_millis(300), h).await;
                }
                if let Some(h) = err_handle.take() {
                    let _ = tokio::time::timeout(Duration::from_millis(300), h).await;
                }
                while let Ok((is_stderr, line)) = line_rx.try_recv() {
                    if let Some(m) = approval_re.find(&line) {
                        return FunnelEnableOutcome::ApprovalRequired(clean_approval_url(m.as_str()));
                    }
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        if is_stderr {
                            stderr_lines.push(trimmed.to_string());
                        } else {
                            stdout_lines.push(trimmed.to_string());
                        }
                    }
                }
                match status_res {
                    Ok(st) if st.success() => return FunnelEnableOutcome::Enabled,
                    Ok(st) => {
                        let detail = if !stderr_lines.is_empty() {
                            stderr_lines.join(" | ")
                        } else if !stdout_lines.is_empty() {
                            stdout_lines.join(" | ")
                        } else {
                            format!("退出码 {}", st.code().unwrap_or(1))
                        };
                        return FunnelEnableOutcome::Failed(detail);
                    }
                    Err(e) => return FunnelEnableOutcome::Failed(e.to_string()),
                }
            }
            _ = tokio::time::sleep_until(deadline) => {
                kill_child_tree(&mut child).await;
                if let Some(h) = out_handle.take() {
                    h.abort();
                }
                if let Some(h) = err_handle.take() {
                    h.abort();
                }
                let detail = if !stderr_lines.is_empty() {
                    stderr_lines.join(" | ")
                } else if !stdout_lines.is_empty() {
                    stdout_lines.join(" | ")
                } else {
                    "tailscale 命令超时".to_string()
                };
                return FunnelEnableOutcome::Failed(detail);
            }
        }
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
                sanitize_single_line(stderr.trim(), 240, &[])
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
    cached: Arc<Mutex<Option<(TailscaleInfo, u64)>>>,
    activating: Arc<AtomicBool>,
    refreshing: Arc<AtomicBool>,
    logs: Arc<LogStore>,
}

struct AtomicFlagReset(Arc<AtomicBool>);

impl Drop for AtomicFlagReset {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl TailscaleManager {
    pub(super) fn new(logs: Arc<LogStore>) -> Self {
        Self {
            cached: Arc::new(Mutex::new(None)),
            activating: Arc::new(AtomicBool::new(false)),
            refreshing: Arc::new(AtomicBool::new(false)),
            logs,
        }
    }

    pub(super) fn mark_activating(&self, on: bool) {
        self.activating.store(on, Ordering::Release);
        if on
            && let Ok(mut g) = self.cached.lock()
            && let Some((ref mut info, _)) = *g
        {
            info.error = None;
        }
    }

    pub(super) fn cached_info(&self) -> Option<TailscaleInfo> {
        self.cached
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|(i, _)| i.clone()))
    }

    pub(super) async fn detect(&self, local_port: u16) -> TailscaleInfo {
        let mut info = detect_tailscale_env(local_port).await;
        if let Ok(mut g) = self.cached.lock() {
            if !info.funnel_active
                && info.approval_url.is_none()
                && let Some((ref prev, _)) = *g
                && let Some(ref prev_url) = prev.approval_url
            {
                info.approval_url = Some(prev_url.clone());
                if info.error.is_none() {
                    info.error = prev.error.clone();
                }
            }
            *g = Some((info.clone(), now_ms()));
        }
        info
    }

    fn spawn_background_refresh(&self, local_port: u16) {
        if self
            .refreshing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let cached = Arc::clone(&self.cached);
        let refreshing = Arc::clone(&self.refreshing);
        tokio::spawn(async move {
            let _reset = AtomicFlagReset(refreshing);
            let mut info = detect_tailscale_env(local_port).await;
            if let Ok(mut g) = cached.lock() {
                if !info.funnel_active
                    && info.approval_url.is_none()
                    && let Some((ref prev, _)) = *g
                    && let Some(ref prev_url) = prev.approval_url
                {
                    info.approval_url = Some(prev_url.clone());
                    if info.error.is_none() {
                        info.error = prev.error.clone();
                    }
                }
                *g = Some((info, now_ms()));
            }
        });
    }

    pub(super) async fn start(&self, local_port: u16) -> Result<TunnelStartResult, TunnelOpError> {
        self.activating.store(true, Ordering::Release);
        let _reset = AtomicFlagReset(Arc::clone(&self.activating));

        let detected = detect_tailscale_env(local_port).await;
        if !detected.installed {
            let msg = "未检测到 Tailscale，请先安装并登录 Tailscale 客户端".to_string();
            let next = TailscaleInfo {
                error: Some(msg.clone()),
                ..detected
            };
            if let Ok(mut g) = self.cached.lock() {
                *g = Some((next, now_ms()));
            }
            return Err(TunnelOpError::runtime(msg));
        }
        let Some(ref url) = detected.url.clone().filter(|_| detected.logged_in) else {
            let msg = "Tailscale 尚未登录，请先在 Tailscale 客户端完成登录".to_string();
            let next = TailscaleInfo {
                error: Some(msg.clone()),
                ..detected
            };
            if let Ok(mut g) = self.cached.lock() {
                *g = Some((next, now_ms()));
            }
            return Err(TunnelOpError::runtime(msg));
        };
        let Some(bin) = resolve_tailscale_binary() else {
            return Err(TunnelOpError::runtime("找不到 tailscale 可执行文件"));
        };

        match run_tailscale_funnel_enable(&bin, local_port, Duration::from_secs(15)).await {
            FunnelEnableOutcome::ApprovalRequired(approval) => {
                let redacted_url = approval.split('?').next().unwrap_or("https://login.tailscale.com/");
                self.logs.info(
                    "tailscale.funnel_approval_required",
                    &[("url", json!(redacted_url))],
                );
                let next = TailscaleInfo {
                    funnel_active: false,
                    approval_url: Some(approval),
                    error: Some(
                        "需先在 Tailscale 后台点一下启用 Funnel，完成后再点「重试」".to_string(),
                    ),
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
            FunnelEnableOutcome::Failed(detail) => {
                let secrets = self.logs.effective_secrets();
                let safe = sanitize_single_line(&detail, 240, &secrets);
                let msg = format!("开启 Tailscale Funnel 失败：{safe}");
                let next = TailscaleInfo {
                    funnel_active: false,
                    error: Some(msg.clone()),
                    ..detected
                };
                if let Ok(mut g) = self.cached.lock() {
                    *g = Some((next, now_ms()));
                }
                return Err(TunnelOpError::runtime(msg));
            }
            FunnelEnableOutcome::Enabled => {}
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
        self.activating.store(false, Ordering::Release);
        if let Ok(mut g) = self.cached.lock() {
            *g = None;
        }
        if let Some(bin) = resolve_tailscale_binary() {
            let _ = run_tailscale_cmd(&bin, &["funnel", "--https=443", "off"], Duration::from_secs(10)).await;
            let _ = run_tailscale_cmd(&bin, &["funnel", "reset"], Duration::from_secs(10)).await;
        }
    }

    pub(super) async fn status(&self, local_port: u16, config: &AppConfig) -> TunnelStatus {
        if self.activating.load(Ordering::Acquire) {
            let ts = self.cached_info();
            let ts_url = ts
                .as_ref()
                .and_then(|t| t.url.clone())
                .or_else(|| {
                    config
                        .tailscale_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                });
            return TunnelStatus {
                mode: "tailscale".to_string(),
                state: "connecting".to_string(),
                label: "连接中".to_string(),
                detail: Some("正在检测并启用 Tailscale Funnel…".to_string()),
                ephemeral: None,
                url: ts_url.clone(),
                public_url: ts_url,
                process: None,
                quick: None,
                tailscale: ts,
                relay: None,
            ingress_hint: None,
            };
        }

        let (cached_opt, should_refresh) = {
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
                    relay: None,
            ingress_hint: None,
                };
            };
            match *g {
                None => (None, true),
                Some((ref info, ts)) => {
                    let ttl = if info.approval_url.is_some() {
                        TAILSCALE_APPROVAL_REFRESH_TTL_MS
                    } else {
                        TAILSCALE_CACHE_TTL_MS
                    };
                    (Some(info.clone()), now_ms().saturating_sub(ts) > ttl)
                }
            }
        };
        if should_refresh {
            self.spawn_background_refresh(local_port);
        }

        let Some(ts) = cached_opt else {
            let ts_url = config
                .tailscale_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            return TunnelStatus {
                mode: "tailscale".to_string(),
                state: "connecting".to_string(),
                label: "检测中".to_string(),
                detail: Some("正在检测本机 Tailscale 状态…".to_string()),
                ephemeral: None,
                url: ts_url.clone(),
                public_url: ts_url,
                process: None,
                quick: None,
                tailscale: None,
                relay: None,
            ingress_hint: None,
            };
        };
        let ts_url = ts
            .url
            .clone()
            .or_else(|| config.tailscale_url.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from));

        if ts.approval_url.is_some() {
            return TunnelStatus {
                mode: "tailscale".to_string(),
                state: "connecting".to_string(),
                label: "待授权".to_string(),
                detail: Some("请先在 Tailscale 后台点一下启用 Funnel，再点「重新启用」".to_string()),
                ephemeral: None,
                url: ts_url.clone(),
                public_url: ts_url,
                process: None,
                quick: None,
                tailscale: Some(ts),
            relay: None,
            ingress_hint: None,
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
            relay: None,
            ingress_hint: None,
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
            relay: None,
            ingress_hint: None,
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
            relay: None,
            ingress_hint: None,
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
            relay: None,
            ingress_hint: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn tailscale_funnel_detects_approval_url_promptly_without_waiting_for_exit() {
        let dir = std::env::temp_dir().join(format!(
            "nexus-tailscale-test-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&dir).expect("create tempdir");
        #[cfg(windows)]
        let stub = {
            let p = dir.join("fake-tailscale.cmd");
            std::fs::write(
                &p,
                "@echo off\r\necho Funnel is not enabled on your tailnet.\r\necho To enable, visit:\r\necho          https://login.tailscale.com/f/funnel?node=testnode123\r\nping -n 30 127.0.0.1 >nul\r\n",
            )
            .expect("write stub");
            p
        };
        #[cfg(not(windows))]
        let stub = {
            use std::os::unix::fs::PermissionsExt;
            let p = dir.join("fake-tailscale.sh");
            std::fs::write(
                &p,
                "#!/bin/sh\necho 'Funnel is not enabled on your tailnet.'\necho 'To enable, visit:'\necho '         https://login.tailscale.com/f/funnel?node=testnode123'\nsleep 30\n",
            )
            .expect("write stub");
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755))
                .expect("chmod stub");
            p
        };

        let outcome = tokio::time::timeout(
            Duration::from_secs(3),
            run_tailscale_funnel_enable(&stub, 18797, Duration::from_secs(10)),
        )
        .await;
        let _ = std::fs::remove_dir_all(&dir);
        match outcome.expect("检测到授权链接后应立即返回，不等待阻塞子进程退出") {
            FunnelEnableOutcome::ApprovalRequired(url) => {
                assert_eq!(url, "https://login.tailscale.com/f/funnel?node=testnode123");
            }
            FunnelEnableOutcome::Enabled => panic!("应返回 ApprovalRequired 而非 Enabled"),
            FunnelEnableOutcome::Failed(e) => panic!("应返回 ApprovalRequired，实际 Failed: {e}"),
        }
    }
}
