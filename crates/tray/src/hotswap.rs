//! 托盘内受控热切换与 10 秒 /health 失败自动回滚。
//!
//! 托盘宿主在 127.0.0.1:0 监听极薄的本地控制入口，并把端口与随机 token 写入
//! 运行目录的 `.tray-control.json`（退出时清理）。支持：
//! - POST /hotswap：校验新产物存在后立即返回 202，延迟 1–2 秒停旧核（保隧道）、
//!   备份 `.prev`、替换并拉起新版、10 秒内探测 /health 200；失败自动还原 `.prev`。
//! - POST /quit：受控优雅退出托盘（供外部切换器更新托盘自身时保隧道退出）。

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::http_client;
use crate::platform;
use crate::server_proc::{ManagedServer, ServerLaunchSpec};

pub const CONTROL_FILE_NAME: &str = ".tray-control.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlEndpointInfo {
    pub port: u16,
    pub pid: u32,
    pub token: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HotswapRequest {
    server_path: String,
    #[serde(default)]
    executor_path: Option<String>,
    #[serde(default)]
    delay_ms: Option<u64>,
    #[serde(default)]
    health_timeout_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuitRequest {
    #[serde(default = "default_true")]
    include_tunnel: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpawnWorkerRequest {
    program: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
}

fn default_true() -> bool {
    true
}

/// 使用操作系统 CSPRNG（`getrandom`）生成指定字节长度的小写十六进制随机令牌。
pub fn generate_random_hex(byte_len: usize) -> io::Result<String> {
    use std::fmt::Write as _;

    let mut bytes = vec![0u8; byte_len];
    getrandom::getrandom(&mut bytes)
        .map_err(|err| io::Error::other(format!("生成随机令牌失败: {err}")))?;
    let mut out = String::with_capacity(byte_len * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

fn generate_token() -> io::Result<String> {
    generate_random_hex(32)
}

/// Windows Job Object 封装（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`），
/// 供受管子进程在主动停止或宿主退出时由内核级联树杀整个子进程树。
#[cfg(windows)]
pub struct KillOnCloseJob(std::os::windows::io::OwnedHandle);

#[cfg(windows)]
impl KillOnCloseJob {
    pub fn create() -> Option<Self> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };

        // SAFETY: 匿名 Job Object 与默认安全属性
        let raw: HANDLE = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            return None;
        }
        // SAFETY: 句柄已校验非空且有效
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: handle 与 info 均有效
        let ok = unsafe {
            SetInformationJobObject(
                handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return None;
        }
        Some(Self(handle))
    }

    pub fn assign(&self, child: &std::process::Child) -> bool {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        // SAFETY: job 与 child 句柄均有效
        unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), child.as_raw_handle()) != 0 }
    }

    pub fn terminate(&self) -> bool {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        // SAFETY: job 句柄有效
        unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) != 0 }
    }
}

/// Unix 下向受管独立进程组发送 SIGTERM，宽限期内未整组退出则升级为 SIGKILL 树杀。
#[cfg(unix)]
pub fn terminate_unix_process_group(child: &mut std::process::Child, grace_period: Duration) {
    if !matches!(child.try_wait(), Ok(None)) {
        return;
    }
    if let Ok(pgid) = i32::try_from(child.id())
        && pgid > 0
    {
        // SAFETY: child 尚未被 wait 回收，pgid 仍归属本进程组，向整组发送 SIGTERM
        unsafe {
            let _ = libc::killpg(pgid, libc::SIGTERM);
        }
        let deadline = Instant::now() + grace_period;
        let mut direct_exited = false;
        while Instant::now() < deadline {
            if !direct_exited {
                direct_exited = !matches!(child.try_wait(), Ok(None));
            }
            let group_gone = unsafe { libc::killpg(pgid, 0) != 0 }
                && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
            if direct_exited && group_gone {
                return;
            }
            thread::sleep(Duration::from_millis(15));
        }
        // SAFETY: 宽限期超时，升级 SIGKILL 清理整组子进程树
        unsafe {
            let _ = libc::killpg(pgid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn validate_hotswap_binary_path(raw: &str, field: &str) -> Result<PathBuf, String> {
    if raw.trim().is_empty() || raw.contains(['\0', '\r', '\n']) {
        return Err(format!("{field} is invalid"));
    }
    let path = PathBuf::from(raw);
    let meta = fs::symlink_metadata(&path).map_err(|_| format!("{field} not found"))?;
    if meta.file_type().is_symlink() {
        return Err(format!("{field} symlink not allowed"));
    }
    if !meta.file_type().is_file() {
        return Err(format!("{field} must be a regular file"));
    }
    Ok(path)
}

fn validate_spawn_worker_program(raw: &str) -> Result<PathBuf, String> {
    if raw.trim().is_empty() || raw.contains(['\0', '\r', '\n']) {
        return Err("program is invalid".to_string());
    }
    let path = PathBuf::from(raw);
    let meta = fs::metadata(&path).map_err(|_| "program not found".to_string())?;
    if !meta.is_file() {
        return Err("program must be a file".to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err("program is not executable".to_string());
        }
    }
    #[cfg(windows)]
    {
        let ext_ok = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("com"));
        if !ext_ok {
            return Err("program must be an executable binary".to_string());
        }
    }
    Ok(path)
}

fn validate_spawn_worker_args(args: &[String]) -> Result<(), String> {
    if args.len() > 64 {
        return Err("too many worker args".to_string());
    }
    if args.iter().any(|arg| arg.contains('\0')) {
        return Err("worker args contain NUL byte".to_string());
    }
    Ok(())
}

fn validate_spawn_worker_cwd(cwd: Option<&str>) -> Result<Option<PathBuf>, String> {
    let Some(raw) = cwd else {
        return Ok(None);
    };
    if raw.contains(['\0', '\r', '\n']) {
        return Err("cwd is invalid".to_string());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let cwd_path = PathBuf::from(trimmed);
    if !cwd_path.is_dir() {
        return Err("cwd not found".to_string());
    }
    Ok(Some(cwd_path))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn append_log(log_path: &Path, line: &str) {
    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = writeln!(file, "[{ts}] {line}");
    }
}

#[derive(Serialize)]
struct LastHotswapRecord<'a> {
    status: &'a str,
    mode: &'a str,
    at: String,
    detail: &'a str,
}

fn format_utc_iso8601(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs_of_day = unix_secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    // Howard Hinnant civil_from_days: 1970-01-01 -> (1970, 1, 1)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if month <= 2 { 1 } else { 0 };

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn write_last_hotswap(log_path: &Path, status: &str, detail: &str) {
    let Some(parent) = log_path.parent() else {
        return;
    };
    let _ = fs::create_dir_all(parent);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let record = LastHotswapRecord {
        status,
        mode: "in-place",
        at: format_utc_iso8601(ts),
        detail,
    };
    if let Ok(json) = serde_json::to_string_pretty(&record) {
        let _ = fs::write(parent.join("last-hotswap.json"), json);
    }
}

fn backup_file(target: &Path) -> io::Result<Option<PathBuf>> {
    if !target.exists() {
        return Ok(None);
    }
    let mut prev = target.as_os_str().to_os_string();
    prev.push(".prev");
    let prev_path = PathBuf::from(prev);
    fs::copy(target, &prev_path)?;
    Ok(Some(prev_path))
}

fn restore_file(prev: &Path, target: &Path) -> io::Result<()> {
    if prev.exists() {
        platform::replace_binary_with_retry(prev, target)?;
    }
    Ok(())
}

/// 跨平台替换目标文件：Windows 下走有界重试 fs::copy；Unix/macOS 走同目录临时文件 -> chmod 0o755 -> rename 生成新 inode。
fn copy_with_retry(src: &Path, dst: &Path) -> io::Result<()> {
    platform::replace_binary_with_retry(src, dst)
}

fn wait_for_health(child: &mut ManagedServer, mcp_port: u16, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !child.is_running() {
            return Err("新协议层进程提前退出，未通过 /health 校验".to_string());
        }
        if let Ok(resp) = http_client::get(mcp_port, "/health", Duration::from_millis(500))
            && resp.status == 200
        {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(150));
    }
    Err(format!(
        "新协议层在 {}ms 内未通过 127.0.0.1:{mcp_port}/health 校验",
        timeout.as_millis()
    ))
}

/// 托盘内热切换的输入计划（将二进制目录、超时与日志位置收拢为单一参数对象）。
pub struct HotswapPlan<'a> {
    pub bin_dir: &'a Path,
    pub new_server_src: &'a Path,
    pub new_executor_src: Option<&'a Path>,
    pub shutdown_timeout: Duration,
    pub health_timeout: Duration,
    pub log_path: &'a Path,
}

/// 执行托盘内热切换（停旧核保隧道 -> 备份 .prev -> 替换 -> 拉新 -> /health 校验 -> 失败回滚）。
pub fn perform_hotswap(
    server_slot: &Arc<Mutex<Option<ManagedServer>>>,
    spec: &ServerLaunchSpec,
    plan: &HotswapPlan<'_>,
) -> Result<(), String> {
    let HotswapPlan {
        bin_dir,
        new_server_src,
        new_executor_src,
        shutdown_timeout,
        health_timeout,
        log_path,
    } = *plan;

    append_log(
        log_path,
        &format!(
            "hotswap.start server={} executor={}",
            new_server_src.display(),
            new_executor_src
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "-".to_string())
        ),
    );

    // 决定被替换的目标路径：优先替换为 spec.args 中的首个脚本（测试 stub 模式），否则替换 spec.program
    let target_server = if spec
        .program
        .file_stem()
        .and_then(|n| n.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("node"))
        && !spec.args.is_empty()
    {
        PathBuf::from(&spec.args[0])
    } else {
        spec.program.clone()
    };
    let target_executor = bin_dir.join(platform::bin_name("nexus-executor"));

    let mut guard = server_slot
        .lock()
        .map_err(|_| "获取协议层进程锁失败".to_string())?;

    // 1) 优雅停止旧协议层，保持隧道不断 (include_tunnel = false)
    if let Some(mut old) = guard.take() {
        let graceful = old.shutdown(false, shutdown_timeout);
        append_log(
            log_path,
            &format!("hotswap.old_stopped graceful={graceful} include_tunnel=false"),
        );
    }

    // 2) 备份旧文件为 .prev（绝不触碰 config.json 与 oauth-store.json）
    let restore_and_record = |guard: &mut Option<ManagedServer>,
                              prev_server: &Option<PathBuf>,
                              prev_executor: &Option<PathBuf>,
                              reason: &str| {
        if let Some(p) = prev_server {
            let _ = restore_file(p, &target_server);
        }
        if let Some(p) = prev_executor {
            let _ = restore_file(p, &target_executor);
        }
        match ManagedServer::spawn(spec) {
            Ok(mut restored) => {
                let recover_timeout = health_timeout.max(Duration::from_secs(10));
                let recovered = wait_for_health(&mut restored, spec.mcp_port, recover_timeout);
                append_log(
                    log_path,
                    &format!(
                        "hotswap.rollback_done pid={} recovered={}",
                        restored.pid(),
                        recovered.is_ok()
                    ),
                );
                write_last_hotswap(
                    log_path,
                    if recovered.is_ok() { "rolled_back" } else { "failed" },
                    reason,
                );
                *guard = Some(restored);
            }
            Err(err) => {
                append_log(log_path, &format!("hotswap.rollback_spawn_failed err={err}"));
                write_last_hotswap(log_path, "failed", &format!("{reason}; 回滚启动失败: {err}"));
            }
        }
    };

    let prev_server = match backup_file(&target_server) {
        Ok(p) => p,
        Err(e) => {
            let reason = format!("备份旧协议层失败: {e}");
            restore_and_record(&mut guard, &None, &None, &reason);
            return Err(reason);
        }
    };
    let prev_executor = if new_executor_src.is_some() {
        match backup_file(&target_executor) {
            Ok(p) => p,
            Err(e) => {
                let reason = format!("备份旧执行器失败: {e}");
                restore_and_record(&mut guard, &prev_server, &None, &reason);
                return Err(reason);
            }
        }
    } else {
        None
    };

    // 3) 写入新产物
    let replace_result: io::Result<()> = copy_with_retry(new_server_src, &target_server).and_then(
        |()| match new_executor_src {
            Some(exec_src) => copy_with_retry(exec_src, &target_executor),
            None => Ok(()),
        },
    );

    if let Err(err) = replace_result {
        append_log(log_path, &format!("hotswap.copy_failed err={err}，开始回滚"));
        let reason = format!("替换产物失败并已回滚: {err}");
        restore_and_record(&mut guard, &prev_server, &prev_executor, &reason);
        return Err(reason);
    }

    // 4) 拉起新协议层并执行 10 秒 /health 校验
    let mut new_child = match ManagedServer::spawn(spec) {
        Ok(c) => c,
        Err(err) => {
            let reason = format!("拉起新协议层失败: {err}");
            append_log(log_path, &format!("hotswap.spawn_failed {reason}，开始回滚"));
            restore_and_record(&mut guard, &prev_server, &prev_executor, &reason);
            return Err(reason);
        }
    };

    match wait_for_health(&mut new_child, spec.mcp_port, health_timeout) {
        Ok(()) => {
            let detail = format!("pid={} port={}", new_child.pid(), spec.mcp_port);
            append_log(log_path, &format!("hotswap.success {detail}"));
            write_last_hotswap(log_path, "ok", &detail);
            *guard = Some(new_child);
            Ok(())
        }
        Err(reason) => {
            append_log(
                log_path,
                &format!("hotswap.health_failed reason={reason}，开始自动回滚"),
            );
            let _ = new_child.shutdown(false, Duration::from_secs(2));
            restore_and_record(&mut guard, &prev_server, &prev_executor, &reason);
            Err(reason)
        }
    }
}

pub struct ControlServerHandle {
    stop: Arc<AtomicBool>,
    control_file: PathBuf,
    pub info: ControlEndpointInfo,
}

impl Drop for ControlServerHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = fs::remove_file(&self.control_file);
    }
}

fn write_http(mut stream: TcpStream, status: u16, reason: &str, body: &str) {
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
    let _ = stream.shutdown(std::net::Shutdown::Write);
}

fn parse_request(stream: &mut TcpStream) -> Option<(String, String, Option<String>, String)> {
    // Windows Winsock2 下 accept() 会继承监听套接字的非阻塞属性（listener.set_nonblocking(true)），
    // 必须显式切回阻塞模式，否则 set_read_timeout 不生效且客户端稍慢或分包时立刻 WouldBlock 断连并触发 ECONNRESET。
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut header_end = None;
    let mut content_len = 0usize;

    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if header_end.is_none()
                    && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    header_end = Some(pos + 4);
                    let head = String::from_utf8_lossy(&buf[..pos]);
                    for line in head.lines().skip(1) {
                        if let Some((k, v)) = line.split_once(':')
                            && k.trim().eq_ignore_ascii_case("content-length")
                        {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                if let Some(end) = header_end
                    && buf.len() >= end + content_len
                {
                    break;
                }
                if buf.len() > 128 * 1024 {
                    return None;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }

    let end = header_end?;
    let head = String::from_utf8_lossy(&buf[..end - 4]);
    let mut lines = head.lines();
    let req_line = lines.next()?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut token = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("x-tray-token")
        {
            token = Some(v.trim().to_string());
        }
    }
    let body_end = (end + content_len).min(buf.len());
    let body = String::from_utf8_lossy(&buf[end..body_end]).to_string();
    Some((method, path, token, body))
}

pub struct ControlHooks {
    pub on_quit: Arc<dyn Fn(bool) + Send + Sync>,
    pub on_show: Option<Arc<dyn Fn() + Send + Sync>>,
    pub on_hotswapped: Option<Arc<dyn Fn() + Send + Sync>>,
    pub allow_hotswap: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

/// 尝试通过 `.tray-control.json` 唤醒已运行的桌面实例主窗口；成功送达返回 `true`。
pub fn notify_existing_instance_show(data_dir: &Path) -> bool {
    let file = data_dir.join(CONTROL_FILE_NAME);
    let Ok(raw) = fs::read_to_string(file) else {
        return false;
    };
    let Ok(info) = serde_json::from_str::<ControlEndpointInfo>(&raw) else {
        return false;
    };
    let addr: std::net::SocketAddr = ([127, 0, 0, 1], info.port).into();
    let timeout = Duration::from_millis(1200);
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, timeout) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let req = format!(
        "POST /show HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Tray-Token: {}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
        info.port, info.token
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut resp = Vec::new();
    let _ = stream.read_to_end(&mut resp);
    let head = String::from_utf8_lossy(&resp);
    head.starts_with("HTTP/1.1 200")
}

pub fn start_control_server(
    data_dir: PathBuf,
    bin_dir: PathBuf,
    log_dir: PathBuf,
    spec: ServerLaunchSpec,
    server_slot: Arc<Mutex<Option<ManagedServer>>>,
    shutdown_timeout: Duration,
    on_quit: Arc<dyn Fn(bool) + Send + Sync>,
) -> io::Result<ControlServerHandle> {
    start_control_server_with_hooks(
        data_dir,
        bin_dir,
        log_dir,
        spec,
        server_slot,
        shutdown_timeout,
        ControlHooks {
            on_quit,
            on_show: None,
            on_hotswapped: None,
            allow_hotswap: None,
        },
    )
}

pub fn start_control_server_with_hooks(
    data_dir: PathBuf,
    bin_dir: PathBuf,
    log_dir: PathBuf,
    spec: ServerLaunchSpec,
    server_slot: Arc<Mutex<Option<ManagedServer>>>,
    shutdown_timeout: Duration,
    hooks: ControlHooks,
) -> io::Result<ControlServerHandle> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let token = generate_token()?;
    let info = ControlEndpointInfo {
        port,
        pid: std::process::id(),
        token: token.clone(),
    };

    let _ = fs::create_dir_all(&data_dir);
    let control_file = data_dir.join(CONTROL_FILE_NAME);
    if let Ok(json) = serde_json::to_string_pretty(&info) {
        let payload = format!("{json}\n");
        let tmp_file = data_dir.join(format!(".{CONTROL_FILE_NAME}.tmp.{}", std::process::id()));
        let _ = fs::remove_file(&tmp_file);
        let written = {
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&tmp_file)
                    .and_then(|mut file| file.write_all(payload.as_bytes()))
            }
            #[cfg(not(unix))]
            {
                fs::write(&tmp_file, payload)
            }
        };
        if written.is_ok() {
            let mut renamed = false;
            for _ in 0..5 {
                if fs::rename(&tmp_file, &control_file).is_ok() {
                    renamed = true;
                    break;
                }
                thread::sleep(Duration::from_millis(30));
            }
            if !renamed {
                eprintln!("[nexus-tray] 原子替换 {} 失败", control_file.display());
                let _ = fs::remove_file(&tmp_file);
            }
        } else {
            let _ = fs::remove_file(&tmp_file);
        }
    }

    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let busy = Arc::new(AtomicBool::new(false));
    let log_path = log_dir.join("hotswap.log");

    thread::spawn(move || {
        let mut last_worker_spawn: Option<Instant> = None;
        while !stop_flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _addr)) => {
                    let Some((method, path, req_token, body)) = parse_request(&mut stream) else {
                        write_http(stream, 400, "Bad Request", r#"{"error":"invalid request"}"#);
                        continue;
                    };
                    let token_valid = req_token.as_deref().is_some_and(|provided| {
                        constant_time_eq(provided.as_bytes(), token.as_bytes())
                    });
                    if !token_valid {
                        write_http(stream, 403, "Forbidden", r#"{"error":"invalid token"}"#);
                        continue;
                    }
                    if method == "POST" && path == "/hotswap" {
                        if !hooks.allow_hotswap.as_ref().is_some_and(|f| f()) {
                            write_http(
                                stream,
                                403,
                                "Forbidden",
                                r#"{"error":"hotswap disabled"}"#,
                            );
                            continue;
                        }
                        let Ok(req) = serde_json::from_str::<HotswapRequest>(&body) else {
                            write_http(stream, 400, "Bad Request", r#"{"error":"invalid json"}"#);
                            continue;
                        };
                        let new_server = match validate_hotswap_binary_path(&req.server_path, "serverPath") {
                            Ok(p) => p,
                            Err(msg) => {
                                let err_body = serde_json::json!({ "error": msg }).to_string();
                                write_http(stream, 400, "Bad Request", &err_body);
                                continue;
                            }
                        };
                        let new_exec = match req.executor_path.as_deref() {
                            Some(raw_exec) => match validate_hotswap_binary_path(raw_exec, "executorPath") {
                                Ok(p) => Some(p),
                                Err(msg) => {
                                    let err_body = serde_json::json!({ "error": msg }).to_string();
                                    write_http(stream, 400, "Bad Request", &err_body);
                                    continue;
                                }
                            },
                            None => None,
                        };
                        if busy.swap(true, Ordering::SeqCst) {
                            write_http(
                                stream,
                                409,
                                "Conflict",
                                r#"{"error":"hotswap already in progress"}"#,
                            );
                            continue;
                        }

                        let delay = Duration::from_millis(req.delay_ms.unwrap_or(1500));
                        let health_timeout =
                            Duration::from_millis(req.health_timeout_ms.unwrap_or(10_000));
                        let resp_body = serde_json::json!({
                            "ok": true,
                            "queued": true,
                            "delayMs": delay.as_millis() as u64,
                            "logPath": log_path.to_string_lossy(),
                        })
                        .to_string();
                        write_http(stream, 202, "Accepted", &resp_body);

                        let slot = Arc::clone(&server_slot);
                        let spec_c = spec.clone();
                        let bin_dir_c = bin_dir.clone();
                        let log_c = log_path.clone();
                        let busy_c = Arc::clone(&busy);
                        let on_swapped = hooks.on_hotswapped.clone();
                        thread::spawn(move || {
                            thread::sleep(delay);
                            let plan = HotswapPlan {
                                bin_dir: &bin_dir_c,
                                new_server_src: &new_server,
                                new_executor_src: new_exec.as_deref(),
                                shutdown_timeout,
                                health_timeout,
                                log_path: &log_c,
                            };
                            let ok = perform_hotswap(&slot, &spec_c, &plan).is_ok();
                            busy_c.store(false, Ordering::SeqCst);
                            if ok && let Some(cb) = on_swapped {
                                cb();
                            }
                        });
                    } else if method == "POST" && path == "/show" {
                        if let Some(cb) = &hooks.on_show {
                            cb();
                        }
                        write_http(stream, 200, "OK", r#"{"ok":true}"#);
                    } else if method == "POST" && path == "/spawn-worker" {
                        if !hooks.allow_hotswap.as_ref().is_some_and(|f| f()) {
                            write_http(
                                stream,
                                403,
                                "Forbidden",
                                r#"{"error":"spawn-worker disabled"}"#,
                            );
                            continue;
                        }
                        if last_worker_spawn
                            .is_some_and(|t| t.elapsed() < Duration::from_secs(5))
                        {
                            write_http(
                                stream,
                                409,
                                "Conflict",
                                r#"{"error":"worker already spawned recently"}"#,
                            );
                            continue;
                        }
                        let Ok(req) = serde_json::from_str::<SpawnWorkerRequest>(&body) else {
                            write_http(stream, 400, "Bad Request", r#"{"error":"invalid json"}"#);
                            continue;
                        };
                        let prog = match validate_spawn_worker_program(&req.program) {
                            Ok(p) => p,
                            Err(msg) => {
                                let err_body = serde_json::json!({ "error": msg }).to_string();
                                write_http(stream, 400, "Bad Request", &err_body);
                                continue;
                            }
                        };
                        if let Err(msg) = validate_spawn_worker_args(&req.args) {
                            let err_body = serde_json::json!({ "error": msg }).to_string();
                            write_http(stream, 400, "Bad Request", &err_body);
                            continue;
                        }
                        let cwd_path = match validate_spawn_worker_cwd(req.cwd.as_deref()) {
                            Ok(c) => c,
                            Err(msg) => {
                                let err_body = serde_json::json!({ "error": msg }).to_string();
                                write_http(stream, 400, "Bad Request", &err_body);
                                continue;
                            }
                        };
                        let mut cmd = Command::new(&prog);
                        cmd.args(&req.args)
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null());
                        if let Some(dir) = cwd_path {
                            cmd.current_dir(dir);
                        }
                        #[cfg(windows)]
                        {
                            use std::os::windows::process::CommandExt;
                            cmd.creation_flags(worker_creation_flags());
                        }
                        #[cfg(unix)]
                        {
                            use std::os::unix::process::CommandExt;
                            // 独立进程组脱离当前托盘宿主，确保热切换期间外部隧道与切换器存活
                            cmd.process_group(0);
                        }
                        match cmd.spawn() {
                            Ok(mut child) => {
                                last_worker_spawn = Some(Instant::now());
                                let pid = child.id();
                                #[cfg(unix)]
                                {
                                    // 后台回收子进程退出状态，避免 Unix 托盘宿主滞留僵尸进程
                                    thread::spawn(move || {
                                        let _ = child.wait();
                                    });
                                }
                                #[cfg(not(unix))]
                                {
                                    let _ = &mut child;
                                }
                                let resp_body = serde_json::json!({
                                    "ok": true,
                                    "pid": pid,
                                })
                                .to_string();
                                write_http(stream, 202, "Accepted", &resp_body);
                            }
                            Err(err) => {
                                let resp_body = serde_json::json!({
                                    "error": format!("spawn worker failed: {err}"),
                                })
                                .to_string();
                                write_http(stream, 500, "Internal Server Error", &resp_body);
                            }
                        }
                    } else if method == "POST" && path == "/quit" {
                        let req = serde_json::from_str::<QuitRequest>(&body)
                            .unwrap_or(QuitRequest { include_tunnel: true });
                        write_http(
                            stream,
                            200,
                            "OK",
                            &format!(r#"{{"ok":true,"includeTunnel":{}}}"#, req.include_tunnel),
                        );
                        let quit_cb = Arc::clone(&hooks.on_quit);
                        let inc = req.include_tunnel;
                        thread::spawn(move || {
                            thread::sleep(Duration::from_millis(80));
                            quit_cb(inc);
                        });
                    } else {
                        write_http(stream, 404, "Not Found", r#"{"error":"not found"}"#);
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(50));
                }
                Err(_) => break,
            }
        }
    });

    Ok(ControlServerHandle {
        stop,
        control_file,
        info,
    })
}

#[cfg(any(windows, test))]
pub(crate) fn worker_creation_flags() -> u32 {
    // CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW：避免与 DETACHED_PROCESS 互斥冲突，
    // 且由不在 nexus-executor Job Object 内的托盘宿主拉起，防止热切换时被连带树杀
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW
}

#[cfg(test)]
mod tests {
    use super::{
        ControlHooks, format_utc_iso8601, generate_random_hex, start_control_server_with_hooks,
        validate_hotswap_binary_path, validate_spawn_worker_args, validate_spawn_worker_cwd,
        validate_spawn_worker_program, worker_creation_flags,
    };
    use crate::server_proc::ServerLaunchSpec;
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::process::Command;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;

    fn dummy_spec(dir: &std::path::Path) -> ServerLaunchSpec {
        ServerLaunchSpec {
            program: dir.join("server"),
            args: Vec::new(),
            working_dir: dir.to_path_buf(),
            config_path: Some(dir.join("config.json")),
            mcp_port: 0,
            panel_port: 0,
        }
    }

    #[test]
    fn control_server_handles_delayed_fragmented_and_node_http_requests() {
        let dir = std::env::temp_dir().join(format!(
            "nexus-tray-ctrl-repro-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let handle = start_control_server_with_hooks(
            dir.clone(),
            dir.clone(),
            dir.clone(),
            dummy_spec(&dir),
            Arc::new(Mutex::new(None)),
            Duration::from_secs(1),
            ControlHooks {
                on_quit: Arc::new(|_| {}),
                on_show: Some(Arc::new(|| {})),
                on_hotswapped: None,
                allow_hotswap: Some(Arc::new(|| true)),
            },
        )
        .expect("start control server");
        let port = handle.info.port;
        let token = handle.info.token.clone();

        // Case 1: 连接后延迟 100ms（大于 accept 50ms 轮询间隔）+ 请求头与正文分包写入
        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        thread::sleep(Duration::from_millis(100));
        let body = r#"{"ok":true}"#;
        let head = format!(
            "POST /show HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Tray-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        s.write_all(head.as_bytes()).unwrap();
        s.flush().unwrap();
        thread::sleep(Duration::from_millis(100));
        s.write_all(body.as_bytes()).unwrap();
        s.flush().unwrap();
        let mut resp = Vec::new();
        let read_res = s.read_to_end(&mut resp);
        let resp_text = String::from_utf8_lossy(&resp);
        assert!(
            read_res.is_ok() && resp_text.starts_with("HTTP/1.1 200 OK"),
            "分包延迟请求应返回 200 OK 且不触发重置: read_res={read_res:?}, resp={resp_text:?}"
        );

        // Case 2: 真实 Node.js http.request（与 deploy-local.mjs 完全一致）连续发 20 次 POST
        let script = r#"
const http = require("node:http");
const port = Number(process.env.TEST_PORT);
const token = process.env.TEST_TOKEN;
function reqOnce() {
  return new Promise((resolve, reject) => {
    const body = JSON.stringify({ program: process.execPath, args: ["--version"], cwd: process.cwd() });
    const req = http.request({
      host: "127.0.0.1",
      port,
      method: "POST",
      path: "/show",
      headers: {
        Host: `127.0.0.1:${port}`,
        "X-Tray-Token": token,
        "Content-Type": "application/json",
        "Content-Length": Buffer.byteLength(body),
      },
      timeout: 3000,
    }, (res) => {
      let data = "";
      res.setEncoding("utf8");
      res.on("data", (c) => { data += c; });
      res.on("end", () => resolve({ status: res.statusCode, data }));
    });
    req.on("error", reject);
    req.write(body);
    req.end();
  });
}
(async () => {
  for (let i = 0; i < 20; i++) {
    const r = await reqOnce();
    if (r.status !== 200) {
      console.error("BAD_STATUS", i, r);
      process.exit(2);
    }
  }
  console.log("ALL_20_OK");
})().catch((e) => { console.error("NODE_ERR", e.code, e.message); process.exit(1); });
"#;
        let out = Command::new("node")
            .args(["-e", script])
            .env("TEST_PORT", port.to_string())
            .env("TEST_TOKEN", &token)
            .output()
            .expect("spawn node");
        assert!(
            out.status.success(),
            "Node http.request 20 次连发应全部 200 OK: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );

        drop(handle);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn worker_creation_flags_avoids_detached_process_conflict() {
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let flags = worker_creation_flags();
        assert_eq!(flags, CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
        assert_eq!(flags & DETACHED_PROCESS, 0);
    }

    #[test]
    fn format_utc_iso8601_handles_epoch_leap_year_and_regular_dates() {
        assert_eq!(format_utc_iso8601(0), "1970-01-01T00:00:00Z");
        // 2024-01-01T00:00:00Z = 1704067200（覆盖 month <= 2 分支）
        assert_eq!(format_utc_iso8601(1_704_067_200), "2024-01-01T00:00:00Z");
        // 2024-02-29T12:34:56Z = 1709210096
        assert_eq!(format_utc_iso8601(1_709_210_096), "2024-02-29T12:34:56Z");
        // 2026-11-27T09:30:21Z = 1795771821
        assert_eq!(format_utc_iso8601(1_795_771_821), "2026-11-27T09:30:21Z");
    }

    fn send_control_post(port: u16, token: &str, path: &str, body: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect control server");
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let req = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Tray-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        s.write_all(req.as_bytes()).unwrap();
        s.flush().unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        resp
    }

    #[test]
    fn generate_random_hex_returns_expected_length_and_uniqueness() {
        let a = generate_random_hex(16).expect("csprng hex");
        let b = generate_random_hex(16).expect("csprng hex");
        assert_eq!(a.len(), 32);
        assert_eq!(b.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_ne!(a, b);
    }

    #[test]
    fn hotswap_and_spawn_worker_return_403_when_disabled_while_show_stays_200() {
        let dir = std::env::temp_dir().join(format!(
            "nexus-tray-ctrl-disabled-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let handle = start_control_server_with_hooks(
            dir.clone(),
            dir.clone(),
            dir.clone(),
            dummy_spec(&dir),
            Arc::new(Mutex::new(None)),
            Duration::from_secs(1),
            ControlHooks {
                on_quit: Arc::new(|_| {}),
                on_show: Some(Arc::new(|| {})),
                on_hotswapped: None,
                allow_hotswap: Some(Arc::new(|| false)),
            },
        )
        .expect("start control server");
        let port = handle.info.port;
        let token = handle.info.token.clone();

        let resp_swap = send_control_post(port, &token, "/hotswap", r#"{"serverPath":"x"}"#);
        assert!(resp_swap.starts_with("HTTP/1.1 403"), "resp={resp_swap}");

        let resp_worker = send_control_post(
            port,
            &token,
            "/spawn-worker",
            r#"{"program":"node","args":[]}"#,
        );
        assert!(resp_worker.starts_with("HTTP/1.1 403"), "resp={resp_worker}");

        let resp_show = send_control_post(port, &token, "/show", "{}");
        assert!(resp_show.starts_with("HTTP/1.1 200 OK"), "resp={resp_show}");

        drop(handle);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hotswap_path_and_spawn_worker_validators_reject_unsafe_inputs() {
        let dir = std::env::temp_dir().join(format!(
            "nexus-tray-validate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let regular_file = dir.join("fake-bin.txt");
        std::fs::write(&regular_file, b"payload").unwrap();

        // hotswap 路径校验：拒绝空路径、NUL、目录、缺失文件；允许普通文件
        assert!(validate_hotswap_binary_path("", "serverPath").is_err());
        assert!(validate_hotswap_binary_path("   ", "serverPath").is_err());
        assert!(validate_hotswap_binary_path("a\0b", "serverPath").is_err());
        assert!(validate_hotswap_binary_path(&dir.to_string_lossy(), "serverPath").is_err());
        assert!(validate_hotswap_binary_path(&dir.join("missing").to_string_lossy(), "serverPath").is_err());
        assert!(validate_hotswap_binary_path(&regular_file.to_string_lossy(), "serverPath").is_ok());

        // 符号链接在支持的环境下必须被拒绝
        let link_path = dir.join("link-bin");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&regular_file, &link_path).unwrap();
            assert!(validate_hotswap_binary_path(&link_path.to_string_lossy(), "serverPath").is_err());
        }
        #[cfg(windows)]
        if std::os::windows::fs::symlink_file(&regular_file, &link_path).is_ok() {
            assert!(validate_hotswap_binary_path(&link_path.to_string_lossy(), "serverPath").is_err());
        }

        // spawn-worker 校验：拒绝目录、非可执行文件、NUL 参数与非法 cwd
        assert!(validate_spawn_worker_program("").is_err());
        assert!(validate_spawn_worker_program(&dir.to_string_lossy()).is_err());
        assert!(validate_spawn_worker_program(&regular_file.to_string_lossy()).is_err());
        let current_exe = std::env::current_exe().expect("current_exe");
        assert!(validate_spawn_worker_program(&current_exe.to_string_lossy()).is_ok());

        assert!(validate_spawn_worker_args(&["--ok".to_string()]).is_ok());
        assert!(validate_spawn_worker_args(&["bad\0arg".to_string()]).is_err());

        assert!(validate_spawn_worker_cwd(None).unwrap().is_none());
        assert!(validate_spawn_worker_cwd(Some(&dir.to_string_lossy())).unwrap().is_some());
        assert!(validate_spawn_worker_cwd(Some(&regular_file.to_string_lossy())).is_err());
        assert!(validate_spawn_worker_cwd(Some("bad\0dir")).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
