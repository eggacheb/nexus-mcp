use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::process::{Child, Command};
use tokio::sync::{Notify, RwLock};

use crate::config::{AppConfig, TunnelMode};
use crate::log_store::{LogStore, sanitize_single_line};

#[cfg(windows)]
use super::cloudflared_bin::{CREATE_NO_WINDOW, configure_hidden_command};
use super::cloudflared_bin::{home_dir, read_logfile_tail, resolve_cloudflared_binary};
use super::probe::{DEFAULT_METRICS_PORT, probe_cloudflared_metrics};
use super::{TunnelOpError, TunnelProcessInfo, TunnelStartResult, TunnelStatus};

pub(crate) const NAMED_STATE_FILENAME: &str = ".named-tunnel.json";
pub(crate) const INITIAL_BACKOFF_SECS: u64 = 10;
pub(crate) const MAX_BACKOFF_SECS: u64 = 60;
pub(crate) const STABLE_RESET_SECS: u64 = 120;

/// 指数退避序列：10s → 20s → 40s → 上限 60s。
pub(crate) fn next_backoff_duration(current: Duration, initial: Duration, max: Duration) -> Duration {
    let base = if current.is_zero() { initial } else { current };
    base.saturating_mul(2).min(max)
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SupervisorTiming {
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    pub stable_reset: Duration,
    pub poll_interval: Duration,
}

impl Default for SupervisorTiming {
    fn default() -> Self {
        Self {
            initial_backoff: Duration::from_secs(INITIAL_BACKOFF_SECS),
            max_backoff: Duration::from_secs(MAX_BACKOFF_SECS),
            stable_reset: Duration::from_secs(STABLE_RESET_SECS),
            poll_interval: Duration::from_secs(1),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NamedTunnelStateFile {
    pub pid: u32,
    pub config_path: String,
    pub cloudflared_path: String,
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics_port: Option<u16>,
}

struct CachedPidMetricsPort {
    pid: u32,
    port: Option<u16>,
    checked_at: Instant,
}

struct NamedInner {
    child: Option<Child>,
    adopted_pid: Option<u32>,
    adopted_config_path: Option<PathBuf>,
    active_metrics_port: Option<u16>,
    cached_pid_metrics: Option<CachedPidMetricsPort>,
    started_at: Option<Instant>,
    last_exit_code: Option<i32>,
    last_exit_at: Option<String>,
    starting: bool,
    last_start_error: Option<String>,
    auto_restarting: bool,
    generation: u64,
}

const EXT_SCAN_CACHE_TTL: Duration = Duration::from_secs(15);

struct ExtScanCacheEntry {
    cfg_path: PathBuf,
    pid: Option<u32>,
    checked_at: Instant,
}

pub(super) struct NamedManager {
    inner: Arc<Mutex<NamedInner>>,
    ext_scan_cache: Arc<Mutex<Option<ExtScanCacheEntry>>>,
    ext_scan_gen: Arc<AtomicU64>,
    ext_scan_in_flight: Arc<AtomicBool>,
    cancel_notify: Arc<Notify>,
    data_dir: PathBuf,
    log_dir: PathBuf,
    config: Arc<RwLock<AppConfig>>,
    logs: Arc<LogStore>,
    timing: SupervisorTiming,
}

fn normalize_path_for_match(p: &str) -> String {
    let s = p.trim().trim_matches('"').trim_matches('\'').replace('\\', "/");
    if cfg!(any(windows, target_os = "macos")) {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

fn contains_path_token(norm_cmd: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let mut start = 0usize;
    while let Some(rel) = norm_cmd[start..].find(needle) {
        let pos = start + rel;
        let end = pos + needle.len();
        let ok_after = match norm_cmd[end..].chars().next() {
            None => true,
            Some(c) => c.is_whitespace() || c == '"' || c == '\'',
        };
        if ok_after {
            return true;
        }
        start = end;
    }
    false
}

/// 判断目标进程命令行是否明确匹配当前命名隧道的 `config.yml` 路径（防误杀无关 `cloudflared` 实例）。
pub(crate) fn cmdline_matches_config_path(cmdline: &str, config_path: &Path) -> bool {
    let norm_cmd = normalize_path_for_match(cmdline);
    if norm_cmd.is_empty() {
        return false;
    }
    let raw_cfg = normalize_path_for_match(&config_path.to_string_lossy());
    if contains_path_token(&norm_cmd, &raw_cfg) {
        return true;
    }
    if let Ok(canon) = fs::canonicalize(config_path) {
        let mut canon_s = canon.to_string_lossy().into_owned();
        if let Some(stripped) = canon_s.strip_prefix(r"\\?\") {
            canon_s = stripped.to_string();
        }
        let norm_canon = normalize_path_for_match(&canon_s);
        if contains_path_token(&norm_cmd, &norm_canon) {
            return true;
        }
    }
    false
}

/// 读取指定 PID 的完整命令行；进程不存在或无权限时返回 `None`。
pub(crate) async fn get_process_cmdline(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    #[cfg(windows)]
    {
        let script = format!(
            "$p = Get-CimInstance Win32_Process -Filter \"ProcessId = {pid}\" -ErrorAction SilentlyContinue; if ($p) {{ $p.CommandLine }}"
        );
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        configure_hidden_command(&mut cmd);
        let out = tokio::time::timeout(Duration::from_secs(6), cmd.output())
            .await
            .ok()?
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!text.is_empty()).then_some(text)
    }
    #[cfg(target_os = "linux")]
    {
        let bytes = tokio::fs::read(format!("/proc/{pid}/cmdline")).await.ok()?;
        if bytes.is_empty() {
            return None;
        }
        let text = String::from_utf8_lossy(&bytes)
            .replace('\0', " ")
            .trim()
            .to_string();
        (!text.is_empty()).then_some(text)
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let mut cmd = Command::new("ps");
        cmd.args(["-p", &pid.to_string(), "-o", "command="])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let out = tokio::time::timeout(Duration::from_secs(3), cmd.output())
            .await
            .ok()?
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!text.is_empty()).then_some(text)
    }
}

/// 精准扫描命令行匹配当前 `config.yml` 的 `cloudflared` 进程 PID 列表（严禁无差别按镜像名全杀）。
pub(crate) async fn find_matching_cloudflared_pids(config_path: &Path) -> Vec<u32> {
    #[cfg(windows)]
    {
        let script = "Get-CimInstance Win32_Process -Filter \"Name = 'cloudflared.exe'\" -ErrorAction SilentlyContinue | ForEach-Object { \"$($_.ProcessId)`t$($_.CommandLine)\" }";
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        configure_hidden_command(&mut cmd);
        let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(6), cmd.output()).await else {
            return Vec::new();
        };
        let stdout = String::from_utf8_lossy(&out.stdout);
        let mut pids = Vec::new();
        for line in stdout.lines() {
            let Some((pid_str, cmdline)) = line.split_once('\t') else {
                continue;
            };
            if let Ok(pid) = pid_str.trim().parse::<u32>()
                && cmdline_matches_config_path(cmdline, config_path)
            {
                pids.push(pid);
            }
        }
        pids
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("ps");
        cmd.args(["-eo", "pid=,command="])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(4), cmd.output()).await else {
            return Vec::new();
        };
        let stdout = String::from_utf8_lossy(&out.stdout);
        let mut pids = Vec::new();
        for line in stdout.lines() {
            let trimmed = line.trim();
            let Some((pid_str, cmdline)) = trimmed.split_once(char::is_whitespace) else {
                continue;
            };
            let cmdline = cmdline.trim();
            if let Ok(pid) = pid_str.trim().parse::<u32>()
                && cmdline.to_ascii_lowercase().contains("cloudflared")
                && cmdline_matches_config_path(cmdline, config_path)
            {
                pids.push(pid);
            }
        }
        pids
    }
}

/// 仅按精确 PID 终止单个进程（严禁 `taskkill /IM cloudflared.exe /F` 或 `pkill -x cloudflared`）。
pub(crate) async fn kill_pid_precise(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(windows)]
    {
        let mut cmd = Command::new("taskkill");
        cmd.args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_hidden_command(&mut cmd);
        let _ = tokio::time::timeout(Duration::from_secs(3), cmd.status()).await;
    }
    #[cfg(not(windows))]
    {
        let mut term = Command::new("kill");
        term.args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _ = tokio::time::timeout(Duration::from_secs(2), term.status()).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        if get_process_cmdline(pid).await.is_some() {
            let mut kill9 = Command::new("kill");
            kill9
                .args(["-KILL", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let _ = tokio::time::timeout(Duration::from_secs(2), kill9.status()).await;
        }
    }
}

fn pick_available_metrics_port(preferred: u16) -> Option<u16> {
    if preferred > 0
        && let Ok(listener) = std::net::TcpListener::bind(("127.0.0.1", preferred))
        && let Ok(addr) = listener.local_addr()
    {
        return Some(addr.port());
    }
    for cand in DEFAULT_METRICS_PORT..=DEFAULT_METRICS_PORT.saturating_add(14) {
        if cand == preferred {
            continue;
        }
        if let Ok(listener) = std::net::TcpListener::bind(("127.0.0.1", cand))
            && let Ok(addr) = listener.local_addr()
        {
            return Some(addr.port());
        }
    }
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).ok()?;
    listener.local_addr().ok().map(|a| a.port())
}

pub(crate) fn parse_metrics_port_from_cmdline(cmdline: &str) -> Option<u16> {
    let tokens: Vec<&str> = cmdline.split_whitespace().collect();
    let mut idx = 0usize;
    while idx < tokens.len() {
        let tok = tokens[idx].trim_matches(['"', '\'']);
        let raw_val = if tok == "--metrics" {
            idx += 1;
            tokens.get(idx).map(|v| v.trim_matches(['"', '\'']))
        } else {
            tok.strip_prefix("--metrics=")
                .map(|v| v.trim_matches(['"', '\'']))
        };
        if let Some(addr) = raw_val
            && let Some((_, port_s)) = addr.rsplit_once(':')
            && let Ok(port) = port_s.parse::<u16>()
            && port > 0
        {
            return Some(port);
        }
        idx += 1;
    }
    None
}

async fn detect_listening_loopback_ports_for_pid(pid: u32) -> Option<Vec<u16>> {
    if pid == 0 {
        return None;
    }
    #[cfg(windows)]
    {
        let mut cmd = Command::new("netstat");
        cmd.args(["-ano"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        configure_hidden_command(&mut cmd);
        let out = tokio::time::timeout(Duration::from_secs(2), cmd.output())
            .await
            .ok()?
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut ports = Vec::new();
        for line in text.lines() {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 5
                || !cols[0].eq_ignore_ascii_case("TCP")
                || !cols[3].eq_ignore_ascii_case("LISTENING")
                || cols[4].parse::<u32>().ok() != Some(pid)
            {
                continue;
            }
            let local = cols[1];
            let is_local_bind = local.starts_with("127.0.0.1:")
                || local.starts_with("0.0.0.0:")
                || local.starts_with("[::1]:")
                || local.starts_with("[::]:");
            if is_local_bind
                && let Some((_, port_s)) = local.rsplit_once(':')
                && let Ok(p) = port_s.parse::<u16>()
                && p > 0
                && !ports.contains(&p)
            {
                ports.push(p);
            }
        }
        Some(ports)
    }
    #[cfg(target_os = "linux")]
    {
        let fd_dir = fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
        let mut inodes = std::collections::HashSet::new();
        for entry in fd_dir.flatten() {
            if let Ok(link) = fs::read_link(entry.path()) {
                let s = link.to_string_lossy();
                if let Some(inode_s) = s
                    .strip_prefix("socket:[")
                    .and_then(|r| r.strip_suffix(']'))
                    && let Ok(ino) = inode_s.parse::<u64>()
                {
                    inodes.insert(ino);
                }
            }
        }
        let mut ports = Vec::new();
        for table in ["tcp", "tcp6"] {
            let Ok(content) = fs::read_to_string(format!("/proc/{pid}/net/{table}")) else {
                continue;
            };
            for line in content.lines().skip(1) {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() < 10 || cols[3] != "0A" {
                    continue;
                }
                let Ok(ino) = cols[9].parse::<u64>() else {
                    continue;
                };
                if !inodes.contains(&ino) {
                    continue;
                }
                if let Some((ip_hex, port_hex)) = cols[1].split_once(':')
                    && matches!(
                        ip_hex,
                        "0100007F"
                            | "00000000"
                            | "00000000000000000000000001000000"
                            | "00000000000000000000000000000000"
                    )
                    && let Ok(p) = u16::from_str_radix(port_hex, 16)
                    && p > 0
                    && !ports.contains(&p)
                {
                    ports.push(p);
                }
            }
        }
        Some(ports)
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let mut cmd = Command::new("lsof");
        cmd.args([
            "-Pan",
            "-p",
            &pid.to_string(),
            "-iTCP",
            "-sTCP:LISTEN",
            "-Fn",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let out = tokio::time::timeout(Duration::from_secs(2), cmd.output())
            .await
            .ok()?
            .ok()?;
        if !out.status.success() && !out.stderr.is_empty() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut ports = Vec::new();
        for line in text.lines() {
            let Some(addr) = line.strip_prefix('n') else {
                continue;
            };
            let is_local_bind = addr.starts_with("127.0.0.1:")
                || addr.starts_with("*:")
                || addr.starts_with("[::1]:")
                || addr.starts_with("[::]:");
            if is_local_bind
                && let Some((_, port_s)) = addr.rsplit_once(':')
                && let Ok(p) = port_s.parse::<u16>()
                && p > 0
                && !ports.contains(&p)
            {
                ports.push(p);
            }
        }
        Some(ports)
    }
}

async fn resolve_owned_metrics_port_for_pid(pid: u32, preferred: u16) -> Option<u16> {
    if let Some(cmdline) = get_process_cmdline(pid).await
        && let Some(port) = parse_metrics_port_from_cmdline(&cmdline)
    {
        return Some(port);
    }
    let ports = detect_listening_loopback_ports_for_pid(pid).await?;
    if ports.is_empty() {
        return None;
    }
    let mut ordered: Vec<u16> = Vec::with_capacity(ports.len());
    if preferred > 0 && ports.contains(&preferred) {
        ordered.push(preferred);
    }
    for &p in &ports {
        if (DEFAULT_METRICS_PORT..=DEFAULT_METRICS_PORT.saturating_add(14)).contains(&p)
            && !ordered.contains(&p)
        {
            ordered.push(p);
        }
    }
    for &p in &ports {
        if !ordered.contains(&p) {
            ordered.push(p);
        }
    }
    if ordered.len() == 1 {
        return ordered.first().copied();
    }
    for &cand in &ordered {
        if probe_cloudflared_metrics(cand).await.ok {
            return Some(cand);
        }
    }
    ordered.first().copied()
}

fn spawn_named_process(
    cf_path: &Path,
    cfg_path: &Path,
    logfile: &Path,
    metrics_port: Option<u16>,
) -> Result<Child, TunnelOpError> {
    if let Some(parent) = logfile.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let build_named_cmd = |allow_breakaway: bool| -> Command {
        let mut cmd = Command::new(cf_path);
        cmd.args([
            "--config",
            &cfg_path.to_string_lossy(),
            "--logfile",
            &logfile.to_string_lossy(),
        ]);
        if let Some(mp) = metrics_port.filter(|&p| p > 0) {
            cmd.args(["--metrics", &format!("127.0.0.1:{mp}")]);
        }
        cmd.args(["tunnel", "run"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            // 注意：Windows 上 CREATE_NO_WINDOW 与 DETACHED_PROCESS 互斥；
            // 混用 DETACHED_PROCESS 会导致子控制台进程（如批处理桩或子命令）弹出可见终端窗口。
            // 使用 CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW 即可静默脱离控制台并在热切换时存活。
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
            let flags = if allow_breakaway {
                CREATE_BREAKAWAY_FROM_JOB | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW
            } else {
                CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW
            };
            cmd.creation_flags(flags);
        }
        #[cfg(unix)]
        {
            let _ = allow_breakaway;
            cmd.process_group(0);
        }
        #[cfg(all(not(windows), not(unix)))]
        {
            let _ = allow_breakaway;
        }
        cmd
    };

    match build_named_cmd(true).spawn() {
        Ok(c) => Ok(c),
        Err(_) if cfg!(windows) => build_named_cmd(false)
            .spawn()
            .map_err(|e| TunnelOpError::runtime(format!("启动 cloudflared 命名隧道失败: {e}"))),
        Err(e) => Err(TunnelOpError::runtime(format!(
            "启动 cloudflared 命名隧道失败: {e}"
        ))),
    }
}

impl NamedManager {
    pub(super) fn new(
        data_dir: PathBuf,
        log_dir: PathBuf,
        config: Arc<RwLock<AppConfig>>,
        logs: Arc<LogStore>,
    ) -> Self {
        Self::new_with_timing(data_dir, log_dir, config, logs, SupervisorTiming::default())
    }

    pub(crate) fn new_with_timing(
        data_dir: PathBuf,
        log_dir: PathBuf,
        config: Arc<RwLock<AppConfig>>,
        logs: Arc<LogStore>,
        timing: SupervisorTiming,
    ) -> Self {
        Self {
            inner: Arc::new(Mutex::new(NamedInner {
                child: None,
                adopted_pid: None,
                adopted_config_path: None,
                active_metrics_port: None,
                cached_pid_metrics: None,
                started_at: None,
                last_exit_code: None,
                last_exit_at: None,
                starting: false,
                last_start_error: None,
                auto_restarting: false,
                generation: 0,
            })),
            ext_scan_cache: Arc::new(Mutex::new(None)),
            ext_scan_gen: Arc::new(AtomicU64::new(0)),
            ext_scan_in_flight: Arc::new(AtomicBool::new(false)),
            cancel_notify: Arc::new(Notify::new()),
            data_dir,
            log_dir,
            config,
            logs,
            timing,
        }
    }

    fn state_file_path(&self) -> PathBuf {
        self.data_dir.join(NAMED_STATE_FILENAME)
    }

    fn write_state_file(
        state_path: &Path,
        pid: u32,
        cfg_path: &Path,
        cf_path: &Path,
        metrics_port: Option<u16>,
    ) {
        if let Some(parent) = state_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let rec = NamedTunnelStateFile {
            pid,
            config_path: cfg_path.to_string_lossy().into_owned(),
            cloudflared_path: cf_path.to_string_lossy().into_owned(),
            started_at: chrono::Utc::now().to_rfc3339(),
            metrics_port,
        };
        if let Ok(text) = serde_json::to_string_pretty(&rec) {
            let tmp = state_path.with_extension(format!("json.tmp.{}", std::process::id()));
            if fs::write(&tmp, text).is_ok() {
                let _ = fs::rename(&tmp, state_path);
            }
        }
    }

    fn read_state_file(&self) -> Option<NamedTunnelStateFile> {
        let text = fs::read_to_string(self.state_file_path()).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn remove_state_file(&self) {
        let _ = fs::remove_file(self.state_file_path());
    }

    fn resolve_paths(&self, config: &AppConfig) -> Option<(PathBuf, PathBuf, PathBuf)> {
        let tun = config.tunnel.as_ref()?;
        let cf_path = tun
            .cloudflared_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| resolve_cloudflared_binary(config))
            .unwrap_or_else(|| {
                if cfg!(windows) {
                    let pf86 = std::env::var("ProgramFiles(x86)")
                        .unwrap_or_else(|_| r"C:\Program Files (x86)".into());
                    PathBuf::from(pf86).join("cloudflared").join("cloudflared.exe")
                } else {
                    PathBuf::from("/opt/homebrew/bin/cloudflared")
                }
            });
        let cfg_path = tun
            .config_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join(".cloudflared").join("config.yml"));
        let logfile = self.log_dir.join("cloudflared.log");
        Some((cf_path, cfg_path, logfile))
    }

    fn refresh_child_liveness(&self) -> (bool, Option<u32>, Option<i32>, Option<String>, bool) {
        let Ok(mut g) = self.inner.lock() else {
            return (false, None, None, None, false);
        };
        if let Some(ref mut child) = g.child {
            if let Ok(Some(st)) = child.try_wait() {
                g.last_exit_code = st.code();
                g.last_exit_at = Some(chrono::Utc::now().to_rfc3339());
                g.child = None;
                g.active_metrics_port = None;
                g.cached_pid_metrics = None;
            } else {
                return (
                    true,
                    child.id(),
                    g.last_exit_code,
                    g.last_exit_at.clone(),
                    g.auto_restarting,
                );
            }
        }
        (
            false,
            g.adopted_pid,
            g.last_exit_code,
            g.last_exit_at.clone(),
            g.auto_restarting,
        )
    }

    /// 尝试从 `{data_dir}/.named-tunnel.json` 验明并接管热切换保留的命名隧道进程。
    async fn try_adopt_from_state_file(&self, cfg_path: &Path) -> Option<u32> {
        let rec = self.read_state_file()?;
        let cmdline = get_process_cmdline(rec.pid).await;
        if let Some(cmd) = cmdline
            && cmdline_matches_config_path(&cmd, cfg_path)
        {
            let adopted_metrics = rec
                .metrics_port
                .filter(|&p| p > 0)
                .or_else(|| parse_metrics_port_from_cmdline(&cmd));
            let epoch = {
                let mut g = self.inner.lock().ok()?;
                g.adopted_pid = Some(rec.pid);
                g.adopted_config_path = Some(cfg_path.to_path_buf());
                g.active_metrics_port = adopted_metrics;
                g.cached_pid_metrics = None;
                g.started_at = Some(Instant::now());
                g.auto_restarting = false;
                g.generation = g.generation.wrapping_add(1);
                g.generation
            };
            self.cancel_notify.notify_waiters();
            self.spawn_supervisor_task(epoch, cfg_path.to_path_buf());
            self.logs.info(
                "tunnel.named.adopted",
                &[
                    ("pid", json!(rec.pid)),
                    ("configPath", json!(cfg_path.to_string_lossy())),
                ],
            );
            return Some(rec.pid);
        }
        // 状态文件指向的进程已退出或命令行不匹配，清理陈旧状态文件
        self.remove_state_file();
        None
    }

    fn spawn_supervisor_task(&self, epoch: u64, cfg_path: PathBuf) {
        let inner = Arc::clone(&self.inner);
        let cancel = Arc::clone(&self.cancel_notify);
        let config = Arc::clone(&self.config);
        let logs = Arc::clone(&self.logs);
        let state_path = self.state_file_path();
        let log_dir = self.log_dir.clone();
        let timing = self.timing;

        tokio::spawn(async move {
            let mut backoff = timing.initial_backoff;

            loop {
                tokio::select! {
                    _ = cancel.notified() => {
                        let still_same = inner.lock().map(|g| g.generation == epoch).unwrap_or(false);
                        if !still_same {
                            return;
                        }
                    }
                    _ = tokio::time::sleep(timing.poll_interval) => {}
                }

                // 1. 检活：支持托管 Child 句柄与热切换接管的 adopted_pid 两种形态
                enum PollState {
                    Cancelled,
                    Alive,
                    CheckAdopted(u32),
                    Exited {
                        code: Option<i32>,
                        uptime: Duration,
                    },
                }

                let poll_state = {
                    let Ok(mut g) = inner.lock() else {
                        return;
                    };
                    if g.generation != epoch {
                        PollState::Cancelled
                    } else if let Some(ref mut child) = g.child {
                        match child.try_wait() {
                            Ok(Some(st)) => {
                                let code = st.code();
                                let uptime = g
                                    .started_at
                                    .map(|s| s.elapsed())
                                    .unwrap_or_default();
                                g.last_exit_code = code;
                                g.last_exit_at = Some(chrono::Utc::now().to_rfc3339());
                                g.child = None;
                                g.active_metrics_port = None;
                                g.cached_pid_metrics = None;
                                PollState::Exited { code, uptime }
                            }
                            Ok(None) => PollState::Alive,
                            Err(_) => {
                                let uptime = g
                                    .started_at
                                    .map(|s| s.elapsed())
                                    .unwrap_or_default();
                                g.last_exit_code = None;
                                g.last_exit_at = Some(chrono::Utc::now().to_rfc3339());
                                g.child = None;
                                g.active_metrics_port = None;
                                g.cached_pid_metrics = None;
                                PollState::Exited { code: None, uptime }
                            }
                        }
                    } else if let Some(pid) = g.adopted_pid {
                        PollState::CheckAdopted(pid)
                    } else {
                        PollState::Cancelled
                    }
                };

                let (exit_code, uptime) = match poll_state {
                    PollState::Cancelled => return,
                    PollState::Alive => continue,
                    PollState::CheckAdopted(pid) => {
                        let still_alive = get_process_cmdline(pid)
                            .await
                            .is_some_and(|c| cmdline_matches_config_path(&c, &cfg_path));
                        if still_alive {
                            continue;
                        }
                        let uptime = {
                            let Ok(mut g) = inner.lock() else {
                                return;
                            };
                            if g.generation != epoch {
                                return;
                            }
                            g.adopted_pid = None;
                            g.adopted_config_path = None;
                            g.active_metrics_port = None;
                            g.cached_pid_metrics = None;
                            g.last_exit_code = None;
                            g.last_exit_at = Some(chrono::Utc::now().to_rfc3339());
                            g.started_at.map(|s| s.elapsed()).unwrap_or_default()
                        };
                        (None, uptime)
                    }
                    PollState::Exited { code, uptime } => (code, uptime),
                };

                // 2. 进程已异常退出：检查当前配置是否仍处于 Named 模式且开启 autoRestart
                let cfg_snap = config.read().await.clone();
                let should_restart = cfg_snap.effective_tunnel_mode() == TunnelMode::Named
                    && cfg_snap
                        .tunnel
                        .as_ref()
                        .and_then(|t| t.auto_restart)
                        != Some(false);
                if !should_restart {
                    if let Ok(mut g) = inner.lock()
                        && g.generation == epoch
                    {
                        g.auto_restarting = false;
                    }
                    let _ = fs::remove_file(&state_path);
                    return;
                }

                // 稳跑满 2 分钟（stable_reset）重置退避为初始值（10s）
                if uptime >= timing.stable_reset {
                    backoff = timing.initial_backoff;
                }

                {
                    let Ok(mut g) = inner.lock() else {
                        return;
                    };
                    if g.generation != epoch {
                        return;
                    }
                    g.auto_restarting = true;
                }

                logs.warn(
                    "tunnel.named.exited_restarting",
                    &[
                        ("exitCode", json!(exit_code)),
                        ("backoffMs", json!(backoff.as_millis() as u64)),
                    ],
                );

                // 3. 退避等待（可被停止/切换渠道/退出/热切换立刻中断）
                tokio::select! {
                    _ = cancel.notified() => {
                        let still_same = inner.lock().map(|g| g.generation == epoch).unwrap_or(false);
                        if !still_same {
                            return;
                        }
                    }
                    _ = tokio::time::sleep(backoff) => {}
                }

                // 4. 退避到期后二次确认未被取消且配置仍允许守护重启
                let cfg_after = config.read().await.clone();
                let still_allowed = cfg_after.effective_tunnel_mode() == TunnelMode::Named
                    && cfg_after
                        .tunnel
                        .as_ref()
                        .and_then(|t| t.auto_restart)
                        != Some(false);
                {
                    let Ok(mut g) = inner.lock() else {
                        return;
                    };
                    if g.generation != epoch || !still_allowed {
                        if g.generation == epoch {
                            g.auto_restarting = false;
                        }
                        return;
                    }
                }

                let Some(tun) = cfg_after.tunnel.as_ref() else {
                    if let Ok(mut g) = inner.lock()
                        && g.generation == epoch
                    {
                        g.auto_restarting = false;
                    }
                    return;
                };
                let cf_path = tun
                    .cloudflared_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .or_else(|| resolve_cloudflared_binary(&cfg_after));
                let next_cfg_path = tun
                    .config_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home_dir().join(".cloudflared").join("config.yml"));
                let logfile = log_dir.join("cloudflared.log");

                let Some(cf_bin) = cf_path.filter(|p| p.is_file()) else {
                    logs.warn("tunnel.named.restart_missing_bin", &[]);
                    backoff = next_backoff_duration(backoff, timing.initial_backoff, timing.max_backoff);
                    continue;
                };
                if !next_cfg_path.is_file() {
                    logs.warn("tunnel.named.restart_missing_cfg", &[]);
                    backoff = next_backoff_duration(backoff, timing.initial_backoff, timing.max_backoff);
                    continue;
                }

                let preferred_metrics_port = tun.metrics_port.unwrap_or(DEFAULT_METRICS_PORT);
                let assigned_metrics_port = pick_available_metrics_port(preferred_metrics_port);
                match spawn_named_process(&cf_bin, &next_cfg_path, &logfile, assigned_metrics_port) {
                    Ok(child) => {
                        let pid = child.id();
                        let mut cancelled_mid_spawn = false;
                        {
                            let Ok(mut g) = inner.lock() else {
                                return;
                            };
                            if g.generation != epoch {
                                cancelled_mid_spawn = true;
                            } else {
                                g.child = Some(child);
                                g.adopted_pid = None;
                                g.adopted_config_path = None;
                                g.active_metrics_port = assigned_metrics_port;
                                g.cached_pid_metrics = None;
                                g.started_at = Some(Instant::now());
                                g.auto_restarting = false;
                            }
                        }
                        if cancelled_mid_spawn {
                            if let Some(p) = pid {
                                kill_pid_precise(p).await;
                            }
                            return;
                        }
                        if let Some(p) = pid {
                            Self::write_state_file(
                                &state_path,
                                p,
                                &next_cfg_path,
                                &cf_bin,
                                assigned_metrics_port,
                            );
                        }
                        logs.info("tunnel.named.restarted", &[("pid", json!(pid))]);
                        backoff = next_backoff_duration(backoff, timing.initial_backoff, timing.max_backoff);
                    }
                    Err(e) => {
                        logs.warn(
                            "tunnel.named.restart_failed",
                            &[("err", json!(e.message))],
                        );
                        backoff = next_backoff_duration(backoff, timing.initial_backoff, timing.max_backoff);
                    }
                }
            }
        });
    }

    pub(super) fn mark_starting(&self, on: bool) {
        if let Ok(mut g) = self.inner.lock() {
            g.starting = on;
            if on {
                g.last_start_error = None;
            }
        }
    }

    pub(super) fn set_start_error(&self, msg: String) {
        if let Ok(mut g) = self.inner.lock() {
            g.starting = false;
            g.last_start_error = Some(msg);
        }
    }

    fn invalidate_ext_scan_cache(&self) {
        // 持锁递增扫描代际号并清空缓存，确保与后台回写互斥，杜绝旧扫描结果覆盖已停机状态
        if let Ok(mut g) = self.ext_scan_cache.lock() {
            self.ext_scan_gen.fetch_add(1, Ordering::AcqRel);
            *g = None;
        } else {
            self.ext_scan_gen.fetch_add(1, Ordering::AcqRel);
        }
    }

    fn write_ext_scan_cache_if_current(
        cache: &Mutex<Option<ExtScanCacheEntry>>,
        scan_gen_counter: &AtomicU64,
        expected_gen: u64,
        cfg_path: PathBuf,
        found: Option<u32>,
    ) -> bool {
        if let Ok(mut g) = cache.lock()
            && scan_gen_counter.load(Ordering::Acquire) == expected_gen
        {
            *g = Some(ExtScanCacheEntry {
                cfg_path,
                pid: found,
                checked_at: Instant::now(),
            });
            return true;
        }
        false
    }

    fn cached_external_pid_nonblocking(&self, cfg_path: &Path) -> Option<u32> {
        let mut need_refresh = true;
        let mut cached_pid = None;
        if let Ok(g) = self.ext_scan_cache.lock()
            && let Some(ref entry) = *g
            && entry.cfg_path == cfg_path
        {
            cached_pid = entry.pid;
            if entry.checked_at.elapsed() < EXT_SCAN_CACHE_TTL {
                need_refresh = false;
            }
        }
        if need_refresh
            && self
                .ext_scan_in_flight
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            let scan_gen = self.ext_scan_gen.load(Ordering::Acquire);
            let cache = Arc::clone(&self.ext_scan_cache);
            let scan_gen_counter = Arc::clone(&self.ext_scan_gen);
            let flag = Arc::clone(&self.ext_scan_in_flight);
            let cfg_clone = cfg_path.to_path_buf();
            tokio::spawn(async move {
                let found = find_matching_cloudflared_pids(&cfg_clone)
                    .await
                    .first()
                    .copied();
                let _ = Self::write_ext_scan_cache_if_current(
                    &cache,
                    &scan_gen_counter,
                    scan_gen,
                    cfg_clone,
                    found,
                );
                flag.store(false, Ordering::Release);
            });
        }
        cached_pid
    }

    pub(super) async fn start(&self, config: &AppConfig) -> Result<TunnelStartResult, TunnelOpError> {
        self.invalidate_ext_scan_cache();
        let res = self.start_inner(config).await;
        if let Ok(mut g) = self.inner.lock() {
            g.starting = false;
            match &res {
                Ok(_) => g.last_start_error = None,
                Err(e) => g.last_start_error = Some(e.message.clone()),
            }
        }
        res
    }

    async fn start_inner(&self, config: &AppConfig) -> Result<TunnelStartResult, TunnelOpError> {
        let Some((cf_path, cfg_path, logfile)) = self.resolve_paths(config) else {
            return Err(TunnelOpError::bad_request(
                "未启用隧道管理（config.json 里没有 tunnel 段）",
            ));
        };
        if !cf_path.is_file() {
            return Err(TunnelOpError::runtime(format!(
                "找不到 cloudflared: {}",
                cf_path.display()
            )));
        }
        if !cfg_path.is_file() {
            return Err(TunnelOpError::runtime(format!(
                "找不到隧道配置: {}",
                cfg_path.display()
            )));
        }

        let (alive, pid_opt, _, _, _) = self.refresh_child_liveness();
        if alive {
            return Ok(TunnelStartResult {
                started: Some(false),
                pid: pid_opt,
                reason: Some("已在运行（本面板拉起）".to_string()),
                active: Some(true),
                tailscale_url: None,
            });
        }
        if let Some(adopted) = pid_opt
            && get_process_cmdline(adopted)
                .await
                .is_some_and(|c| cmdline_matches_config_path(&c, &cfg_path))
        {
            return Ok(TunnelStartResult {
                started: Some(false),
                pid: Some(adopted),
                reason: Some("已在运行（已接管守护）".to_string()),
                active: Some(true),
                tailscale_url: None,
            });
        }

        // 热切换接管：验明 .named-tunnel.json 记录的 PID 存活且命令行匹配当前 config.yml
        if let Some(adopted_pid) = self.try_adopt_from_state_file(&cfg_path).await {
            return Ok(TunnelStartResult {
                started: Some(false),
                pid: Some(adopted_pid),
                reason: Some("已接管热切换保留的命名隧道进程".to_string()),
                active: Some(true),
                tailscale_url: None,
            });
        }

        // 检查是否有命令行精确匹配当前 config.yml 的外部 cloudflared 实例
        let matched_external = find_matching_cloudflared_pids(&cfg_path).await;
        if let Some(&ext_pid) = matched_external.first() {
            return Ok(TunnelStartResult {
                started: Some(false),
                pid: Some(ext_pid),
                reason: Some("已在运行（外部进程）".to_string()),
                active: Some(true),
                tailscale_url: None,
            });
        }

        let preferred_metrics_port = config
            .tunnel
            .as_ref()
            .and_then(|t| t.metrics_port)
            .unwrap_or(DEFAULT_METRICS_PORT);
        let assigned_metrics_port = pick_available_metrics_port(preferred_metrics_port);
        let child = spawn_named_process(&cf_path, &cfg_path, &logfile, assigned_metrics_port)?;
        let pid = child.id();
        let epoch = {
            let Ok(mut g) = self.inner.lock() else {
                return Err(TunnelOpError::runtime("命名隧道状态锁异常"));
            };
            g.child = Some(child);
            g.adopted_pid = None;
            g.adopted_config_path = None;
            g.active_metrics_port = assigned_metrics_port;
            g.cached_pid_metrics = None;
            g.started_at = Some(Instant::now());
            g.auto_restarting = false;
            g.generation = g.generation.wrapping_add(1);
            g.generation
        };
        if let Some(p) = pid {
            Self::write_state_file(
                &self.state_file_path(),
                p,
                &cfg_path,
                &cf_path,
                assigned_metrics_port,
            );
        }
        self.cancel_notify.notify_waiters();
        self.spawn_supervisor_task(epoch, cfg_path);

        Ok(TunnelStartResult {
            started: Some(true),
            pid,
            reason: None,
            active: Some(true),
            tailscale_url: None,
        })
    }

    /// 热切换停旧服务时调用：仅取消旧守护协程，绝不杀隧道进程且保留 `.named-tunnel.json` 供新服务接管。
    pub(super) fn detach_for_hotswap(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.generation = g.generation.wrapping_add(1);
            g.auto_restarting = false;
            // 仅丢弃 Child 句柄（tokio::process::Child 默认不 kill_on_drop），隧道进程继续在独立进程组存活
            let _ = g.child.take();
            g.adopted_pid = None;
            g.adopted_config_path = None;
            g.active_metrics_port = None;
            g.cached_pid_metrics = None;
        }
        self.cancel_notify.notify_waiters();
    }

    /// 三步精准停止：
    /// 1. 停止受管子进程句柄；
    /// 2. 核验 `.named-tunnel.json` / `adopted_pid` 的 PID 命令行匹配当前 `config.yml` 后精准终止；
    /// 3. 扫描命令行匹配当前 `config.yml` 的 `cloudflared` 实例逐个精准终止（严禁无差别全杀）。
    async fn stop_precise_inner(&self, child_wait_timeout: Duration) {
        let (child_opt, adopted_pid_opt, adopted_cfg_opt) = {
            let Ok(mut g) = self.inner.lock() else {
                return;
            };
            g.generation = g.generation.wrapping_add(1);
            g.auto_restarting = false;
            g.active_metrics_port = None;
            g.cached_pid_metrics = None;
            (
                g.child.take(),
                g.adopted_pid.take(),
                g.adopted_config_path.take(),
            )
        };
        self.cancel_notify.notify_waiters();

        // 第 1 步：受管子进程句柄
        let mut killed_pids: Vec<u32> = Vec::new();
        if let Some(mut child) = child_opt {
            if let Some(p) = child.id() {
                killed_pids.push(p);
            }
            let _ = child.start_kill();
            let _ = tokio::time::timeout(child_wait_timeout, child.wait()).await;
        }

        let cfg_snap = self.config.read().await.clone();
        let current_cfg_path = self
            .resolve_paths(&cfg_snap)
            .map(|(_, cfg_p, _)| cfg_p)
            .or(adopted_cfg_opt);

        // 第 2 步：状态文件 / 接管 PID + config.yml 命令行校验
        let state_rec = self.read_state_file();
        let mut candidate_pids: Vec<(u32, PathBuf)> = Vec::new();
        if let (Some(pid), Some(cfg_p)) = (adopted_pid_opt, &current_cfg_path) {
            candidate_pids.push((pid, cfg_p.clone()));
        }
        if let Some(rec) = state_rec {
            let rec_cfg = PathBuf::from(&rec.config_path);
            let verify_cfg = current_cfg_path.clone().unwrap_or(rec_cfg);
            if !candidate_pids.iter().any(|(p, _)| *p == rec.pid) {
                candidate_pids.push((rec.pid, verify_cfg));
            }
        }
        for (pid, verify_cfg) in candidate_pids {
            if killed_pids.contains(&pid) {
                continue;
            }
            if let Some(cmdline) = get_process_cmdline(pid).await
                && cmdline_matches_config_path(&cmdline, &verify_cfg)
            {
                kill_pid_precise(pid).await;
                killed_pids.push(pid);
            }
        }

        // 第 3 步：扫描命令行匹配当前 config.yml 的 cloudflared 实例
        if let Some(ref cfg_p) = current_cfg_path {
            for pid in find_matching_cloudflared_pids(cfg_p).await {
                if !killed_pids.contains(&pid) {
                    kill_pid_precise(pid).await;
                    killed_pids.push(pid);
                }
            }
        }

        self.remove_state_file();
        self.invalidate_ext_scan_cache();
    }

    pub(super) async fn stop_managed(&self) {
        self.mark_starting(false);
        self.invalidate_ext_scan_cache();
        self.stop_precise_inner(Duration::from_secs(5)).await;
    }

    pub(super) async fn stop_managed_fast(&self) {
        self.mark_starting(false);
        self.invalidate_ext_scan_cache();
        self.stop_precise_inner(Duration::from_millis(200)).await;
    }

    pub(super) async fn status(&self, config: &AppConfig) -> TunnelStatus {
        let named_url = config
            .tunnel_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);

        let Some((cf_path, cfg_path, logfile)) = self.resolve_paths(config) else {
            let default_cfg = home_dir().join(".cloudflared").join("config.yml");
            return TunnelStatus {
                mode: "named".to_string(),
                state: "unconfigured".to_string(),
                label: "未配置".to_string(),
                detail: Some(format!(
                    "未检测到命名隧道配置（{}），请先完成 cloudflared tunnel create 初始化",
                    default_cfg.display()
                )),
                ephemeral: None,
                url: named_url.clone(),
                public_url: named_url,
                process: None,
                quick: None,
                tailscale: None,
                relay: None,
                ingress_hint: None,
            };
        };

        let (starting, last_start_error) = self
            .inner
            .lock()
            .ok()
            .map(|g| (g.starting, g.last_start_error.clone()))
            .unwrap_or((false, None));

        let (child_alive, mut pid, exit_code, last_exit_at, auto_restarting) =
            self.refresh_child_liveness();
        let mut running = child_alive;
        let mut managed = child_alive;

        if !child_alive {
            if let Some(adopted) = pid {
                if get_process_cmdline(adopted)
                    .await
                    .is_some_and(|c| cmdline_matches_config_path(&c, &cfg_path))
                {
                    running = true;
                    managed = true;
                } else {
                    if let Ok(mut g) = self.inner.lock()
                        && g.adopted_pid == Some(adopted)
                    {
                        g.adopted_pid = None;
                        g.adopted_config_path = None;
                        g.active_metrics_port = None;
                        g.cached_pid_metrics = None;
                    }
                    pid = None;
                }
            }
            if !running
                && !auto_restarting
                && !starting
                && let Some(ext_pid) = self.cached_external_pid_nonblocking(&cfg_path)
            {
                running = true;
                pid = Some(ext_pid);
            }
        }

        let exe_missing = !cf_path.is_file();
        let config_missing = !cfg_path.is_file();
        let tail_secrets = self.logs.effective_secrets();
        let sanitized_tail: Vec<String> = read_logfile_tail(&logfile)
            .into_iter()
            .map(|line| sanitize_single_line(&line, 240, &tail_secrets))
            .collect();
        let proc_info = TunnelProcessInfo {
            running,
            managed,
            pid,
            exit_code,
            last_exit_at,
            auto_restarting: Some(auto_restarting),
            tail: sanitized_tail,
            cloudflared_path: cf_path.to_string_lossy().into_owned(),
            config_path: cfg_path.to_string_lossy().into_owned(),
            exe_missing,
            config_missing,
        };

        if exe_missing {
            return TunnelStatus {
                mode: "named".to_string(),
                state: "unavailable".to_string(),
                label: "不可用".to_string(),
                detail: Some(format!("找不到 cloudflared：{}", proc_info.cloudflared_path)),
                ephemeral: None,
                url: named_url.clone(),
                public_url: named_url,
                process: Some(proc_info),
                quick: None,
                tailscale: None,
                relay: None,
                ingress_hint: None,
            };
        }
        if config_missing {
            return TunnelStatus {
                mode: "named".to_string(),
                state: "unavailable".to_string(),
                label: "不可用".to_string(),
                detail: Some(format!("找不到隧道配置：{}", proc_info.config_path)),
                ephemeral: None,
                url: named_url.clone(),
                public_url: named_url,
                process: Some(proc_info),
                quick: None,
                tailscale: None,
                relay: None,
                ingress_hint: None,
            };
        }

        if !running {
            if starting {
                return TunnelStatus {
                    mode: "named".to_string(),
                    state: "connecting".to_string(),
                    label: "启动中".to_string(),
                    detail: Some("正在启动命名隧道…".to_string()),
                    ephemeral: None,
                    url: named_url.clone(),
                    public_url: named_url,
                    process: Some(proc_info),
                    quick: None,
                    tailscale: None,
                    relay: None,
                ingress_hint: None,
                };
            }
            let detail = if auto_restarting {
                "异常退出，隧道守护退避重启中".to_string()
            } else if let Some(err) = last_start_error {
                err
            } else {
                match proc_info.exit_code {
                    Some(c) => format!("未运行，退出码 {c}"),
                    None => "未运行".to_string(),
                }
            };
            return TunnelStatus {
                mode: "named".to_string(),
                state: if auto_restarting {
                    "connecting".to_string()
                } else {
                    "down".to_string()
                },
                label: if auto_restarting {
                    "重启中".to_string()
                } else {
                    "离线".to_string()
                },
                detail: Some(detail),
                ephemeral: None,
                url: named_url.clone(),
                public_url: named_url,
                process: Some(proc_info),
                quick: None,
                tailscale: None,
                relay: None,
                ingress_hint: None,
            };
        }

        let preferred_metrics_port = config
            .tunnel
            .as_ref()
            .and_then(|t| t.metrics_port)
            .unwrap_or(DEFAULT_METRICS_PORT);
        let (owned_metrics_port, used_cached_pid_port) = {
            let (gen_before, cached_lookup) = self
                .inner
                .lock()
                .ok()
                .map(|g| {
                    let gen_epoch = g.generation;
                    if managed
                        && (child_alive || g.adopted_pid == pid)
                        && let Some(mp) = g.active_metrics_port.filter(|&p| p > 0)
                    {
                        return (gen_epoch, Some((Some(mp), false)));
                    }
                    if let (Some(live_pid), Some(cached)) = (pid, g.cached_pid_metrics.as_ref())
                        && cached.pid == live_pid
                        && (cached.port.is_some()
                            || cached.checked_at.elapsed() < Duration::from_secs(3))
                    {
                        return (gen_epoch, Some((cached.port, true)));
                    }
                    (gen_epoch, None)
                })
                .unwrap_or((0, None));
            match cached_lookup {
                Some(pair) => pair,
                None => {
                    if let Some(live_pid) = pid {
                        let resolved =
                            resolve_owned_metrics_port_for_pid(live_pid, preferred_metrics_port)
                                .await;
                        if let Ok(mut g) = self.inner.lock()
                            && g.generation == gen_before
                        {
                            if managed && resolved.is_some() && g.adopted_pid == Some(live_pid) {
                                g.active_metrics_port = resolved;
                            }
                            g.cached_pid_metrics = Some(CachedPidMetricsPort {
                                pid: live_pid,
                                port: resolved,
                                checked_at: Instant::now(),
                            });
                        }
                        (resolved, false)
                    } else {
                        (None, false)
                    }
                }
            }
        };

        let Some(metrics_port) = owned_metrics_port else {
            return TunnelStatus {
                mode: "named".to_string(),
                state: "connecting".to_string(),
                label: "运行中".to_string(),
                detail: Some("进程在跑（尚未检测到归属当前隧道进程的 metrics 端口）".to_string()),
                ephemeral: None,
                url: named_url.clone(),
                public_url: named_url,
                process: Some(proc_info),
                quick: None,
                tailscale: None,
                relay: None,
                ingress_hint: None,
            };
        };

        let metrics = probe_cloudflared_metrics(metrics_port).await;
        if metrics.ok {
            if metrics.ready_connections > 0 {
                return TunnelStatus {
                    mode: "named".to_string(),
                    state: "up".to_string(),
                    label: "在线".to_string(),
                    detail: Some(format!("{} 条就绪连接", metrics.ready_connections)),
                    ephemeral: None,
                    url: named_url.clone(),
                    public_url: named_url,
                    process: Some(proc_info),
                    quick: None,
                    tailscale: None,
                    relay: None,
                ingress_hint: None,
                };
            }
            return TunnelStatus {
                mode: "named".to_string(),
                state: "connecting".to_string(),
                label: "连接中".to_string(),
                detail: Some(format!(
                    "cloudflared 在跑，还没连上 Cloudflare 边缘（metrics :{metrics_port}）"
                )),
                ephemeral: None,
                url: named_url.clone(),
                public_url: named_url,
                process: Some(proc_info),
                quick: None,
                tailscale: None,
                relay: None,
                ingress_hint: None,
            };
        }

        if used_cached_pid_port
            && let Ok(mut g) = self.inner.lock()
            && g.cached_pid_metrics
                .as_ref()
                .is_some_and(|c| Some(c.pid) == pid && c.checked_at.elapsed() >= Duration::from_secs(3))
        {
            g.cached_pid_metrics = None;
        }

        TunnelStatus {
            mode: "named".to_string(),
            state: "connecting".to_string(),
            label: "运行中".to_string(),
            detail: Some(format!(
                "进程在跑（metrics :{metrics_port} 不通，未验证边缘连接）"
            )),
            ephemeral: None,
            url: named_url.clone(),
            public_url: named_url,
            process: Some(proc_info),
            quick: None,
            tailscale: None,
            relay: None,
            ingress_hint: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LogLevel;

    fn make_temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "nexus-named-tunnel-{tag}-{}-{}",
            std::process::id(),
            crate::oauth::now_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn create_stub_script(dir: &Path, name: &str, sleep_secs: u64) -> PathBuf {
        #[cfg(windows)]
        {
            let p = dir.join(format!("{name}.cmd"));
            let body = if sleep_secs == 0 {
                "@echo off\r\nexit /b 1\r\n".to_string()
            } else {
                format!(
                    "@echo off\r\nping -n {} 127.0.0.1 >nul\r\nexit /b 0\r\n",
                    sleep_secs + 1
                )
            };
            fs::write(&p, body).unwrap();
            p
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let p = dir.join(format!("{name}.sh"));
            let body = if sleep_secs == 0 {
                "#!/bin/sh\nexit 1\n".to_string()
            } else {
                format!("#!/bin/sh\nsleep {sleep_secs}\nexit 0\n")
            };
            fs::write(&p, body).unwrap();
            let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o755));
            p
        }
    }

    #[test]
    fn backoff_sequence_caps_at_60s_and_cmdline_matching_normalizes_paths() {
        let init = Duration::from_secs(10);
        let cap = Duration::from_secs(60);
        assert_eq!(next_backoff_duration(Duration::from_secs(10), init, cap), Duration::from_secs(20));
        assert_eq!(next_backoff_duration(Duration::from_secs(20), init, cap), Duration::from_secs(40));
        assert_eq!(next_backoff_duration(Duration::from_secs(40), init, cap), Duration::from_secs(60));
        assert_eq!(next_backoff_duration(Duration::from_secs(60), init, cap), Duration::from_secs(60));

        let cfg = PathBuf::from(r"C:\Users\demo\.cloudflared\config.yml");
        assert!(cmdline_matches_config_path(
            r#""C:\Program Files\cloudflared\cloudflared.exe" --config "c:/users/demo/.cloudflared/config.yml" tunnel run"#,
            &cfg
        ));
        assert!(!cmdline_matches_config_path(
            r#"cloudflared.exe --config C:\other\config.yml tunnel run"#,
            &cfg
        ));
    }

    fn make_test_app_config(tmp: &Path, stub: &Path, cfg_yml: &Path) -> AppConfig {
        let p = tmp.join("test-app-config.json");
        fs::write(
            &p,
            serde_json::to_string_pretty(&json!({
                "root": tmp.to_string_lossy().replace('\\', "/"),
                "tunnelMode": "named",
                "tunnel": {
                    "cloudflaredPath": stub.to_string_lossy(),
                    "configPath": cfg_yml.to_string_lossy(),
                    "metricsPort": 1,
                    "autoStart": true,
                    "autoRestart": true,
                }
            }))
            .unwrap(),
        )
        .unwrap();
        crate::config::load_config_from_path(&p).unwrap()
    }

    static SPAWN_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn named_tunnel_supervisor_restarts_on_exit_and_cancels_on_stop() {
        let _spawn_guard = SPAWN_LOCK.lock().await;
        let tmp = make_temp_dir("supervisor");
        let stub = create_stub_script(&tmp, "cf-exit", 0);
        let cfg_yml = tmp.join("config.yml");
        fs::write(&cfg_yml, "tunnel: test\n").unwrap();

        let app_cfg = make_test_app_config(&tmp, &stub, &cfg_yml);
        let cfg_lock = Arc::new(RwLock::new(app_cfg.clone()));
        let logs = Arc::new(LogStore::new(LogLevel::Debug, None, Vec::new()));

        let mgr = NamedManager::new_with_timing(
            tmp.clone(),
            tmp.join("logs"),
            cfg_lock,
            Arc::clone(&logs),
            SupervisorTiming {
                initial_backoff: Duration::from_millis(80),
                max_backoff: Duration::from_millis(320),
                stable_reset: Duration::from_secs(120),
                poll_interval: Duration::from_millis(25),
            },
        );

        let res = mgr.start(&app_cfg).await.expect("应成功拉起桩进程");
        assert_eq!(res.started, Some(true));
        let first_pid = res.pid.expect("应返回初始 PID");

        // 等待守护检测到退出并完成至少一次退避重启（直接轮询内存状态与状态文件，避免重复触发外部进程扫描）
        let mut saw_restarting = false;
        let mut restarted_pid = None;
        for _ in 0..80 {
            tokio::time::sleep(Duration::from_millis(25)).await;
            if mgr.inner.lock().map(|g| g.auto_restarting).unwrap_or(false) {
                saw_restarting = true;
            }
            if let Some(rec) = mgr.read_state_file()
                && rec.pid != first_pid
            {
                restarted_pid = Some(rec.pid);
                break;
            }
        }
        assert!(
            saw_restarting || restarted_pid.is_some(),
            "异常退出后守护应进入退避重启并产生新 PID"
        );

        // 停止后必须取消挂起重试并清理状态文件
        mgr.stop_managed().await;
        assert!(mgr.read_state_file().is_none());
        let st_after = mgr.status(&app_cfg).await;
        assert_eq!(
            st_after.process.as_ref().and_then(|p| p.auto_restarting),
            Some(false)
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn hotswap_takeover_adopts_live_pid_and_precise_stop_spares_unrelated_process() {
        let _spawn_guard = SPAWN_LOCK.lock().await;
        let tmp = make_temp_dir("hotswap-precise");
        let stub = create_stub_script(&tmp, "cf-long", 20);
        let cfg_a = tmp.join("config-a.yml");
        let cfg_b = tmp.join("config-b.yml");
        fs::write(&cfg_a, "tunnel: a\n").unwrap();
        fs::write(&cfg_b, "tunnel: b\n").unwrap();

        // 启动一个使用 config-b.yml 的无关外部进程
        let mut unrelated_child = spawn_named_process(&stub, &cfg_b, &tmp.join("b.log"), None)
            .expect("应成功启动无关桩进程");
        let unrelated_pid = unrelated_child.id().expect("无关进程应有 PID");

        let app_cfg = make_test_app_config(&tmp, &stub, &cfg_a);
        let cfg_lock = Arc::new(RwLock::new(app_cfg.clone()));
        let logs = Arc::new(LogStore::new(LogLevel::Debug, None, Vec::new()));

        let mgr_old = NamedManager::new_with_timing(
            tmp.clone(),
            tmp.join("logs"),
            Arc::clone(&cfg_lock),
            Arc::clone(&logs),
            SupervisorTiming {
                initial_backoff: Duration::from_millis(80),
                max_backoff: Duration::from_millis(320),
                stable_reset: Duration::from_secs(120),
                poll_interval: Duration::from_millis(30),
            },
        );
        let start_res = mgr_old.start(&app_cfg).await.expect("旧主控启动命名隧道");
        let original_pid = start_res.pid.expect("应记录 PID");
        assert!(tmp.join(NAMED_STATE_FILENAME).is_file());

        // 模拟热切换停旧服务：不杀隧道且保留 .named-tunnel.json
        mgr_old.detach_for_hotswap();
        assert!(tmp.join(NAMED_STATE_FILENAME).is_file());
        assert!(
            get_process_cmdline(original_pid).await.is_some(),
            "热切换停旧服务不得杀死命名隧道进程"
        );

        // 新主控启动后自动验明并接管原 PID
        let mgr_new = NamedManager::new_with_timing(
            tmp.clone(),
            tmp.join("logs"),
            cfg_lock,
            logs,
            SupervisorTiming {
                initial_backoff: Duration::from_millis(80),
                max_backoff: Duration::from_millis(320),
                stable_reset: Duration::from_secs(120),
                poll_interval: Duration::from_millis(30),
            },
        );
        let adopt_res = mgr_new.start(&app_cfg).await.expect("新主控接管命名隧道");
        assert_eq!(adopt_res.started, Some(false));
        assert_eq!(adopt_res.pid, Some(original_pid));

        // 精准停止：仅终止 config-a.yml 对应进程，绝不误杀 config-b.yml 的无关进程
        mgr_new.stop_managed().await;
        assert!(mgr_new.read_state_file().is_none());
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            get_process_cmdline(original_pid).await.is_none(),
            "精准停止后原命名隧道进程应已终止"
        );
        assert!(
            unrelated_child.try_wait().ok().flatten().is_none(),
            "精准停止不得误杀其他 config.yml 的无关进程 (pid={unrelated_pid})"
        );

        kill_pid_precise(unrelated_pid).await;
        let _ = unrelated_child.wait().await;
        let _ = fs::remove_dir_all(&tmp);
    }

    fn compile_metrics_stub_binary(dir: &Path) -> PathBuf {
        let src = dir.join("stub_cloudflared.rs");
        let bin_name = if cfg!(windows) {
            "cloudflared.exe"
        } else {
            "cloudflared"
        };
        let bin = dir.join(bin_name);
        let code = r#"
use std::env;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = env::args().collect();
    let mut metrics_addr: Option<String> = None;
    let mut ready_conns: u64 = 3;
    let mut idx = 1;
    while idx < args.len() {
        match args[idx].as_str() {
            "--metrics" if idx + 1 < args.len() => {
                metrics_addr = Some(args[idx + 1].clone());
                idx += 2;
            }
            "--fallback-metrics" if idx + 1 < args.len() => {
                if metrics_addr.is_none() {
                    metrics_addr = Some(args[idx + 1].clone());
                }
                idx += 2;
            }
            "--ready-conns" if idx + 1 < args.len() => {
                ready_conns = args[idx + 1].parse().unwrap_or(3);
                idx += 2;
            }
            _ => {
                idx += 1;
            }
        }
    }
    let Some(addr) = metrics_addr else {
        thread::sleep(Duration::from_secs(20));
        return;
    };
    let listener = TcpListener::bind(&addr).expect("stub bind metrics");
    listener.set_nonblocking(true).expect("nonblocking");
    let body = format!("{{\"status\":200,\"readyConnections\":{ready_conns}}}");
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(20) {
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
            let mut buf = [0u8; 512];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        } else {
            thread::sleep(Duration::from_millis(15));
        }
    }
}
"#;
        fs::write(&src, code).unwrap();
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
        let mut rustc_cmd = std::process::Command::new(rustc);
        rustc_cmd.arg(&src).arg("-O").arg("-o").arg(&bin);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            rustc_cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let st = rustc_cmd
            .status()
            .expect("应能调用 rustc 编译测试桩二进制");
        assert!(st.success(), "rustc 编译测试桩二进制应成功");
        bin
    }

    async fn spawn_foreign_metrics_listener(ready_conns: u64) -> (u16, tokio::sync::oneshot::Sender<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("应能绑定模拟外部隧道的 metrics 端口");
        let port = listener.local_addr().unwrap().port();
        let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let body = format!("{{\"status\":200,\"readyConnections\":{ready_conns},\"connectorId\":\"foreign\"}}");
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            loop {
                tokio::select! {
                    _ = &mut rx => break,
                    acc = listener.accept() => {
                        if let Ok((mut stream, _)) = acc {
                            let resp_bytes = resp.clone().into_bytes();
                            tokio::spawn(async move {
                                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                                let mut buf = [0u8; 512];
                                let _ = stream.read(&mut buf).await;
                                let _ = stream.write_all(&resp_bytes).await;
                                let _ = stream.shutdown().await;
                            });
                        } else {
                            break;
                        }
                    }
                }
            }
        });
        (port, tx)
    }

    #[tokio::test]
    async fn status_ignores_foreign_metrics_when_stopped_and_binds_owned_metrics_port_when_running() {
        let _spawn_guard = SPAWN_LOCK.lock().await;
        let tmp = make_temp_dir("metrics-isolation");
        let cf_bin = compile_metrics_stub_binary(&tmp);
        let cfg_yml = tmp.join("config.yml");
        fs::write(&cfg_yml, "tunnel: metrics-isolation\n").unwrap();

        // 模拟同机另一个无关 cloudflared 长期占用配置的默认 metrics 端口并返回 4 条就绪连接
        let (foreign_port, stop_foreign) = spawn_foreign_metrics_listener(4).await;

        let p = tmp.join("test-app-config.json");
        fs::write(
            &p,
            serde_json::to_string_pretty(&json!({
                "root": tmp.to_string_lossy().replace('\\', "/"),
                "tunnelMode": "named",
                "tunnel": {
                    "cloudflaredPath": cf_bin.to_string_lossy(),
                    "configPath": cfg_yml.to_string_lossy(),
                    "metricsPort": foreign_port,
                    "autoStart": false,
                    "autoRestart": true,
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let app_cfg = crate::config::load_config_from_path(&p).unwrap();
        let cfg_lock = Arc::new(RwLock::new(app_cfg.clone()));
        let logs = Arc::new(LogStore::new(LogLevel::Debug, None, Vec::new()));

        let mgr = NamedManager::new_with_timing(
            tmp.clone(),
            tmp.join("logs"),
            Arc::clone(&cfg_lock),
            Arc::clone(&logs),
            SupervisorTiming {
                initial_backoff: Duration::from_secs(5),
                max_backoff: Duration::from_secs(10),
                stable_reset: Duration::from_secs(120),
                poll_interval: Duration::from_millis(50),
            },
        );

        // 1. 未启动时：即便 foreign_port 返回 4 条就绪连接，自身未运行也必须报 down / 离线，绝不能误报 up
        let st_initial = mgr.status(&app_cfg).await;
        assert_eq!(st_initial.state, "down");
        assert_eq!(st_initial.label, "离线");
        assert_eq!(st_initial.process.as_ref().map(|p| p.running), Some(false));

        // 2. 启动托管命名隧道：因 foreign_port 已被占用，主控应自动分配空闲 --metrics 端口并读到自家桩进程的 3 条连接（而非外部的 4 条）
        let start_res = mgr.start(&app_cfg).await.expect("应成功启动命名隧道桩");
        assert_eq!(start_res.started, Some(true));

        let mut st_running = mgr.status(&app_cfg).await;
        for _ in 0..30 {
            if st_running.state == "up" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            st_running = mgr.status(&app_cfg).await;
        }
        assert_eq!(st_running.state, "up");
        assert_eq!(
            st_running.detail.as_deref(),
            Some("3 条就绪连接"),
            "运行期必须读取自身隧道进程的 metrics（3 条），不得串读外部占用端口（4 条）"
        );

        // 3. 热切换接管（且模拟升级前旧版 .named-tunnel.json 不含 metricsPort 字段）：新主控接管后仍须定位到该 PID 真实监听端口（3 条）
        let saved_rec = mgr.read_state_file().expect("应已写入状态文件");
        mgr.detach_for_hotswap();
        fs::write(
            tmp.join(NAMED_STATE_FILENAME),
            serde_json::to_string_pretty(&json!({
                "pid": saved_rec.pid,
                "configPath": saved_rec.config_path,
                "cloudflaredPath": saved_rec.cloudflared_path,
                "startedAt": saved_rec.started_at,
            }))
            .unwrap(),
        )
        .unwrap();

        let mgr_adopted = NamedManager::new_with_timing(
            tmp.clone(),
            tmp.join("logs"),
            Arc::clone(&cfg_lock),
            Arc::clone(&logs),
            SupervisorTiming::default(),
        );
        let adopt_res = mgr_adopted.start(&app_cfg).await.expect("应接管原 PID");
        assert_eq!(adopt_res.started, Some(false));
        assert_eq!(adopt_res.pid, Some(saved_rec.pid));
        let st_adopted = mgr_adopted.status(&app_cfg).await;
        assert_eq!(st_adopted.state, "up");
        assert_eq!(
            st_adopted.detail.as_deref(),
            Some("3 条就绪连接"),
            "热切换接管旧状态文件后仍须读取被接管 PID 的真实 metrics 端口"
        );

        // 4. 点击停止隧道后：即使外部 foreign_port 仍在返回 4 条连接，自身停止后必须立即回到 down / 离线
        mgr_adopted.stop_managed().await;
        let st_stopped = mgr_adopted.status(&app_cfg).await;
        assert_eq!(st_stopped.state, "down");
        assert_eq!(st_stopped.label, "离线");
        assert_eq!(st_stopped.process.as_ref().map(|p| p.running), Some(false));

        // 5. 外部手动启动的匹配 config.yml 进程（命令行未传 --metrics，自动顺延监听 fallback 端口返回 2 条连接），
        //    同时模拟上一代已退出 adopted_pid 在守护尚未清场前遗留了旧 active_metrics_port = Some(foreign_port)：
        //    status() 检出 adopted_pid 失效后必须清理旧 active_metrics_port，并按新外部 PID 反查到 2 条而非串读 foreign_port 的 4 条
        if let Ok(mut g) = mgr_adopted.inner.lock() {
            g.adopted_pid = Some(999_999_991);
            g.active_metrics_port = Some(foreign_port);
        }
        let fallback_hold = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let fallback_port = fallback_hold.local_addr().unwrap().port();
        drop(fallback_hold);
        let mut ext_cmd = Command::new(&cf_bin);
        ext_cmd
            .args([
                "--config",
                &cfg_yml.to_string_lossy(),
                "--fallback-metrics",
                &format!("127.0.0.1:{fallback_port}"),
                "--ready-conns",
                "2",
                "tunnel",
                "run",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        configure_hidden_command(&mut ext_cmd);
        let mut ext_child = ext_cmd
            .spawn()
            .expect("应启动模拟外部顺延端口的 cloudflared 桩");
        let ext_pid = ext_child.id().expect("外部桩应有 PID");

        let mut st_ext = mgr_adopted.status(&app_cfg).await;
        for _ in 0..30 {
            if st_ext.state == "up" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
            st_ext = mgr_adopted.status(&app_cfg).await;
        }
        assert_eq!(st_ext.process.as_ref().map(|p| p.running), Some(true));
        assert_eq!(st_ext.state, "up");
        assert_eq!(
            st_ext.detail.as_deref(),
            Some("2 条就绪连接"),
            "未传 --metrics 的外部匹配进程也应按 PID 识别其真实监听端口（2 条），不得串读 foreign_port（4 条）"
        );

        kill_pid_precise(ext_pid).await;
        let _ = ext_child.wait().await;
        let _ = stop_foreign.send(());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn logfile_tail_is_sanitized_and_ext_scan_generation_rejects_stale_writes() {
        let tmp = make_temp_dir("tail-redact-and-scan-gen");
        let stub = create_stub_script(&tmp, "cf-dummy", 0);
        let cfg_yml = tmp.join("config.yml");
        fs::write(&cfg_yml, "tunnel: test-redact\n").unwrap();
        let log_dir = tmp.join("logs");
        fs::create_dir_all(&log_dir).unwrap();

        let secret_tok = "nxr_super_secret_named_tail_token_999";
        let long_tail = format!("ERR token={secret_tok} extra={}\n", "X".repeat(300));
        fs::write(log_dir.join("cloudflared.log"), long_tail).unwrap();

        let app_cfg = make_test_app_config(&tmp, &stub, &cfg_yml);
        let cfg_lock = Arc::new(RwLock::new(app_cfg.clone()));
        let logs = Arc::new(LogStore::new(
            LogLevel::Info,
            None,
            vec![secret_tok.to_string()],
        ));

        let mgr = NamedManager::new_with_timing(
            tmp.clone(),
            log_dir,
            cfg_lock,
            logs,
            SupervisorTiming::default(),
        );

        // 1. status() 返回的 proc_info.tail 必须对所有敏感密钥脱敏并按 240 字符截断
        let st = mgr.status(&app_cfg).await;
        let tail = &st.process.expect("process 信息应存在").tail;
        assert_eq!(tail.len(), 1);
        assert!(
            !tail[0].contains(secret_tok),
            "cloudflared.log 尾部必须脱敏密钥: {}",
            tail[0]
        );
        assert!(
            tail[0].chars().count() <= 243,
            "单行日志长度应在 240 字符 + '...' 上限内: {}",
            tail[0].chars().count()
        );

        // 2. 扫描代际递增后，旧代际回写必须被丢弃，防止已停机隧道被误标运行中
        let old_gen = mgr.ext_scan_gen.load(Ordering::Acquire);
        mgr.invalidate_ext_scan_cache();
        let wrote_stale = NamedManager::write_ext_scan_cache_if_current(
            &mgr.ext_scan_cache,
            &mgr.ext_scan_gen,
            old_gen,
            cfg_yml.clone(),
            Some(42424),
        );
        assert!(!wrote_stale, "过期代际的扫描结果不得回写缓存");
        assert!(mgr.ext_scan_cache.lock().unwrap().is_none());

        let cur_gen = mgr.ext_scan_gen.load(Ordering::Acquire);
        let wrote_cur = NamedManager::write_ext_scan_cache_if_current(
            &mgr.ext_scan_cache,
            &mgr.ext_scan_gen,
            cur_gen,
            cfg_yml,
            Some(51515),
        );
        assert!(wrote_cur, "当前代际的扫描结果应允许写入缓存");
        assert_eq!(
            mgr.ext_scan_cache.lock().unwrap().as_ref().and_then(|e| e.pid),
            Some(51515)
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}
