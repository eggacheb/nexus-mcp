//! Unix 进程组树杀与 FD 卫生：子进程在启动前建立独立进程组（pgid = pid）并关闭多余继承 FD，
//! 终止时先向 `-pgid` 发送 SIGTERM、短宽限后升级 SIGKILL，确保派生的孙进程连同整棵树一起终止。

use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

/// SIGTERM 后等待进程组自行退出的宽限期，超时后升级 SIGKILL
const SIGTERM_GRACE_MS: u64 = 200;
const KILLPG_POLL_MS: u64 = 10;

pub struct UnixProcessGroup {
    pgid: i32,
}

impl UnixProcessGroup {
    /// 启动子进程并放入独立进程组（pgid = child.id()），同时关闭多余继承 FD（> 2）。
    pub fn spawn_managed(mut command: Command) -> io::Result<(Child, Option<Self>)> {
        command.process_group(0);
        // SAFETY: 仅调用 async-signal-safe 的 libc::getrlimit / libc::fcntl / libc::close，无堆分配或锁操作
        unsafe {
            command.pre_exec(|| {
                // SAFETY: fork 后子进程上下文，仅调用 async-signal-safe 系统调用
                unsafe {
                    close_inherited_fds();
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        let pgid = i32::try_from(child.id()).ok();
        Ok((child, pgid.map(|pgid| Self { pgid })))
    }

    /// 按进程组两阶段树杀：SIGTERM -> 短宽限 -> SIGKILL。
    pub fn terminate(&self) -> bool {
        terminate_pgid(self.pgid)
    }
}

/// 关闭 FD > 2 且未设置 FD_CLOEXEC 的多余继承描述符（防孙进程或外部句柄被意外继承，
/// 同时保留 Rust std::process::Command 内部带 O_CLOEXEC 的 exec 错误回传管道）。
/// 仅在 fork 后的 pre_exec 中调用，只使用 async-signal-safe 系统调用。
unsafe fn close_inherited_fds() {
    let mut rlim: libc::rlimit = unsafe { std::mem::zeroed() };
    let max_fd: libc::c_int = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rlim) } == 0
        && rlim.rlim_cur != libc::RLIM_INFINITY
    {
        rlim.rlim_cur.min(4096) as libc::c_int
    } else {
        1024
    };
    for fd in 3..max_fd {
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 && (flags & libc::FD_CLOEXEC) == 0 {
                libc::close(fd);
            }
        }
    }
}

/// 向进程组 `-pgid` 先发 SIGTERM，宽限期内轮询进程组是否清空，未退则升级 SIGKILL。
pub fn terminate_pgid(pgid: i32) -> bool {
    if pgid <= 0 {
        return false;
    }
    // SAFETY: pgid > 0，向进程组发送 SIGTERM
    let term_res = unsafe { libc::killpg(pgid, libc::SIGTERM) };
    if term_res != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
        return true;
    }
    let deadline = Instant::now() + Duration::from_millis(SIGTERM_GRACE_MS);
    while Instant::now() < deadline {
        // SAFETY: signal 0 仅探测进程组是否仍有存活进程
        let probe = unsafe { libc::killpg(pgid, 0) };
        if probe != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            return true;
        }
        thread::sleep(Duration::from_millis(KILLPG_POLL_MS));
    }
    // SAFETY: 宽限期满仍有存活进程，升级 SIGKILL 强停整组
    let kill_res = unsafe { libc::killpg(pgid, libc::SIGKILL) };
    kill_res == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}
