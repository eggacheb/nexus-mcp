//! `nexus-node` 零门槛安装、局域网 UDP 自动发现、剪贴板自动识码与无黑框后台常驻/开机自启管理。

use std::fs;
use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use nexus_executor::wire::decode_pair_code;
use serde_json::Value;

use crate::{NodeCredentials, save_node_credentials};

pub const DISCOVERY_PORT: u16 = 8789;
pub const DISCOVERY_REQ_MAGIC: &[u8] = b"NEXUS_NODE_DISCOVER_V1";
pub const DISCOVERY_RES_MAGIC: &str = "NEXUS_HUB_HERE_V1";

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

pub fn discover_lan_hub(timeout: Duration) -> Option<String> {
    discover_lan_hub_on_port(DISCOVERY_PORT, timeout)
}

pub fn discover_lan_hub_on_port(port: u16, timeout: Duration) -> Option<String> {
    let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    let _ = sock.set_broadcast(true);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));

    let targets = [
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::BROADCAST, port)),
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)),
    ];

    let started = Instant::now();
    let mut buf = [0u8; 1024];
    let mut sent_rounds = 0;

    while started.elapsed() < timeout {
        if sent_rounds < 2 {
            for addr in &targets {
                let _ = sock.send_to(DISCOVERY_REQ_MAGIC, addr);
            }
            sent_rounds += 1;
        }
        if let Ok((n, peer)) = sock.recv_from(&mut buf)
            && let Ok(val) = serde_json::from_slice::<Value>(&buf[..n])
            && val.get("magic").and_then(Value::as_str) == Some(DISCOVERY_RES_MAGIC)
            && let Some(mcp_port) = val.get("port").and_then(Value::as_u64)
            && (1..=65535).contains(&mcp_port)
        {
            let host = match peer.ip() {
                std::net::IpAddr::V4(v4) => v4.to_string(),
                std::net::IpAddr::V6(v6) => format!("[{v6}]"),
            };
            return Some(format!("http://{host}:{mcp_port}"));
        }
    }
    None
}

pub fn extract_pair_code_from_text(raw: &str) -> Option<String> {
    for token in raw.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>')) {
        let trimmed = token.trim();
        if trimmed.starts_with("nxp1_") && trimmed.len() >= 20 && decode_pair_code(trimmed).is_ok() {
            return Some(trimmed.to_string());
        }
    }
    None
}

pub fn detect_pair_code_from_clipboard() -> Option<String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        for prog in ["powershell.exe", "pwsh.exe"] {
            let out = Command::new(prog)
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-WindowStyle",
                    "Hidden",
                    "-Command",
                    "Get-Clipboard",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            if let Ok(o) = out
                && o.status.success()
            {
                let text = String::from_utf8_lossy(&o.stdout);
                if let Some(code) = extract_pair_code_from_text(&text) {
                    return Some(code);
                }
                break;
            }
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        let out = Command::new("/usr/bin/pbpaste")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        extract_pair_code_from_text(&String::from_utf8_lossy(&out.stdout))
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        None
    }
}

pub fn prompt_interactive_pair_input() -> Result<String, String> {
    eprintln!();
    eprintln!("========================================================");
    eprintln!("  Nexus MCP 客户端节点向导（零配置接入）");
    eprintln!("========================================================");
    eprintln!("未在剪贴板或当前局域网自动发现主控。");
    eprint!("请粘贴主控面板生成的 nxp1_ 配对码（或主控地址如 http://192.168.1.10:8787）并按回车: ");
    let _ = io::stderr().flush();

    let mut line = String::new();
    io::stdin()
        .read_line(&mut line)
        .map_err(|e| format!("读取终端输入失败: {e}"))?;
    let trimmed = line.trim().to_string();
    if trimmed.is_empty() {
        return Err("未输入配对码或主控地址，已退出。".to_string());
    }
    Ok(trimmed)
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
        // 叠加子进程自身 NEXUS_DAEMON_BG=1 CREATE_NO_WINDOW 双保险，确保开机登录 0 毫秒零闪烁无黑框！
        let bin_esc = target_bin.to_string_lossy().replace('\'', "''");
        let cfg_esc = target_cfg.to_string_lossy().replace('\'', "''");
        let run_cmd = format!(
            "powershell.exe -NoProfile -NonInteractive -WindowStyle Hidden -Command \"Start-Process -WindowStyle Hidden -FilePath '{bin_esc}' -ArgumentList '--daemon','--config','{cfg_esc}'\""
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
        let unit = format!(
            "[Unit]\nDescription=Nexus MCP Pure Rust Node Agent\nAfter=network-online.target\n\n[Service]\nExecStart=\"{}\" --daemon --config \"{}\"\nWorkingDirectory=\"{}\"\nRestart=always\nRestartSec=3\n\n[Install]\nWantedBy=default.target\n",
            target_bin.display(),
            target_cfg.display(),
            home.display()
        );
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
    use nexus_executor::wire::encode_pair_code;

    #[test]
    fn extract_pair_code_finds_valid_code_inside_dirty_clipboard_text() {
        let code = encode_pair_code("https://mcp.example.com", "ps_test_secret_123456");
        let dirty = format!("请运行以下命令接入:\r\n  irm \"https://x\" ; {code}  \n谢谢");
        assert_eq!(extract_pair_code_from_text(&dirty), Some(code));
        assert_eq!(extract_pair_code_from_text("nxp1_not_valid_base64_json"), None);
    }

    #[test]
    fn udp_lan_discovery_roundtrip_on_ephemeral_port() {
        let hub_sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = hub_sock.local_addr().unwrap().port();
        let responder = std::thread::spawn(move || {
            let mut buf = [0u8; 256];
            if let Ok((n, peer)) = hub_sock.recv_from(&mut buf)
                && &buf[..n] == DISCOVERY_REQ_MAGIC
            {
                let reply = r#"{"magic":"NEXUS_HUB_HERE_V1","port":18787,"version":"0.7.0"}"#;
                let _ = hub_sock.send_to(reply.as_bytes(), peer);
            }
        });

        let found = discover_lan_hub_on_port(port, Duration::from_secs(2));
        let _ = responder.join();
        assert_eq!(found.as_deref(), Some("http://127.0.0.1:18787"));
    }
}
