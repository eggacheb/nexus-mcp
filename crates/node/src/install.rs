//! `nexus-node` 零门槛安装、局域网 UDP 自动发现、剪贴板自动识码与无黑框后台常驻/开机自启管理。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::{NodeCredentials, save_node_credentials};

pub use crate::lan_knock::{
    DISCOVERY_PORT, DISCOVERY_REQ_MAGIC, DISCOVERY_RES_MAGIC, confirm_auto_discovered_target,
    detect_pair_code_from_clipboard, discover_lan_hub, discover_lan_hub_on_port,
    extract_pair_code_from_text, prompt_interactive_pair_input,
};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn canonical_node_home_dir() -> PathBuf {
    if let Ok(ov) = std::env::var("NEXUS_NODE_HOME")
        && !ov.trim().is_empty()
    {
        return PathBuf::from(ov.trim());
    }
    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA")
            && !local.trim().is_empty()
        {
            return PathBuf::from(local).join("nexus-mcp-node");
        }
        if let Ok(up) = std::env::var("USERPROFILE")
            && !up.trim().is_empty()
        {
            return PathBuf::from(up)
                .join("AppData")
                .join("Local")
                .join("nexus-mcp-node");
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME")
            && !home.trim().is_empty()
        {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("nexus-mcp-node");
        }
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        if let Ok(home) = std::env::var("HOME")
            && !home.trim().is_empty()
        {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("nexus-mcp-node");
        }
    }
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".nexus-mcp-node")
}

pub fn canonical_node_bin_path() -> PathBuf {
    let name = if cfg!(windows) {
        "nexus-node.exe"
    } else {
        "nexus-node"
    };
    canonical_node_home_dir().join(name)
}

pub fn canonical_node_config_path() -> PathBuf {
    canonical_node_home_dir().join("node.json")
}

pub fn canonical_node_pid_path() -> PathBuf {
    canonical_node_home_dir().join("node.pid")
}

pub fn write_daemon_pid_file(pid_path: &Path) {
    if let Some(parent) = pid_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(pid_path, format!("{}\n", std::process::id()));
}

/// 校验给定 PID 是否确属 `nexus-node` / `nexus-server`，防止系统重启后 PID 复用误杀无关进程。
fn is_nexus_node_pid(pid: u32) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let filter = format!("PID eq {pid}");
        let Ok(out) = Command::new("tasklist")
            .args(["/FI", &filter, "/FO", "CSV", "/NH"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        else {
            return false;
        };
        let s = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
        s.contains("nexus-node") || s.contains("nexus-server")
    }
    #[cfg(not(windows))]
    {
        let Ok(out) = Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "comm="])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
        else {
            return false;
        };
        let s = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
        s.contains("nexus-node") || s.contains("nexus-server")
    }
}

pub fn stop_existing_daemon_by_pid_file(pid_path: &Path) {
    let Ok(raw) = fs::read_to_string(pid_path) else {
        return;
    };
    let Ok(pid) = raw.trim().parse::<u32>() else {
        let _ = fs::remove_file(pid_path);
        return;
    };
    if pid == 0 || pid == std::process::id() || !is_nexus_node_pid(pid) {
        let _ = fs::remove_file(pid_path);
        return;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = fs::remove_file(pid_path);
    std::thread::sleep(Duration::from_millis(250));
}

/// 按 `systemd.syntax(7)` 规范转义双引号参数内的路径特殊字符（`\`、`"`、`%`、换行/控制字符），
/// 防止 specifier 展开或配置注入。
pub fn escape_systemd_quoted_arg(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 8);
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str(r#"\""#),
            '%' => out.push_str("%%"),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            '\t' => out.push_str(r"\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

pub fn render_systemd_user_unit(target_bin: &Path, target_cfg: &Path, home: &Path) -> String {
    let bin_esc = escape_systemd_quoted_arg(&target_bin.to_string_lossy());
    let cfg_esc = escape_systemd_quoted_arg(&target_cfg.to_string_lossy());
    let home_esc = escape_systemd_quoted_arg(&home.to_string_lossy());
    format!(
        "[Unit]\nDescription=Nexus MCP Pure Rust Node Agent\nAfter=network-online.target\n\n[Service]\nExecStart=\"{bin_esc}\" --daemon --config \"{cfg_esc}\"\nWorkingDirectory=\"{home_esc}\"\nRestart=always\nRestartSec=3\n\n[Install]\nWantedBy=default.target\n"
    )
}

#[cfg(target_os = "macos")]
fn xml_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Windows 登录自启或终端运行 `--daemon` 时：若尚未处于无窗口后台态（`NEXUS_DAEMON_BG != "1"`），
/// 以纯 `CREATE_NO_WINDOW` 自举拉起无窗口后台子进程并立刻退出父进程，彻底消除开机自启黑框。
#[cfg(windows)]
pub fn maybe_detach_windows_daemon(args: &[String]) -> Result<bool, String> {
    use std::os::windows::process::CommandExt;
    if std::env::var("NEXUS_DAEMON_BG").ok().as_deref() == Some("1") {
        return Ok(false);
    }
    let exe = std::env::current_exe().map_err(|e| format!("获取当前程序路径失败: {e}"))?;
    Command::new(&exe)
        .args(args)
        .env("NEXUS_DAEMON_BG", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("后台无窗口自举启动失败: {e}"))?;
    Ok(true)
}

fn replace_binary_atomic(src: &Path, dst: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let tmp = dst.with_extension(format!("tmp.{}", std::process::id()));
        fs::copy(src, &tmp).map_err(|e| format!("写入临时二进制失败 ({}): {e}", tmp.display()))?;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755));
        if let Err(e) = fs::rename(&tmp, dst) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("原子替换节点二进制失败 ({}): {e}", dst.display()));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let mut last_err = String::new();
        for _ in 0..8 {
            match fs::copy(src, dst) {
                Ok(_) => return Ok(()),
                Err(e) => {
                    last_err = e.to_string();
                    std::thread::sleep(Duration::from_millis(120));
                }
            }
        }
        Err(format!("复制节点程序到 {} 失败: {last_err}", dst.display()))
    }
}

pub fn install_and_start_daemon(creds: &NodeCredentials) -> Result<PathBuf, String> {
    let home = canonical_node_home_dir();
    fs::create_dir_all(&home).map_err(|e| format!("创建节点常驻目录失败 ({}): {e}", home.display()))?;

    let target_bin = canonical_node_bin_path();
    let target_cfg = canonical_node_config_path();
    let pid_file = canonical_node_pid_path();

    // 1. 先停掉平台级守护服务（避免 KeepAlive / Restart=always 抢拉旧进程），再清理残留 PID
    #[cfg(target_os = "macos")]
    {
        let plist_path = std::env::var("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("Library")
            .join("LaunchAgents")
            .join("com.nexus-mcp.node.plist");
        if plist_path.exists() {
            let _ = Command::new("launchctl")
                .args(["unload", &plist_path.to_string_lossy()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = Command::new("systemctl")
            .args(["--user", "stop", "nexus-node.service"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    stop_existing_daemon_by_pid_file(&pid_file);

    // 2. 原子替换可执行文件到标准常驻路径（防 Linux ETXTBSY 与 macOS arm64 签名缓存崩溃）
    let current_exe = std::env::current_exe().map_err(|e| format!("获取当前程序路径失败: {e}"))?;
    let same_path = current_exe
        .canonicalize()
        .ok()
        .zip(target_bin.canonicalize().ok())
        .is_some_and(|(a, b)| a == b);
    if !same_path {
        replace_binary_atomic(&current_exe, &target_bin)?;
    }

    // 3. 写入 0600 权限的节点长效凭证 node.json
    save_node_credentials(&target_cfg, creds)?;

    // 4. 按平台注册开机自启并无黑框拉起后台守护进程（由守护子进程自身写入 node.pid）
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // 使用 powershell -WindowStyle Hidden Start-Process -WindowStyle Hidden 作为登录自启跳板，
        // 叠加子进程自身 NEXUS_DAEMON_BG=1 CREATE_NO_WINDOW 双保险，确保开机登录 0 毫秒零闪烁无黑框；
        // 用 [char]34 为 --config 路径补双引号，避免 Windows 用户名含空格时参数被拆断。
        let bin_esc = target_bin.to_string_lossy().replace('\'', "''");
        let cfg_esc = target_cfg.to_string_lossy().replace('\'', "''");
        let run_cmd = format!(
            "powershell.exe -NoProfile -NonInteractive -WindowStyle Hidden -Command \"Start-Process -WindowStyle Hidden -FilePath '{bin_esc}' -ArgumentList @('--daemon','--config',([char]34+'{cfg_esc}'+[char]34))\""
        );
        let _ = Command::new("reg.exe")
            .args([
                "add",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                "/v",
                "NexusMcpNode",
                "/t",
                "REG_SZ",
                "/d",
                &run_cmd,
                "/f",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();

        Command::new(&target_bin)
            .args(["--daemon", "--config", &target_cfg.to_string_lossy()])
            .env("NEXUS_DAEMON_BG", "1")
            .current_dir(&home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("拉起后台常驻节点进程失败: {e}"))?;
    }

    #[cfg(target_os = "macos")]
    {
        let launch_agents = std::env::var("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("Library")
            .join("LaunchAgents");
        let _ = fs::create_dir_all(&launch_agents);
        let plist_path = launch_agents.join("com.nexus-mcp.node.plist");
        let log_out = home.join("node.log");
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>com.nexus-mcp.node</string>
  <key>ProgramArguments</key>
  <array>
    <string>{}</string>
    <string>--daemon</string>
    <string>--config</string>
    <string>{}</string>
  </array>
  <key>WorkingDirectory</key>
  <string>{}</string>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>StandardErrorPath</key>
  <string>{}</string>
</dict>
</plist>
"#,
            xml_escape(&target_bin.to_string_lossy()),
            xml_escape(&target_cfg.to_string_lossy()),
            xml_escape(&home.to_string_lossy()),
            xml_escape(&log_out.to_string_lossy())
        );
        let _ = fs::write(&plist_path, plist);
        let loaded = Command::new("launchctl")
            .args(["load", "-w", &plist_path.to_string_lossy()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !loaded {
            Command::new(&target_bin)
                .args(["--daemon", "--config", &target_cfg.to_string_lossy()])
                .current_dir(&home)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("拉起后台节点失败: {e}"))?;
        }
    }

    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let systemd_dir = std::env::var("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(".config")
            .join("systemd")
            .join("user");
        let _ = fs::create_dir_all(&systemd_dir);
        let unit_path = systemd_dir.join("nexus-node.service");
        let unit = render_systemd_user_unit(&target_bin, &target_cfg, &home);
        let _ = fs::write(&unit_path, unit);
        let _ = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let enabled = Command::new("systemctl")
            .args(["--user", "enable", "nexus-node.service"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
            && Command::new("systemctl")
                .args(["--user", "restart", "nexus-node.service"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
        if !enabled {
            use std::os::unix::process::CommandExt;
            let mut cmd = Command::new(&target_bin);
            cmd.args(["--daemon", "--config", &target_cfg.to_string_lossy()])
                .current_dir(&home)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0);
            cmd.spawn()
                .map_err(|e| format!("拉起后台常驻节点失败: {e}"))?;
        }
    }

    Ok(home)
}

pub fn uninstall_daemon() -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("reg.exe")
            .args([
                "delete",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                "/v",
                "NexusMcpNode",
                "/f",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    #[cfg(target_os = "macos")]
    {
        let plist_path = std::env::var("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("Library")
            .join("LaunchAgents")
            .join("com.nexus-mcp.node.plist");
        if plist_path.exists() {
            let _ = Command::new("launchctl")
                .args(["unload", "-w", &plist_path.to_string_lossy()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = fs::remove_file(&plist_path);
        }
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = Command::new("systemctl")
            .args(["--user", "disable", "--now", "nexus-node.service"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let unit_path = std::env::var("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(".config")
            .join("systemd")
            .join("user")
            .join("nexus-node.service");
        let _ = fs::remove_file(unit_path);
    }

    stop_existing_daemon_by_pid_file(&canonical_node_pid_path());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systemd_unit_escaping_handles_backslashes_quotes_percent_and_control_chars() {
        let escaped = escape_systemd_quoted_arg("/opt/a\\b \"100%\"\n\r\t\x07dir");
        assert_eq!(escaped, r#"/opt/a\\b \"100%%\"\n\r\t\x07dir"#);

        let unit = render_systemd_user_unit(
            Path::new("/home/u%1/a\"b/nexus-node"),
            Path::new("/home/u%1/a\\b/node.json"),
            Path::new("/home/u%1/dir"),
        );
        assert!(unit.contains(r#"ExecStart="/home/u%%1/a\"b/nexus-node" --daemon --config "/home/u%%1/a\\b/node.json""#));
        assert!(unit.contains(r#"WorkingDirectory="/home/u%%1/dir""#));
    }
}
