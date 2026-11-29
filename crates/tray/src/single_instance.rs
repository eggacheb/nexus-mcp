//! 跨平台单实例锁：Windows 走命名 Mutex，Unix/macOS 走应用数据目录下的 `flock(2)` 文件锁。
//! 重复启动时立即识别已有实例；进程异常退出后由内核自动释放锁。

use std::io;
use std::path::Path;

#[cfg(unix)]
use std::fs::{self, File, OpenOptions};
#[cfg(unix)]
use std::os::unix::io::AsRawFd;

#[cfg(windows)]
use std::os::windows::io::{FromRawHandle, OwnedHandle};

#[cfg(windows)]
use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, INVALID_HANDLE_VALUE};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::CreateMutexW;

pub const DEFAULT_MUTEX_NAME: &str = "Local\\nexus-mcp-tray-single-instance";

/// 将跨平台传入的锁名（如 `Local\nexus-mcp-tray-single-instance`）归一化为安全文件名。
pub fn sanitize_lock_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('-');
    let stem = if trimmed.is_empty() {
        "nexus-mcp-tray"
    } else {
        trimmed
    };
    format!("{stem}.lock")
}

#[derive(Debug)]
pub struct SingleInstanceGuard {
    #[cfg(windows)]
    _handle: OwnedHandle,
    #[cfg(unix)]
    _file: File,
}

#[derive(Debug)]
pub enum AcquireResult {
    Acquired(SingleInstanceGuard),
    AlreadyRunning,
}

pub fn acquire(name: &str) -> io::Result<AcquireResult> {
    let fallback_dir = std::env::temp_dir();
    acquire_in(&fallback_dir, name)
}

#[cfg(windows)]
pub fn acquire_in(_lock_dir: &Path, name: &str) -> io::Result<AcquireResult> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: wide 为合法以 0 结尾的 UTF-16 字符串，其余参数为空指针
    let raw = unsafe { CreateMutexW(std::ptr::null(), 0, wide.as_ptr()) };
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateMutexW 返回后立即检查 GetLastError
    let err = unsafe { GetLastError() };
    // SAFETY: 句柄已校验非空，交给 OwnedHandle 托管释放
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    if err == ERROR_ALREADY_EXISTS {
        drop(handle);
        return Ok(AcquireResult::AlreadyRunning);
    }
    Ok(AcquireResult::Acquired(SingleInstanceGuard {
        _handle: handle,
    }))
}

#[cfg(unix)]
pub fn acquire_in(lock_dir: &Path, name: &str) -> io::Result<AcquireResult> {
    fs::create_dir_all(lock_dir)?;
    let lock_path = lock_dir.join(sanitize_lock_filename(name));
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    // SAFETY: file.as_raw_fd() 为有效打开文件描述符，非阻塞独占锁
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EWOULDBLOCK)
            || err.raw_os_error() == Some(libc::EAGAIN)
        {
            return Ok(AcquireResult::AlreadyRunning);
        }
        return Err(err);
    }
    Ok(AcquireResult::Acquired(SingleInstanceGuard { _file: file }))
}

#[cfg(not(any(windows, unix)))]
pub fn acquire_in(_lock_dir: &Path, _name: &str) -> io::Result<AcquireResult> {
    Ok(AcquireResult::Acquired(SingleInstanceGuard {}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_lock_filename_replaces_slashes_and_backslashes() {
        assert_eq!(
            sanitize_lock_filename(r"Local\nexus-mcp-tray-single-instance"),
            "Local-nexus-mcp-tray-single-instance.lock"
        );
        assert_eq!(
            sanitize_lock_filename("a/b\\c:d"),
            "a-b-c-d.lock"
        );
    }
}
