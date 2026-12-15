//! 执行器协议与文件/命令/媒体操作的集成测试集。

mod protocol_and_shell;
mod read_ops;
mod search_and_media;
mod write_edit_and_lock;

use std::fs;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

pub(super) fn test_shell() -> Option<(&'static str, String)> {
    #[cfg(windows)]
    {
        crate::jobs::tests::find_windows_git_bash().map(|path| ("git-bash", path))
    }
    #[cfg(not(windows))]
    {
        for (kind, path) in [("zsh", "/bin/zsh"), ("bash", "/bin/bash")] {
            if Path::new(path).exists() {
                return Some((kind, path.into()));
            }
        }
        None
    }
}

pub(super) fn test_shell_json() -> serde_json::Value {
    let (kind, program) = test_shell().unwrap_or(("bash", String::new()));
    json!({ "kind": kind, "program": program })
}

pub(super) fn bash_line(command: &str, timeout_ms: u64, max_output_bytes: usize) -> String {
    let (kind, program) = test_shell().expect("本测试需要可用 POSIX Shell（Windows 需 Git Bash）");
    json!({
        "id": 7,
        "op": "bash",
        "command": command,
        "root": env!("CARGO_MANIFEST_DIR"),
        "cwd": env!("CARGO_MANIFEST_DIR"),
        "timeout_ms": timeout_ms,
        "max_output_bytes": max_output_bytes,
        "shell": { "kind": kind, "program": program }
    })
    .to_string()
}


static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

pub(super) fn temp_root(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nexus-exec-{tag}-{}-{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).expect("创建临时根目录失败");
    dir
}

pub(super) fn read_request_line(
    root: &Path,
    path: &Path,
    offset: Option<u64>,
    limit: Option<u64>,
    max_output_bytes: u64,
) -> String {
    json!({
        "id": 9,
        "op": "read",
        "path": path.to_string_lossy(),
        "root": root.to_string_lossy(),
        "offset": offset,
        "limit": limit,
        "max_output_bytes": max_output_bytes
    })
    .to_string()
}

pub(super) fn write_request_line(root: &Path, path: &Path, content: &str) -> String {
    json!({
        "id": 10,
        "op": "write",
        "path": path.to_string_lossy(),
        "root": root.to_string_lossy(),
        "content": content
    })
    .to_string()
}

/// 造「根内入口 → 根外目标」的逃逸链接，返回 (read 用路径, write 用路径)。
/// Windows 无符号链接特权时退回免特权的目录 junction；unix 用文件符号链接。
/// 都造不出来返回 None（调用方跳过断言）。
pub(super) fn make_escape_paths(root: &Path, outside_dir: &Path) -> Option<(PathBuf, PathBuf)> {
    #[cfg(windows)]
    {
        let link = root.join("leakdir");
        let status = Command::new("cmd")
            .args(["/c", "mklink", "/j"])
            .arg(&link)
            .arg(outside_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok()?;
        if status.success() && link.is_dir() {
            Some((link.join("target.txt"), link.join("new.txt")))
        } else {
            None
        }
    }
    #[cfg(not(windows))]
    {
        let link = root.join("leakdir");
        std::os::unix::fs::symlink(outside_dir, &link).ok()?;
        Some((link.join("target.txt"), link.join("new.txt")))
    }
}

pub(super) fn cleanup(dir: &Path) {
    let _ = fs::remove_dir_all(dir);
}

/// glob/grep 共用的最小 root：临时目录 + git init（require_git(true) 下
/// .gitignore 只有在 git 仓库里才生效）。
pub(super) fn search_root(name: &str) -> PathBuf {
    let root = temp_root(name);
    let status = std::process::Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(&root)
        .status()
        .expect("本测试需要 git");
    assert!(status.success(), "git init 失败");
    fs::write(root.join(".gitignore"), "ignored/\n").unwrap();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src").join("a.txt"), "alpha\n").unwrap();
    fs::create_dir(root.join("ignored")).unwrap();
    fs::write(root.join("ignored").join("b.txt"), "beta\n").unwrap();
    root
}

pub(super) fn edit_request_line(
    root: &Path,
    path: &Path,
    old_string: &str,
    new_string: &str,
    replace_all: bool,
) -> String {
    json!({
        "id": 13,
        "op": "edit",
        "path": path.to_string_lossy(),
        "root": root.to_string_lossy(),
        "old_string": old_string,
        "new_string": new_string,
        "replace_all": replace_all
    })
    .to_string()
}
