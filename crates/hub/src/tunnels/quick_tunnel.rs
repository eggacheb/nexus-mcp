use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use regex::Regex;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

use crate::config::AppConfig;
use crate::log_store::{LogStore, sanitize_single_line};

use super::{QuickTunnelInfo, TunnelOpError};
use super::cloudflared_bin::{
    TAIL_LINES, configure_hidden_command, download_cloudflared, resolve_cloudflared_binary,
};

struct QuickInner {
    child: Option<Child>,
    starting: bool,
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
                starting: false,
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

    pub(super) fn mark_starting(&self) {
        if let Ok(mut g) = self.inner.lock()
            && g.child.is_none()
        {
            g.starting = true;
            g.error = None;
        }
    }

    pub(super) fn clear_starting(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.starting = false;
        }
    }

    pub(super) fn is_starting(&self) -> bool {
        self.inner
            .lock()
            .map(|g| g.starting || g.downloading)
            .unwrap_or(false)
    }

    pub(super) async fn stop(&self) {
        let child_opt = self.inner.lock().ok().and_then(|mut g| {
            g.url = None;
            g.pid = None;
            g.starting = false;
            g.downloading = false;
            g.error = None;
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
            g.starting = false;
            g.downloading = false;
            g.error = None;
            g.child.take()
        });
        if let Some(mut child) = child_opt {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_millis(200), child.wait()).await;
        }
    }

    pub(super) async fn start(&self, local_port: u16, config: &AppConfig) -> Result<QuickTunnelInfo, TunnelOpError> {
        if self.is_running() {
            self.clear_starting();
            return Ok(self.info());
        }
        self.mark_starting();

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
                            g.starting = false;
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
        .stderr(Stdio::piped())
        .kill_on_drop(true);
        configure_hidden_command(&mut cmd);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let msg = format!("启动 cloudflared 临时隧道失败: {e}");
                if let Ok(mut g) = self.inner.lock() {
                    g.starting = false;
                    g.error = Some(msg.clone());
                }
                return Err(TunnelOpError::runtime(msg));
            }
        };
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        if let Ok(mut g) = self.inner.lock() {
            g.child = Some(child);
            g.starting = false;
            g.pid = pid;
            g.url = None;
            g.error = None;
            g.tail.clear();
            g.binary_path = Some(bin_path.to_string_lossy().into_owned());
        }

        let (url_tx, mut url_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let url_re = Regex::new(r"(?i)https://[a-z0-9-]+\.trycloudflare\.com")
            .expect("trycloudflare 正则合法");

        fn spawn_reader<R>(
            reader_opt: Option<R>,
            inner_arc: Arc<Mutex<QuickInner>>,
            logs_arc: Arc<LogStore>,
            tx: tokio::sync::mpsc::UnboundedSender<String>,
            re: Regex,
            append_tail: bool,
        ) -> Option<tokio::task::JoinHandle<()>>
        where
            R: tokio::io::AsyncRead + Unpin + Send + 'static,
        {
            reader_opt.map(|stream| {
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
                        if append_tail {
                            let secrets = logs_arc.effective_secrets();
                            let safe_line = sanitize_single_line(&trimmed, 240, &secrets);
                            if let Ok(mut g) = inner_arc.lock() {
                                if g.tail.len() >= TAIL_LINES {
                                    g.tail.pop_front();
                                }
                                g.tail.push_back(safe_line);
                            }
                        }
                    }
                })
            })
        }

        let _stdout_handle = spawn_reader(
            stdout,
            Arc::clone(&self.inner),
            Arc::clone(&self.logs),
            url_tx.clone(),
            url_re.clone(),
            false,
        );
        let mut stderr_handle = spawn_reader(
            stderr,
            Arc::clone(&self.inner),
            Arc::clone(&self.logs),
            url_tx,
            url_re,
            true,
        );

        // 最多等待 15 秒捕获 trycloudflare 临时域名；若进程仍存活但尚未吐出域名，返回 url: None, running: true（由上层映射为 connecting）
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        let mut url_closed = false;
        loop {
            tokio::select! {
                maybe_url = url_rx.recv(), if !url_closed => {
                    match maybe_url {
                        Some(_) => break,
                        None => {
                            url_closed = true;
                        }
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(200)) => {
                    if !self.is_running() {
                        if let Some(h) = stderr_handle.take() {
                            let _ = tokio::time::timeout(Duration::from_millis(300), h).await;
                        }
                        let raw_err = self
                            .inner
                            .lock()
                            .ok()
                            .and_then(|g| g.tail.back().cloned().or_else(|| g.error.clone()))
                            .unwrap_or_else(|| "cloudflared 临时隧道进程提前退出".to_string());
                        let secrets = self.logs.effective_secrets();
                        let err_msg = sanitize_single_line(&raw_err, 240, &secrets);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{LogLevel, load_config_from_path};

    #[tokio::test]
    async fn quick_start_returns_error_promptly_when_process_exits_early() {
        let dir = std::env::temp_dir().join(format!(
            "nexus-quick-tunnel-test-{}-{}",
            std::process::id(),
            crate::oauth::now_ms()
        ));
        std::fs::create_dir_all(&dir).expect("create tempdir");
        #[cfg(windows)]
        let stub = {
            let p = dir.join("fake-cloudflared.cmd");
            std::fs::write(
                &p,
                "@echo off\r\necho quick tunnel provisioning failed with status 429 1>&2\r\nexit /b 1\r\n",
            )
            .expect("write stub");
            p
        };
        #[cfg(not(windows))]
        let stub = {
            use std::os::unix::fs::PermissionsExt;
            let p = dir.join("fake-cloudflared.sh");
            std::fs::write(
                &p,
                "#!/bin/sh\necho 'quick tunnel provisioning failed with status 429' >&2\nexit 1\n",
            )
            .expect("write stub");
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755))
                .expect("chmod stub");
            p
        };

        let cfg_path = dir.join("config.json");
        let raw = serde_json::json!({
            "root": dir.to_string_lossy(),
            "token": "0123456789abcdef0123456789abcdef",
            "tunnel": {
                "enabled": true,
                "cloudflaredPath": stub.to_string_lossy()
            }
        });
        std::fs::write(&cfg_path, serde_json::to_string_pretty(&raw).unwrap())
            .expect("write config");
        let cfg = load_config_from_path(&cfg_path).expect("load config");
        let logs = Arc::new(LogStore::new(LogLevel::Info, None, vec![]));
        let mgr = QuickManager::new(logs);

        let result = tokio::time::timeout(Duration::from_secs(3), mgr.start(18797, &cfg)).await;
        let _ = std::fs::remove_dir_all(&dir);
        let op_res = result.expect("quick.start 不应在子进程提前退出后陷入死循环或超时");
        let err = op_res.expect_err("子进程以 429 退出时应返回 Err");
        assert!(
            err.message.contains("429"),
            "错误信息应保留 cloudflared stderr 尾部原因，实际: {}",
            err.message
        );
    }
}
