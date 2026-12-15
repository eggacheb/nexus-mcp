use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;

use tokio::process::{Child, Command};

use crate::config::AppConfig;

#[cfg(windows)]
use super::cloudflared_bin::CREATE_NO_WINDOW;
use super::cloudflared_bin::{
    home_dir, is_external_cloudflared_running, read_logfile_tail, resolve_cloudflared_binary,
};
use super::probe::{DEFAULT_METRICS_PORT, probe_cloudflared_metrics};
use super::{TunnelOpError, TunnelProcessInfo, TunnelStartResult, TunnelStatus};

struct NamedInner {
    child: Option<Child>,
    last_exit_code: Option<i32>,
    last_exit_at: Option<String>,
}

pub(super) struct NamedManager {
    inner: Mutex<NamedInner>,
    log_dir: PathBuf,
}

impl NamedManager {
    pub(super) fn new(log_dir: PathBuf) -> Self {
        Self {
            inner: Mutex::new(NamedInner {
                child: None,
                last_exit_code: None,
                last_exit_at: None,
            }),
            log_dir,
        }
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

    fn refresh_liveness(&self) -> (bool, Option<u32>, Option<i32>, Option<String>) {
        let Ok(mut g) = self.inner.lock() else {
            return (false, None, None, None);
        };
        if let Some(ref mut child) = g.child {
            if let Ok(Some(st)) = child.try_wait() {
                g.last_exit_code = st.code();
                g.last_exit_at = Some(chrono::Utc::now().to_rfc3339());
                g.child = None;
            } else {
                return (true, child.id(), g.last_exit_code, g.last_exit_at.clone());
            }
        }
        (false, None, g.last_exit_code, g.last_exit_at.clone())
    }

    pub(super) async fn start(&self, config: &AppConfig) -> Result<TunnelStartResult, TunnelOpError> {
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

        let (alive, pid, _, _) = self.refresh_liveness();
        if alive {
            return Ok(TunnelStartResult {
                started: Some(false),
                pid,
                reason: Some("已在运行（本面板拉起）".to_string()),
                active: Some(true),
                tailscale_url: None,
            });
        }
        if is_external_cloudflared_running().await {
            return Ok(TunnelStartResult {
                started: Some(false),
                pid: None,
                reason: Some("已在运行（外部进程）".to_string()),
                active: Some(true),
                tailscale_url: None,
            });
        }

        if let Some(parent) = logfile.parent() {
            let _ = fs::create_dir_all(parent);
        }

        let build_named_cmd = |allow_breakaway: bool| -> Command {
            let mut cmd = Command::new(&cf_path);
            cmd.args([
                "--config",
                &cfg_path.to_string_lossy(),
                "--logfile",
                &logfile.to_string_lossy(),
                "tunnel",
                "run",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
            #[cfg(windows)]
            {
                const DETACHED_PROCESS: u32 = 0x0000_0008;
                const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
                let flags = if allow_breakaway {
                    CREATE_BREAKAWAY_FROM_JOB | DETACHED_PROCESS | CREATE_NO_WINDOW
                } else {
                    DETACHED_PROCESS | CREATE_NO_WINDOW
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

        let child = match build_named_cmd(true).spawn() {
            Ok(c) => c,
            Err(_) if cfg!(windows) => build_named_cmd(false)
                .spawn()
                .map_err(|e| TunnelOpError::runtime(format!("启动 cloudflared 命名隧道失败: {e}")))?,
            Err(e) => {
                return Err(TunnelOpError::runtime(format!(
                    "启动 cloudflared 命名隧道失败: {e}"
                )));
            }
        };
        let pid = child.id();
        if let Ok(mut g) = self.inner.lock() {
            g.child = Some(child);
        }
        Ok(TunnelStartResult {
            started: Some(true),
            pid,
            reason: None,
            active: Some(true),
            tailscale_url: None,
        })
    }

    pub(super) async fn stop_managed(&self) {
        let child_opt = self.inner.lock().ok().and_then(|mut g| g.child.take());
        if let Some(mut child) = child_opt {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
        }
    }

    pub(super) async fn stop_managed_fast(&self) {
        let child_opt = self.inner.lock().ok().and_then(|mut g| g.child.take());
        if let Some(mut child) = child_opt {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_millis(200), child.wait()).await;
        }
    }

    pub(super) async fn status(&self, config: &AppConfig) -> TunnelStatus {
        let named_url = config
            .tunnel_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);

        let Some((cf_path, cfg_path, logfile)) = self.resolve_paths(config) else {
            return TunnelStatus {
                mode: "named".to_string(),
                state: "unconfigured".to_string(),
                label: "未启用管理".to_string(),
                detail: Some("config.json 加 tunnel 段，面板才能在这里验证隧道连通性".to_string()),
                ephemeral: None,
                url: named_url.clone(),
                public_url: named_url,
                process: None,
                quick: None,
                tailscale: None,
            };
        };

        let (alive, pid, exit_code, last_exit_at) = self.refresh_liveness();
        let mut running = alive;
        let managed = alive;
        if !alive && is_external_cloudflared_running().await {
            running = true;
        }

        let exe_missing = !cf_path.is_file();
        let config_missing = !cfg_path.is_file();
        let proc_info = TunnelProcessInfo {
            running,
            managed,
            pid,
            exit_code,
            last_exit_at,
            auto_restarting: Some(false),
            tail: read_logfile_tail(&logfile),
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
            };
        }

        let metrics_port = config
            .tunnel
            .as_ref()
            .and_then(|t| t.metrics_port)
            .unwrap_or(DEFAULT_METRICS_PORT);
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
            };
        }

        if !running {
            let detail = match proc_info.exit_code {
                Some(c) => format!("未运行，退出码 {c}"),
                None => "未运行".to_string(),
            };
            return TunnelStatus {
                mode: "named".to_string(),
                state: "down".to_string(),
                label: "离线".to_string(),
                detail: Some(detail),
                ephemeral: None,
                url: named_url.clone(),
                public_url: named_url,
                process: Some(proc_info),
                quick: None,
                tailscale: None,
            };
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
        }
    }
}
