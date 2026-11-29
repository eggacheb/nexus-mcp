//! 托盘宿主跨平台原语：二进制命名、程序目录 (`bin_dir`) 与数据目录 (`data_dir`) 拆分，
//! 以及 Unix/macOS 新 inode 原子文件替换（防覆写已签名 Mach-O 触发内核签名缓存 SIGKILL）。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 按当前平台返回二进制文件名（Windows 追加 `.exe`，Unix/macOS 无后缀）。
pub fn bin_name(base: &str) -> String {
    bin_name_for_platform(base, cfg!(windows))
}

pub fn bin_name_for_platform(base: &str, is_windows: bool) -> String {
    if is_windows {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

/// 解析默认运行期数据目录：
/// - macOS：`~/Library/Application Support/nexus-mcp`（保持 `.app/Contents/MacOS/` 运行期只读）
/// - Windows 与其他平台：与 `bin_dir` 保持一致
pub fn default_data_dir(bin_dir: &Path) -> PathBuf {
    let home = std::env::var("HOME").ok();
    default_data_dir_for_platform(std::env::consts::OS, bin_dir, home.as_deref())
}

pub fn default_data_dir_for_platform(os: &str, bin_dir: &Path, home: Option<&str>) -> PathBuf {
    if os == "macos"
        && let Some(h) = home.map(str::trim).filter(|s| !s.is_empty())
    {
        return PathBuf::from(h)
            .join("Library")
            .join("Application Support")
            .join("nexus-mcp");
    }
    bin_dir.to_path_buf()
}

/// 通过「同目录临时文件 -> 赋可执行权限 -> rename 原子替换」生成新 inode。
/// 供 Unix/macOS 热切换与回滚使用，严禁原地覆写已签名 Mach-O 二进制。
pub fn atomic_replace_via_temp_rename(src: &Path, dst: &Path) -> io::Result<()> {
    let parent = dst
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "目标路径缺少父目录"))?;
    fs::create_dir_all(parent)?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let file_name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("binary");
    let tmp = parent.join(format!(".{file_name}.tmp.{}.{nanos}", std::process::id()));
    if let Err(err) = fs::copy(src, &tmp) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)) {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
    }
    if let Err(err) = fs::rename(&tmp, dst) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// 跨平台替换目标二进制：
/// - Unix/macOS：走 `atomic_replace_via_temp_rename` 产生新 inode；
/// - Windows：旧进程刚退出可能短暂占句柄，走有界重试 `fs::copy`。
pub fn replace_binary_with_retry(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let mut last_err = None;
        for _ in 0..10 {
            match atomic_replace_via_temp_rename(src, dst) {
                Ok(()) => return Ok(()),
                Err(err) => {
                    last_err = Some(err);
                    thread::sleep(Duration::from_millis(80));
                }
            }
        }
        Err(last_err.unwrap_or_else(|| io::Error::other("原子替换文件失败")))
    }
    #[cfg(not(unix))]
    {
        let mut last_err = None;
        for _ in 0..20 {
            match fs::copy(src, dst) {
                Ok(_) => return Ok(()),
                Err(err) => {
                    last_err = Some(err);
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
        Err(last_err.unwrap_or_else(|| io::Error::other("复制文件失败")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bin_name_and_default_data_dir_follow_platform_rules() {
        assert_eq!(bin_name_for_platform("nexus-server", true), "nexus-server.exe");
        assert_eq!(bin_name_for_platform("nexus-server", false), "nexus-server");

        let app_bin = Path::new("/Users/dev/Applications/Nexus MCP.app/Contents/MacOS");
        assert_eq!(
            default_data_dir_for_platform("macos", app_bin, Some("/Users/dev")),
            PathBuf::from("/Users/dev")
                .join("Library")
                .join("Application Support")
                .join("nexus-mcp")
        );
        let win_bin = Path::new(r"C:\Users\dev\AppData\Local\Programs\nexus-mcp");
        assert_eq!(
            default_data_dir_for_platform("windows", win_bin, None),
            win_bin.to_path_buf()
        );
    }

    #[test]
    fn atomic_replace_via_temp_rename_replaces_content_and_changes_inode_on_unix() {
        let dir = std::env::temp_dir().join(format!(
            "nexus-tray-atomic-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src-bin");
        let dst = dir.join("dst-bin");
        fs::write(&dst, b"old-content").unwrap();
        fs::write(&src, b"new-content").unwrap();

        #[cfg(unix)]
        let old_ino = {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(&dst).unwrap().ino()
        };

        atomic_replace_via_temp_rename(&src, &dst).expect("原子替换应成功");
        assert_eq!(fs::read(&dst).unwrap(), b"new-content");

        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let new_meta = fs::metadata(&dst).unwrap();
            assert_ne!(new_meta.ino(), old_ino, "macOS/Unix 热切换必须产生新 inode");
            assert_eq!(new_meta.mode() & 0o111, 0o111, "替换后二进制应具备可执行权限");
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
