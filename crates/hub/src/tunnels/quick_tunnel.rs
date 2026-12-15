use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use regex::Regex;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

use crate::config::AppConfig;
use crate::log_store::LogStore;

use super::{QuickTunnelInfo, TunnelOpError};
use super::cloudflared_bin::{
    TAIL_LINES, configure_hidden_command, download_cloudflared, resolve_cloudflared_binary,
};

struct QuickInner {
    child: Option<Child>,
    downloading: bool,
    pid: Option<u32>,
    url: Option<String>,
    error: Option<String>,
    tail: VecDeque<String>,
    binary_path: Option<String>,
}

pub(super) struct QuickManager {
    inner: Arc<Mutex<QuickInner>>,
    logs: Arc<LogStore>,
}

impl QuickManager {
    pub(super) fn new(logs: Arc<LogStore>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(QuickInner {
                child: None,
                downloading: false,
                pid: None,
                url: None,
                error: None,
                tail: VecDeque::with_capacity(TAIL_LINES + 1),
                binary_path: None,
            })),
            logs,
        }
    }

    fn refresh_liveness(&self) {
        if let Ok(mut g) = self.inner.lock()
            && let Some(ref mut child) = g.child
            && let Ok(Some(status)) = child.try_wait()
        {
            g.child = None;
            g.pid = None;
            g.url = None;
            if g.error.is_none() && !status.success() {
                g.error = Some(format!("cloudflared 已退出 ({status})"));
            }
        }
    }

    pub(super) fn info(&self) -> QuickTunnelInfo {
        self.refresh_liveness();
        let Ok(g) = self.inner.lock() else {
            return QuickTunnelInfo::default();
        };
        QuickTunnelInfo {
            running: g.child.is_some(),
            downloading: g.downloading,
            pid: g.pid,
            url: g.url.clone(),
            error: g.error.clone(),
            tail: g.tail.iter().cloned().collect(),
            binary_path: g.binary_path.clone(),
        }
    }

    pub(super) fn current_url(&self) -> Option<String> {
        self.refresh_liveness();
        self.inner
            .lock()
            .ok()
            .and_then(|g| if g.child.is_some() { g.url.clone() } else { None })
    }

    pub(super) fn is_running(&self) -> bool {
        self.refresh_liveness();
        self.inner.lock().map(|g| g.child.is_some()).unwrap_or(false)
    }

    pub(super) async fn stop(&self) {
        let child_opt = self.inner.lock().ok().and_then(|mut g| {
            g.url = None;
            g.pid = None;
            g.downloading = false;
            g.child.take()
        });
        if let Some(mut child) = child_opt {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
        }
    }

    pub(super) async fn stop_fast(&self) {
        let child_opt = self.inner.lock().ok().and_then(|mut g| {
            g.url = None;
            g.pid = None;
            g.downloading = false;
            g.child.take()
        });
        if let Some(mut child) = child_opt {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_millis(200), child.wait()).await;
        }
    }

    pub(super) async fn start(&self, local_port: u16, config: &AppConfig) -> Result<QuickTunnelInfo, TunnelOpError> {
        if self.is_running() {
            return Ok(self.info());
        }

        let bin_path = match resolve_cloudflared_binary(config) {
            Some(p) => p,
            None => {
                if let Ok(mut g) = self.inner.lock() {
                    g.downloading = true;
                    g.error = None;
                }
                let dl = download_cloudflared(&self.logs).await;
                if let Ok(mut g) = self.inner.lock() {
                    g.downloading = false;
                }
                match dl {
                    Ok(p) => p,
                    Err(e) => {
                        if let Ok(mut g) = self.inner.lock() {
                            g.error = Some(e.clone());
                        }
                        return Err(TunnelOpError::runtime(e));
                    }
                }
            }
        };

        let mut cmd = Command::new(&bin_path);
        cmd.args([
            "tunnel",
            "--no-autoupdate",
            "--url",
            &format!("http://127.0.0.1:{local_port}"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        configure_hidden_command(&mut cmd);

        let mut child = cmd
            .spawn()
            .map_err(|e| TunnelOpError::runtime(format!("启动 cloudflared 临时隧道失败: {e}")))?;
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        if let Ok(mut g) = self.inner.lock() {
            g.child = Some(child);
            g.pid = pid;
            g.url = None;
            g.error = None;
            g.tail.clear();
            g.binary_path = Some(bin_path.to_string_lossy().into_owned());
        }

        let (url_tx, mut url_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let url_re = Regex::new(r"(?i)https://[a-z0-9-]+\.trycloudflare\.com")
            .expect("trycloudflare 正则合法");

        let spawn_reader = |reader_opt: Option<_>,
                            inner_arc: Arc<Mutex<QuickInner>>,
                            tx: tokio::sync::mpsc::UnboundedSender<String>,
                            re: Regex| {
            if let Some(stream) = reader_opt {
                tokio::spawn(async move {
                    let mut lines = BufReader::new(stream).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let trimmed = line.trim().to_string();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Some(m) = re.find(&trimmed) {
                            let found = m.as_str().to_ascii_lowercase();
                            if let Ok(mut g) = inner_arc.lock()
                                && g.url.is_none()
                            {
                                g.url = Some(found.clone());
                            }
                            let _ = tx.send(found);
                        }
                        if let Ok(mut g) = inner_arc.lock() {
                            if g.tail.len() >= TAIL_LINES {
                                g.tail.pop_front();
                            }
                            g.tail.push_back(trimmed);
                        }
                    }
                });
            }
        };

        if let Some(out) = stdout {
            let inner_arc = Arc::clone(&self.inner);
            let tx = url_tx.clone();
            let re = url_re.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(out).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let trimmed = line.trim().to_string();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Some(m) = re.find(&trimmed) {
                        let found = m.as_str().to_ascii_lowercase();
                        if let Ok(mut g) = inner_arc.lock()
                            && g.url.is_none()
                        {
                            g.url = Some(found.clone());
                        }
                        let _ = tx.send(found);
                    }
                }
            });
        }
        spawn_reader(stderr, Arc::clone(&self.inner), url_tx, url_re);

        // 最多等待 15 秒捕获 trycloudflare 临时域名；若进程仍存活但尚未吐出域名，返回 connecting 状态不阻塞
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            tokio::select! {
                maybe_url = url_rx.recv() => {
                    if maybe_url.is_some() {
                        break;
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(200)) => {
                    self.refresh_liveness();
                    let alive = self.is_running();
                    if !alive {
                        let err_msg = self
                            .inner
                            .lock()
                            .ok()
                            .and_then(|g| g.tail.back().cloned().or_else(|| g.error.clone()))
                            .unwrap_or_else(|| "cloudflared 临时隧道进程提前退出".to_string());
                        if let Ok(mut g) = self.inner.lock() {
                            g.error = Some(err_msg.clone());
                        }
                        return Err(TunnelOpError::runtime(err_msg));
                    }
                    if tokio::time::Instant::now() >= deadline {
                        break;
                    }
                }
            }
        }

        Ok(self.info())
    }
}
