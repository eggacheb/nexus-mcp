//! 协议层子进程监管：无窗口拉起同目录协议层二进制（Windows 为 nexus-server.exe 并纳入 Job Object，
//! Unix/macOS 为 nexus-server 并放入独立进程组），退出时先发面板优雅关停请求，超时后强制树杀兜底。

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::http_client;

#[cfg(windows)]
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
#[cfg(windows)]
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
struct JobObject(OwnedHandle);

#[cfg(windows)]
impl JobObject {
    fn create() -> Option<Self> {
        // SAFETY: 匿名 job 与默认安全属性
        let raw: HANDLE = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            return None;
        }
        // SAFETY: 句柄已校验非空
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        // 允许受管命名隧道 cloudflared 显式使用 CREATE_BREAKAWAY_FROM_JOB 脱离 Job，确保热切换保隧道不断线
        info.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        // SAFETY: info 与 handle 有效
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
        Some(JobObject(handle))
    }

    fn assign(&self, child: &Child) -> bool {
        // SAFETY: job 与 child 句柄存活
        unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), child.as_raw_handle()) != 0 }
    }

    fn terminate(&self) -> bool {
        // SAFETY: job 句柄存活
        unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) != 0 }
    }
}

#[derive(Debug, Clone)]
pub struct ServerLaunchSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub working_dir: PathBuf,
    pub panel_port: u16,
    pub mcp_port: u16,
    pub config_path: Option<PathBuf>,
}

pub struct ManagedServer {
    child: Child,
    #[cfg(windows)]
    job: Option<JobObject>,
    panel_port: u16,
    data_dir: PathBuf,
}

impl ManagedServer {
    pub fn spawn(spec: &ServerLaunchSpec) -> io::Result<Self> {
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .current_dir(&spec.working_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(cfg) = &spec.config_path {
            cmd.env("NEXUS_MCP_CONFIG", cfg);
        }
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }

        #[cfg(windows)]
        let job = JobObject::create();

        let child = cmd.spawn()?;

        #[cfg(windows)]
        let job = match job {
            Some(j) if j.assign(&child) => Some(j),
            _ => None,
        };

        let data_dir = spec
            .config_path
            .as_deref()
            .and_then(Path::parent)
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| spec.working_dir.clone());

        Ok(Self {
            child,
            #[cfg(windows)]
            job,
            panel_port: spec.panel_port,
            data_dir,
        })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// 先调面板 /api/shutdown 做优雅关停；超时未退出则用 Job Object 强制树杀兜底。
    /// 返回 true 表示优雅退出，false 表示触发了强制树杀。
    pub fn shutdown(&mut self, include_tunnel: bool, timeout: Duration) -> bool {
        let body = if include_tunnel {
            r#"{"includeTunnel":true}"#
        } else {
            r#"{"includeTunnel":false}"#
        };
        let panel_token = http_client::read_panel_token(&self.data_dir);
        let _ = http_client::post_json_with_token(
            self.panel_port,
            "/api/shutdown",
            body,
            panel_token.as_deref(),
            Duration::from_millis(800),
        );

        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if !self.is_running() {
                return true;
            }
            thread::sleep(Duration::from_millis(50));
        }

        #[cfg(windows)]
        if let Some(job) = &self.job {
            let _ = job.terminate();
        }
        #[cfg(unix)]
        if let Ok(pgid) = i32::try_from(self.child.id())
            && pgid > 0
        {
            // SAFETY: pgid > 0，向协议层独立进程组发送 SIGTERM，宽限期内确认整组清空后再返回，否则升级 SIGKILL
            unsafe {
                let _ = libc::killpg(pgid, libc::SIGTERM);
            }
            let grace = Instant::now() + Duration::from_millis(200);
            while Instant::now() < grace {
                let direct_exited = !self.is_running();
                let group_gone = unsafe { libc::killpg(pgid, 0) != 0 }
                    && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
                if direct_exited && group_gone {
                    return false;
                }
                thread::sleep(Duration::from_millis(15));
            }
            unsafe {
                let _ = libc::killpg(pgid, libc::SIGKILL);
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        false
    }
}

/// 从同目录 config.json 读出 port 与 panelPort（缺失时回退默认 8787 / 8788）。
pub fn read_ports_from_config(config_path: &Path) -> (u16, u16) {
    let default_port = 8787u16;
    let Ok(text) = std::fs::read_to_string(config_path) else {
        return (default_port, default_port + 1);
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
        return (default_port, default_port + 1);
    };
    let port = val
        .get("port")
        .and_then(|v| v.as_u64())
        .and_then(|n| u16::try_from(n).ok())
        .filter(|&p| p > 0)
        .unwrap_or(default_port);
    let panel_port = val
        .get("panelPort")
        .and_then(|v| v.as_u64())
        .and_then(|n| u16::try_from(n).ok())
        .filter(|&p| p > 0)
        .unwrap_or_else(|| port.saturating_add(1));
    (port, panel_port)
}
