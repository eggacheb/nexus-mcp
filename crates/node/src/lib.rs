//! `nexus-node` 纯 Rust 轻量客户端节点核心库。
//!
//! 职责：
//! 1. 凭一次性配对码（`nxp1_...`）或局域网免码敲门（`/node/knock`）换取长效 `node_token` 并持久化到 `node.json`；
//! 2. 通过反向 WebSocket（`ws://` / `wss://.../node/ws`）长连主控，内置 15s 心跳保活与指数退避重连；
//! 3. 进程内零 IPC 调用 `nexus_executor`（双车道 16+16 信号量隔离 + 断线/取消原子传播）；
//! 4. 通过独立 HTTP 流式管道（`POST | GET /node/stream/:ticket`）完成大文件与媒体流零内存积压传输。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use nexus_executor::wire::{
    HubToNodeFrame, KnockPollRequest, KnockPollResponse, KnockStartRequest, KnockStartResponse,
    NodeToHubFrame, PairRedeemRequest, PairRedeemResponse, StreamDirection, decode_pair_code,
    hub_http_to_ws_url,
};
use nexus_executor::{
    CompiledPathPolicy, PathGrant, commit_verified_write_stream, handle_value_with_policy,
    init_output_dir, is_control_value, open_verified_file_for_stream,
    prepare_verified_write_for_stream,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

pub mod cli;
pub mod install;
pub use cli::run_node_cli;

const LANE_CONCURRENCY: usize = 16;
const STREAM_CHUNK_SIZE: usize = 64 * 1024;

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

fn ensure_node_local_shell_spec(payload: &mut Value) {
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

fn build_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("初始化 HTTP 客户端失败: {e}"))
}

fn build_stream_http_client() -> Result<reqwest::Client, String> {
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

/// 局域网免配对码敲门接入：发起敲门后轮询等待用户在主控 WebUI 点击「允许接入」。
pub async fn knock_and_wait(
    hub_base_url: &str,
    requested_label: Option<&str>,
    max_wait: Duration,
) -> Result<NodeCredentials, String> {
    let hub_url = hub_base_url.trim().trim_end_matches('/').to_string();
    let client = build_http_client()?;
    let start_req = KnockStartRequest {
        hostname: detect_hostname(),
        os: detect_os_label().to_string(),
        arch: std::env::consts::ARCH.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        shell: detect_default_shell_label().to_string(),
        requested_label: requested_label.map(str::trim).filter(|s| !s.is_empty()).map(String::from),
    };

    let start_resp = client
        .post(format!("{hub_url}/node/knock"))
        .json(&start_req)
        .send()
        .await
        .map_err(|e| format!("发起局域网敲门失败 ({hub_url}): {e}"))?;

    if !start_resp.status().is_success() {
        let status = start_resp.status();
        let text = start_resp.text().await.unwrap_or_default();
        return Err(format!("敲门请求被拒绝 (HTTP {status}): {text}"));
    }

    let started: KnockStartResponse = start_resp
        .json()
        .await
        .map_err(|e| format!("解析敲门回执失败: {e}"))?;

    let deadline = tokio::time::Instant::now() + max_wait;
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err("等待主控面板放行超时，请重新发起敲门".to_string());
        }
        tokio::time::sleep(Duration::from_millis(1200)).await;

        let poll_resp = client
            .post(format!("{hub_url}/node/knock/poll"))
            .json(&KnockPollRequest {
                knock_id: started.knock_id.clone(),
                poll_secret: started.poll_secret.clone(),
            })
            .send()
            .await
            .map_err(|e| format!("轮询敲门状态失败: {e}"))?;

        if !poll_resp.status().is_success() {
            let status = poll_resp.status();
            let text = poll_resp.text().await.unwrap_or_default();
            return Err(format!("敲门状态查询失败 (HTTP {status}): {text}"));
        }

        let polled: KnockPollResponse = poll_resp
            .json()
            .await
            .map_err(|e| format!("解析敲门轮询响应失败: {e}"))?;

        match polled.status.as_str() {
            "pending" => continue,
            "approved" => {
                let node_id = polled.node_id.ok_or("敲门放行响应缺少 nodeId")?;
                let node_token = polled.node_token.ok_or("敲门放行响应缺少 nodeToken")?;
                let label = polled.label.unwrap_or_else(|| node_id.clone());
                let final_hub = polled.hub_url.unwrap_or_else(|| hub_url.clone());
                let ws_url = match polled.ws_url {
                    Some(w) if !w.trim().is_empty() => w,
                    _ => hub_http_to_ws_url(&final_hub)?,
                };
                return Ok(NodeCredentials {
                    node_id,
                    label,
                    node_token,
                    hub_url: final_hub,
                    ws_url,
                    local_grants: None,
                });
            }
            "rejected" => return Err("主控已拒绝本次敲门接入请求".to_string()),
            "expired" => return Err("敲门请求已过期，请重试".to_string()),
            other => return Err(format!("未知的敲门状态: {other}")),
        }
    }
}

pub struct NodeAgentOptions {
    pub credentials: NodeCredentials,
    pub output_dir: Option<PathBuf>,
}

struct NodeRuntimeState {
    local_hard_policy: Option<CompiledPathPolicy>,
    synced_policy: RwLock<CompiledPathPolicy>,
    control_sem: Arc<Semaphore>,
    ordinary_sem: Arc<Semaphore>,
    stream_sem: Arc<Semaphore>,
    active_execs: Arc<AtomicUsize>,
    http_client: reqwest::Client,
    creds: NodeCredentials,
}

impl NodeRuntimeState {
    fn effective_policy(&self, allow_bypass_synced: bool) -> Option<CompiledPathPolicy> {
        if let Some(ref hard) = self.local_hard_policy {
            return Some(hard.clone());
        }
        if allow_bypass_synced {
            return None;
        }
        let guard = self
            .synced_policy
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if guard.is_restricted() {
            Some(guard.clone())
        } else {
            None
        }
    }

    fn update_synced_policy(&self, restricted: bool, grants: &[PathGrant]) {
        let mut guard = self
            .synced_policy
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *guard = if restricted {
            CompiledPathPolicy::restricted(grants)
        } else {
            CompiledPathPolicy::unrestricted()
        };
    }
}

/// 启动长驻客户端节点主循环（自动重连，直至 `shutdown` 收到 `true`）。
pub async fn run_node_agent(
    options: NodeAgentOptions,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(), String> {
    init_output_dir(options.output_dir);

    let local_hard_policy = options
        .credentials
        .local_grants
        .as_ref()
        .map(|g| CompiledPathPolicy::restricted(g));

    let state = Arc::new(NodeRuntimeState {
        local_hard_policy,
        synced_policy: RwLock::new(CompiledPathPolicy::unrestricted()),
        control_sem: Arc::new(Semaphore::new(LANE_CONCURRENCY)),
        ordinary_sem: Arc::new(Semaphore::new(LANE_CONCURRENCY)),
        stream_sem: Arc::new(Semaphore::new(LANE_CONCURRENCY)),
        active_execs: Arc::new(AtomicUsize::new(0)),
        http_client: build_stream_http_client()?,
        creds: options.credentials,
    });

    let mut backoff_ms = 1_000u64;
    loop {
        if *shutdown.borrow() {
            nexus_executor::kill_all_running_jobs();
            return Ok(());
        }

        let connected_healthy = run_single_ws_session(Arc::clone(&state), &mut shutdown).await;
        if *shutdown.borrow() {
            nexus_executor::kill_all_running_jobs();
            return Ok(());
        }

        if connected_healthy {
            backoff_ms = 1_000;
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    nexus_executor::kill_all_running_jobs();
                    return Ok(());
                }
            }
        }
        backoff_ms = (backoff_ms * 2).min(15_000);
    }
}

async fn run_single_ws_session(
    state: Arc<NodeRuntimeState>,
    shutdown: &mut watch::Receiver<bool>,
) -> bool {
    let mut request = match state.creds.ws_url.as_str().into_client_request() {
        Ok(r) => r,
        Err(_) => return false,
    };
    if let Ok(val) = http::HeaderValue::from_str(&format!("Bearer {}", state.creds.node_token)) {
        request.headers_mut().insert(http::header::AUTHORIZATION, val);
    }

    let connect_res = tokio::time::timeout(
        Duration::from_secs(12),
        tokio_tungstenite::connect_async(request),
    )
    .await;

    let Ok(Ok((ws_stream, _))) = connect_res else {
        return false;
    };

    let (mut ws_sink, mut ws_source) = ws_stream.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<NodeToHubFrame>();

    let hello = NodeToHubFrame::Hello {
        node_id: state.creds.node_id.clone(),
        hostname: detect_hostname(),
        os: detect_os_label().to_string(),
        arch: std::env::consts::ARCH.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        shell: detect_default_shell_label().to_string(),
        active_jobs: state.active_execs.load(Ordering::Relaxed),
    };
    let _ = out_tx.send(hello);

    let inflight_cancels: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let mut received_ack = false;

    let writer_handle = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            let Ok(text) = serde_json::to_string(&frame) else {
                continue;
            };
            if ws_sink.send(Message::Text(text)).await.is_err() {
                break;
            }
        }
        let _ = ws_sink.close().await;
    });

    loop {
        let idle_limit = if received_ack {
            Duration::from_secs(45)
        } else {
            Duration::from_secs(15)
        };
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
            timed_msg = tokio::time::timeout(idle_limit, ws_source.next()) => {
                let Ok(Some(Ok(msg))) = timed_msg else {
                    break;
                };
                match msg {
                    Message::Text(text) => {
                        let Ok(frame) = serde_json::from_str::<HubToNodeFrame>(&text) else {
                            continue;
                        };
                        match frame {
                            HubToNodeFrame::HelloAck { restricted, grants, .. } => {
                                received_ack = true;
                                state.update_synced_policy(restricted, &grants);
                            }
                            HubToNodeFrame::GrantsSync { restricted, grants } => {
                                state.update_synced_policy(restricted, &grants);
                            }
                            HubToNodeFrame::Ping { ts } => {
                                let _ = out_tx.send(NodeToHubFrame::Pong {
                                    ts,
                                    active_jobs: state.active_execs.load(Ordering::Relaxed),
                                });
                            }
                            HubToNodeFrame::Cancel { req_id } => {
                                if let Ok(map) = inflight_cancels.lock()
                                    && let Some(flag) = map.get(&req_id)
                                {
                                    flag.store(true, Ordering::Release);
                                }
                            }
                            HubToNodeFrame::FsBrowse { req_id, path, bypass_grants } => {
                                let st = Arc::clone(&state);
                                let tx = out_tx.clone();
                                tokio::spawn(async move {
                                    let Ok(permit) = Arc::clone(&st.control_sem).acquire_owned().await else {
                                        return;
                                    };
                                    let pol = st.effective_policy(bypass_grants);
                                    let payload = json!({
                                        "id": req_id,
                                        "op": "list_dir",
                                        "path": path
                                    });
                                    let response = tokio::task::spawn_blocking(move || {
                                        let _permit = permit;
                                        handle_value_with_policy(
                                            payload,
                                            &AtomicBool::new(false),
                                            pol.as_ref(),
                                        )
                                    })
                                    .await
                                    .unwrap_or_else(|e| json!({ "id": req_id, "ok": false, "error": format!("线程异常: {e}") }));
                                    let _ = tx.send(NodeToHubFrame::FsBrowseRes { req_id, response });
                                });
                            }
                            HubToNodeFrame::Exec { req_id, mut payload } => {
                                let st = Arc::clone(&state);
                                let tx = out_tx.clone();
                                let cancels = Arc::clone(&inflight_cancels);
                                let cancel_flag = Arc::new(AtomicBool::new(false));
                                if let Ok(mut map) = cancels.lock() {
                                    map.insert(req_id, Arc::clone(&cancel_flag));
                                }
                                if let Some(obj) = payload.as_object_mut() {
                                    obj.insert("id".to_string(), json!(req_id));
                                }
                                ensure_node_local_shell_spec(&mut payload);
                                let is_ctrl = is_control_value(&payload);
                                tokio::spawn(async move {
                                    let sem = if is_ctrl {
                                        Arc::clone(&st.control_sem)
                                    } else {
                                        Arc::clone(&st.ordinary_sem)
                                    };
                                    let Ok(permit) = sem.acquire_owned().await else {
                                        return;
                                    };
                                    if cancel_flag.load(Ordering::Acquire) {
                                        if let Ok(mut map) = cancels.lock() {
                                            map.remove(&req_id);
                                        }
                                        let _ = tx.send(NodeToHubFrame::ExecRes {
                                            req_id,
                                            response: json!({ "id": req_id, "ok": false, "error": "请求在排队期间已取消" }),
                                        });
                                        return;
                                    }
                                    st.active_execs.fetch_add(1, Ordering::Relaxed);
                                    let pol = st.effective_policy(false);
                                    let cf = Arc::clone(&cancel_flag);
                                    let response = tokio::task::spawn_blocking(move || {
                                        let _permit = permit;
                                        if cf.load(Ordering::Acquire) {
                                            return json!({ "id": req_id, "ok": false, "error": "请求已取消" });
                                        }
                                        handle_value_with_policy(payload, &cf, pol.as_ref())
                                    })
                                    .await
                                    .unwrap_or_else(|e| json!({ "id": req_id, "ok": false, "error": format!("执行线程崩溃: {e}") }));
                                    st.active_execs.fetch_sub(1, Ordering::Relaxed);
                                    if let Ok(mut map) = cancels.lock() {
                                        map.remove(&req_id);
                                    }
                                    let _ = tx.send(NodeToHubFrame::ExecRes { req_id, response });
                                });
                            }
                            HubToNodeFrame::StreamOpen {
                                ticket,
                                direction,
                                root,
                                path,
                                overwrite,
                                max_bytes,
                            } => {
                                let st = Arc::clone(&state);
                                let tx = out_tx.clone();
                                tokio::spawn(async move {
                                    let Ok(_permit) = st.stream_sem.acquire().await else {
                                        return;
                                    };
                                    handle_stream_open(
                                        Arc::clone(&st),
                                        tx,
                                        ticket,
                                        direction,
                                        root,
                                        path,
                                        overwrite,
                                        max_bytes,
                                    )
                                    .await;
                                });
                            }
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        }
    }

    // 连接断开时立即触发全部在途请求的取消标记，避免孤儿阻塞命令挂死
    if let Ok(mut map) = inflight_cancels.lock() {
        for flag in map.values() {
            flag.store(true, Ordering::Release);
        }
        map.clear();
    }
    drop(out_tx);
    let _ = writer_handle.await;
    received_ack
}

#[allow(clippy::too_many_arguments)]
async fn handle_stream_open(
    state: Arc<NodeRuntimeState>,
    tx: mpsc::UnboundedSender<NodeToHubFrame>,
    ticket: String,
    direction: StreamDirection,
    root: String,
    path: String,
    overwrite: bool,
    max_bytes: Option<u64>,
) {
    let pol = state.effective_policy(false);
    let stream_url = format!(
        "{}/node/stream/{}",
        state.creds.hub_url.trim_end_matches('/'),
        ticket
    );

    match direction {
        StreamDirection::Upload => {
            let verified = tokio::task::spawn_blocking(move || {
                open_verified_file_for_stream(&root, &path, pol.as_ref())
            })
            .await;

            let opened = match verified {
                Ok(Ok(v)) => v,
                Ok(Err(err)) => {
                    let _ = tx.send(NodeToHubFrame::StreamReady {
                        ticket,
                        ok: false,
                        bytes: None,
                        mime_type: None,
                        error: Some(err),
                    });
                    return;
                }
                Err(e) => {
                    let _ = tx.send(NodeToHubFrame::StreamReady {
                        ticket,
                        ok: false,
                        bytes: None,
                        mime_type: None,
                        error: Some(format!("打开文件任务失败: {e}")),
                    });
                    return;
                }
            };

            if let Some(cap) = max_bytes
                && opened.bytes > cap
            {
                let _ = tx.send(NodeToHubFrame::StreamReady {
                    ticket,
                    ok: false,
                    bytes: Some(opened.bytes),
                    mime_type: opened.sniffed_mime.map(String::from),
                    error: Some(format!(
                        "文件体积 ({}) 超过流传输上限 ({cap} 字节)",
                        opened.bytes
                    )),
                });
                return;
            }

            let expected_len = opened.bytes;
            let _ = tx.send(NodeToHubFrame::StreamReady {
                ticket: ticket.clone(),
                ok: true,
                bytes: Some(expected_len),
                mime_type: opened.sniffed_mime.map(String::from),
                error: None,
            });

            let mut async_file = tokio::fs::File::from_std(opened.file);
            let (chunk_tx, chunk_rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);
            let hash_handle = tokio::spawn(async move {
                let mut hasher = Sha256::new();
                let mut sent: u64 = 0;
                let mut buf = vec![0u8; STREAM_CHUNK_SIZE];
                loop {
                    match async_file.read(&mut buf).await {
                        Ok(0) => break,
                        Ok(n) => {
                            hasher.update(&buf[..n]);
                            sent += n as u64;
                            if chunk_tx
                                .send(Ok(Bytes::copy_from_slice(&buf[..n])))
                                .await
                                .is_err()
                            {
                                return Err("主控提前关闭了接收流".to_string());
                            }
                        }
                        Err(e) => {
                            let err_msg = format!("读取源文件流失败: {e}");
                            let _ = chunk_tx.send(Err(e)).await;
                            return Err(err_msg);
                        }
                    }
                }
                Ok((sent, format!("{:x}", hasher.finalize())))
            });

            let body_stream = futures_util::stream::unfold(chunk_rx, |mut rx| async move {
                rx.recv().await.map(|item| (item, rx))
            });

            let post_res = state
                .http_client
                .post(&stream_url)
                .bearer_auth(&state.creds.node_token)
                .header(http::header::CONTENT_LENGTH, expected_len)
                .body(reqwest::Body::wrap_stream(body_stream))
                .send()
                .await;

            match (post_res, hash_handle.await) {
                (Ok(resp), hash_res) => {
                    if !resp.status().is_success() {
                        let status = resp.status();
                        let err_text = resp.text().await.unwrap_or_default();
                        let _ = tx.send(NodeToHubFrame::StreamDone {
                            ticket,
                            ok: false,
                            bytes: 0,
                            sha256: None,
                            created: None,
                            error: Some(format!("流式上传失败 (HTTP {status}): {err_text}")),
                        });
                    } else {
                        match hash_res {
                            Ok(Ok((bytes, sha256))) => {
                                let _ = tx.send(NodeToHubFrame::StreamDone {
                                    ticket,
                                    ok: true,
                                    bytes,
                                    sha256: Some(sha256),
                                    created: None,
                                    error: None,
                                });
                            }
                            Ok(Err(err)) => {
                                let _ = tx.send(NodeToHubFrame::StreamDone {
                                    ticket,
                                    ok: false,
                                    bytes: 0,
                                    sha256: None,
                                    created: None,
                                    error: Some(err),
                                });
                            }
                            Err(e) => {
                                let _ = tx.send(NodeToHubFrame::StreamDone {
                                    ticket,
                                    ok: false,
                                    bytes: 0,
                                    sha256: None,
                                    created: None,
                                    error: Some(format!("流式读取任务崩溃: {e}")),
                                });
                            }
                        }
                    }
                }
                (Err(e), _) => {
                    let _ = tx.send(NodeToHubFrame::StreamDone {
                        ticket,
                        ok: false,
                        bytes: 0,
                        sha256: None,
                        created: None,
                        error: Some(format!("流式上传网络错误: {e}")),
                    });
                }
            }
        }
        StreamDirection::Download => {
            let prepared = tokio::task::spawn_blocking(move || {
                prepare_verified_write_for_stream(&root, &path, overwrite, pol.as_ref())
            })
            .await;

            let target = match prepared {
                Ok(Ok(t)) => t,
                Ok(Err(err)) => {
                    let _ = tx.send(NodeToHubFrame::StreamReady {
                        ticket: ticket.clone(),
                        ok: false,
                        bytes: None,
                        mime_type: None,
                        error: Some(err.clone()),
                    });
                    let _ = tx.send(NodeToHubFrame::StreamDone {
                        ticket,
                        ok: false,
                        bytes: 0,
                        sha256: None,
                        created: None,
                        error: Some(err),
                    });
                    return;
                }
                Err(e) => {
                    let err = format!("准备写入路径失败: {e}");
                    let _ = tx.send(NodeToHubFrame::StreamReady {
                        ticket: ticket.clone(),
                        ok: false,
                        bytes: None,
                        mime_type: None,
                        error: Some(err.clone()),
                    });
                    let _ = tx.send(NodeToHubFrame::StreamDone {
                        ticket,
                        ok: false,
                        bytes: 0,
                        sha256: None,
                        created: None,
                        error: Some(err),
                    });
                    return;
                }
            };

            let _ = tx.send(NodeToHubFrame::StreamReady {
                ticket: ticket.clone(),
                ok: true,
                bytes: None,
                mime_type: None,
                error: None,
            });

            let get_res = state
                .http_client
                .get(&stream_url)
                .bearer_auth(&state.creds.node_token)
                .send()
                .await;

            let resp = match get_res {
                Ok(r) if r.status().is_success() => r,
                Ok(r) => {
                    let status = r.status();
                    let body = r.text().await.unwrap_or_default();
                    let _ = tx.send(NodeToHubFrame::StreamDone {
                        ticket,
                        ok: false,
                        bytes: 0,
                        sha256: None,
                        created: None,
                        error: Some(format!("拉取下行流失败 (HTTP {status}): {body}")),
                    });
                    return;
                }
                Err(e) => {
                    let _ = tx.send(NodeToHubFrame::StreamDone {
                        ticket,
                        ok: false,
                        bytes: 0,
                        sha256: None,
                        created: None,
                        error: Some(format!("拉取下行流网络错误: {e}")),
                    });
                    return;
                }
            };

            struct TempPartCleanup {
                path: PathBuf,
                committed: bool,
            }
            impl Drop for TempPartCleanup {
                fn drop(&mut self) {
                    if !self.committed {
                        let _ = fs::remove_file(&self.path);
                    }
                }
            }

            let expected_content_len = resp.content_length();
            let mut part_guard = TempPartCleanup {
                path: target.part_path.clone(),
                committed: false,
            };

            let mut part_file = match tokio::fs::File::create(&target.part_path).await {
                Ok(f) => f,
                Err(e) => {
                    let _ = tx.send(NodeToHubFrame::StreamDone {
                        ticket,
                        ok: false,
                        bytes: 0,
                        sha256: None,
                        created: None,
                        error: Some(format!("创建本地临时文件失败: {e}")),
                    });
                    return;
                }
            };

            let mut stream = resp.bytes_stream();
            let mut hasher = Sha256::new();
            let mut written: u64 = 0;

            while let Some(chunk_res) = stream.next().await {
                match chunk_res {
                    Ok(chunk) => {
                        if let Some(cap) = max_bytes
                            && written.saturating_add(chunk.len() as u64) > cap
                        {
                            drop(part_file);
                            let _ = tx.send(NodeToHubFrame::StreamDone {
                                ticket,
                                ok: false,
                                bytes: written,
                                sha256: None,
                                created: None,
                                error: Some(format!("下行数据超出体积上限 ({cap} 字节)")),
                            });
                            return;
                        }
                        if let Err(e) = part_file.write_all(&chunk).await {
                            drop(part_file);
                            let _ = tx.send(NodeToHubFrame::StreamDone {
                                ticket,
                                ok: false,
                                bytes: written,
                                sha256: None,
                                created: None,
                                error: Some(format!("写入本地临时文件失败: {e}")),
                            });
                            return;
                        }
                        hasher.update(&chunk);
                        written += chunk.len() as u64;
                    }
                    Err(e) => {
                        drop(part_file);
                        let _ = tx.send(NodeToHubFrame::StreamDone {
                            ticket,
                            ok: false,
                            bytes: written,
                            sha256: None,
                            created: None,
                            error: Some(format!("下行网络流中断: {e}")),
                        });
                        return;
                    }
                }
            }

            if let Some(exp_len) = expected_content_len
                && written != exp_len
            {
                drop(part_file);
                let _ = tx.send(NodeToHubFrame::StreamDone {
                    ticket,
                    ok: false,
                    bytes: written,
                    sha256: None,
                    created: None,
                    error: Some(format!(
                        "下行字节数不完整（期望 {exp_len} 字节，实收 {written} 字节）"
                    )),
                });
                return;
            }

            if let Err(e) = part_file.flush().await {
                drop(part_file);
                let _ = tx.send(NodeToHubFrame::StreamDone {
                    ticket,
                    ok: false,
                    bytes: written,
                    sha256: None,
                    created: None,
                    error: Some(format!("刷新临时文件失败: {e}")),
                });
                return;
            }
            drop(part_file);

            let commit_res =
                tokio::task::spawn_blocking(move || commit_verified_write_stream(&target)).await;

            match commit_res {
                Ok(Ok(created)) => {
                    part_guard.committed = true;
                    let _ = tx.send(NodeToHubFrame::StreamDone {
                        ticket,
                        ok: true,
                        bytes: written,
                        sha256: Some(format!("{:x}", hasher.finalize())),
                        created: Some(created),
                        error: None,
                    });
                }
                Ok(Err(err)) => {
                    let _ = tx.send(NodeToHubFrame::StreamDone {
                        ticket,
                        ok: false,
                        bytes: written,
                        sha256: None,
                        created: None,
                        error: Some(err),
                    });
                }
                Err(e) => {
                    let _ = tx.send(NodeToHubFrame::StreamDone {
                        ticket,
                        ok: false,
                        bytes: written,
                        sha256: None,
                        created: None,
                        error: Some(format!("提交目标文件崩溃: {e}")),
                    });
                }
            }
        }
    }
}
