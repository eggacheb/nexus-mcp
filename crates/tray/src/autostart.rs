//! 跨平台开机自启管理：
//! - Windows：仅读写当前用户启动文件夹里的 `nexus-mcp.lnk`，不触碰系统注册表；
//! - macOS：读写 `~/Library/LaunchAgents/com.nexus-mcp.tray.plist` 并经 `launchctl bootstrap/bootout` 生效。

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(any(windows, target_os = "macos"))]
use std::process::{Command, Stdio};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const SHORTCUT_NAME: &str = "nexus-mcp.lnk";
pub const LAUNCH_AGENT_LABEL: &str = "com.nexus-mcp.tray";
pub const LAUNCH_AGENT_PLIST: &str = "com.nexus-mcp.tray.plist";
/// 开机自启附带静默参数，避免开机自动弹出浏览器面板
pub const AUTOSTART_ARGS: &str = "--minimized";

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// 生成 macOS LaunchAgents plist 内容（带 `--minimized` 与 `RunAtLoad`）。
pub fn render_launch_agent_plist(target_exe: &Path) -> String {
    let exe_escaped = xml_escape(&target_exe.to_string_lossy());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LAUNCH_AGENT_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe_escaped}</string>
    <string>{AUTOSTART_ARGS}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
</dict>
</plist>
"#
    )
}

/// 解析当前用户自启目录；允许 NEXUS_TRAY_STARTUP_DIR 覆盖以便测试隔离。
pub fn startup_dir() -> io::Result<PathBuf> {
    if let Ok(override_dir) = env::var("NEXUS_TRAY_STARTUP_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    #[cfg(windows)]
    {
        let appdata = env::var("APPDATA")
            .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "找不到 APPDATA 环境变量"))?;
        Ok(PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("Startup"))
    }
    #[cfg(target_os = "macos")]
    {
        let home = env::var("HOME")
            .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "找不到 HOME 环境变量"))?;
        Ok(PathBuf::from(home).join("Library").join("LaunchAgents"))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let home = env::var("HOME")
            .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "找不到 HOME 环境变量"))?;
        Ok(PathBuf::from(home).join(".config").join("autostart"))
    }
}

pub fn shortcut_path(dir: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        dir.join(LAUNCH_AGENT_PLIST)
    } else {
        dir.join(SHORTCUT_NAME)
    }
}

pub fn is_enabled_in(dir: &Path) -> bool {
    shortcut_path(dir).exists()
}

pub fn set_enabled_in(dir: &Path, target_exe: &Path, enabled: bool) -> io::Result<()> {
    let entry = shortcut_path(dir);
    if !enabled {
        // 先删除 plist 文件，再禁用 LaunchAgent：绝不向被 launchd 托管的自身进程同步发 bootout，避免自杀
        if entry.exists() {
            fs::remove_file(&entry)?;
        }
        #[cfg(target_os = "macos")]
        if should_invoke_launchctl(dir) {
            run_launchctl_disable();
        }
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    #[cfg(windows)]
    {
        create_windows_shortcut(&entry, target_exe)
    }
    #[cfg(target_os = "macos")]
    {
        fs::write(&entry, render_launch_agent_plist(target_exe))?;
        if should_invoke_launchctl(dir) {
            run_launchctl_bootstrap(&entry);
        }
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        fs::write(&entry, render_launch_agent_plist(target_exe))
    }
}

#[cfg(target_os = "macos")]
fn should_invoke_launchctl(dir: &Path) -> bool {
    if cfg!(test) {
        return false;
    }
    if env::var("NEXUS_TRAY_STARTUP_DIR")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
    {
        return false;
    }
    env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join("Library").join("LaunchAgents") == dir)
        .unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn launchctl_domain() -> String {
    // SAFETY: getuid 无副作用且永不失败
    let uid = unsafe { libc::getuid() };
    format!("gui/{uid}")
}

#[cfg(target_os = "macos")]
fn run_launchctl_bootstrap(plist: &Path) {
    let domain = launchctl_domain();
    let service = format!("{domain}/{LAUNCH_AGENT_LABEL}");
    match Command::new("launchctl")
        .args(["enable", &service])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(st) if st.success() => {}
        Ok(st) => eprintln!("[nexus-tray] launchctl enable 退出码非零: {st}"),
        Err(err) => eprintln!("[nexus-tray] 执行 launchctl enable 失败: {err}"),
    }
    match Command::new("launchctl")
        .args(["bootstrap", &domain])
        .arg(plist)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(st) if st.success() => {}
        Ok(st) => eprintln!("[nexus-tray] launchctl bootstrap 退出码非零: {st}"),
        Err(err) => eprintln!("[nexus-tray] 执行 launchctl bootstrap 失败: {err}"),
    }
}

#[cfg(target_os = "macos")]
fn run_launchctl_disable() {
    let service = format!("{}/{LAUNCH_AGENT_LABEL}", launchctl_domain());
    match Command::new("launchctl")
        .args(["disable", &service])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(st) if st.success() => {}
        Ok(st) => eprintln!("[nexus-tray] launchctl disable 退出码非零: {st}"),
        Err(err) => eprintln!("[nexus-tray] 执行 launchctl disable 失败: {err}"),
    }
}

#[cfg(windows)]
fn escape_ps_single(s: &str) -> String {
    s.replace('\'', "''")
}

#[cfg(windows)]
fn create_windows_shortcut(lnk: &Path, target_exe: &Path) -> io::Result<()> {
    let lnk_str = escape_ps_single(&lnk.to_string_lossy());
    let target_str = escape_ps_single(&target_exe.to_string_lossy());
    let workdir = target_exe
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let workdir_str = escape_ps_single(&workdir);

    let script = format!(
        "$ws = New-Object -ComObject WScript.Shell; \
         $sc = $ws.CreateShortcut('{lnk_str}'); \
         $sc.TargetPath = '{target_str}'; \
         $sc.Arguments = '{AUTOSTART_ARGS}'; \
         $sc.WorkingDirectory = '{workdir_str}'; \
         $sc.Save()"
    );

    let run = |exe: &str| {
        Command::new(exe)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                &script,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .output()
    };

    let output = match run("pwsh.exe") {
        Ok(out) if out.status.success() => out,
        Ok(_) => run("powershell.exe")?,
        Err(err) if err.kind() == io::ErrorKind::NotFound => run("powershell.exe")?,
        Err(err) => return Err(err),
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(format!("创建快捷方式失败: {}", stderr.trim())));
    }
    if !lnk.exists() {
        return Err(io::Error::other("快捷方式创建命令成功但未生成 .lnk 文件"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_autostart_creates_and_removes_entry_in_temp_dir() {
        let dir = env::temp_dir().join(format!(
            "nexus-tray-startup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let fake_exe = dir.join(crate::platform::bin_name("nexus-mcp"));
        fs::write(&fake_exe, b"stub").unwrap();

        assert!(!is_enabled_in(&dir));
        set_enabled_in(&dir, &fake_exe, true).expect("应成功创建自启项");
        assert!(is_enabled_in(&dir));
        let entry = shortcut_path(&dir);
        assert!(entry.metadata().unwrap().len() > 0);

        #[cfg(windows)]
        {
            let lnk_str = escape_ps_single(&entry.to_string_lossy());
            let read_script = format!(
                "$ws = New-Object -ComObject WScript.Shell; \
                 Write-Output $ws.CreateShortcut('{lnk_str}').Arguments"
            );
            let out = match Command::new("pwsh.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", &read_script])
                .output()
            {
                Ok(out) if out.status.success() => out,
                _ => Command::new("powershell.exe")
                    .args(["-NoProfile", "-NonInteractive", "-Command", &read_script])
                    .output()
                    .expect("读取快捷方式参数"),
            };
            assert!(out.status.success());
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), AUTOSTART_ARGS);
        }

        #[cfg(target_os = "macos")]
        {
            let content = fs::read_to_string(&entry).unwrap();
            assert!(content.contains(LAUNCH_AGENT_LABEL));
            assert!(content.contains(AUTOSTART_ARGS));
            assert!(content.contains("<key>RunAtLoad</key>"));
        }

        set_enabled_in(&dir, &fake_exe, false).expect("应成功删除自启项");
        assert!(!is_enabled_in(&dir));

        // 幂等删除不报错
        set_enabled_in(&dir, &fake_exe, false).expect("重复关闭不应报错");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn render_launch_agent_plist_contains_label_minimized_and_run_at_load() {
        let plist = render_launch_agent_plist(Path::new(
            "/Users/dev/Applications/Nexus MCP.app/Contents/MacOS/nexus-mcp",
        ));
        assert!(plist.contains("<string>com.nexus-mcp.tray</string>"));
        assert!(plist.contains("<string>--minimized</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>"));
        assert!(plist.contains("<true/>"));
        assert!(plist.contains("Nexus MCP.app/Contents/MacOS/nexus-mcp"));
    }
}
