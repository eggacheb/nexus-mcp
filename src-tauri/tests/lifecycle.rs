#![cfg(feature = "local-engine")]
//! 票 02 进程级无头集成测试：单实例 Mutex 拦截、无窗口拉起子进程、优雅退出与超时 Job Object 树杀兜底。

use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

static SPAWN_LOCK: Mutex<()> = Mutex::new(());

fn tray_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_nexus-mcp"))
}

fn reserve_distinct_port_pair() -> ((TcpListener, u16), (TcpListener, u16)) {
    let mcp_hold = TcpListener::bind("127.0.0.1:0").expect("绑定临时 MCP 占位端口");
    let mcp_port = mcp_hold.local_addr().unwrap().port();
    let mut held = Vec::new();
    loop {
        let panel_hold = TcpListener::bind("127.0.0.1:0").expect("绑定临时面板占位端口");
        let panel_port = panel_hold.local_addr().unwrap().port();
        if panel_port != mcp_port {
            return ((mcp_hold, mcp_port), (panel_hold, panel_port));
        }
        held.push(panel_hold);
    }
}

fn unique_temp_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "{prefix}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).expect("创建临时目录");
    dir
}

fn wait_for_file(path: &Path, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(content) = fs::read_to_string(path)
            && !content.trim().is_empty()
        {
            return content;
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!("等待文件超时: {}", path.display());
}

#[cfg(windows)]
fn is_pid_alive(pid: u32) -> bool {
    let output = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .output()
        .expect("执行 tasklist");
    let text = String::from_utf8_lossy(&output.stdout);
    text.contains(&format!("\"{pid}\""))
}

#[cfg(unix)]
fn is_pid_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(not(any(windows, unix)))]
fn is_pid_alive(_pid: u32) -> bool {
    false
}

fn wait_until_dead(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !is_pid_alive(pid) {
            return true;
        }
        thread::sleep(Duration::from_millis(60));
    }
    !is_pid_alive(pid)
}

#[test]
fn single_instance_intercepts_second_launch_and_opens_panel() {
    let _lock = SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = unique_temp_dir("nexus-tray-mutex");
    let ((_mcp_hold, mcp_port), (panel_hold, panel_port)) = reserve_distinct_port_pair();
    let stub_script = dir.join("stub-server.cjs");
    fs::write(
        &stub_script,
        format!(
            r#"
const http = require("http");
const fs = require("fs");
const srv = http.createServer((req, res) => {{
  if (req.method === "POST" && req.url === "/api/shutdown") {{
    let body = "";
    req.on("data", c => body += c);
    req.on("end", () => {{
      fs.writeFileSync({shutdown_log:?}, body);
      res.writeHead(200, {{ "Content-Type": "application/json" }});
      res.end('{{"ok":true}}');
      setTimeout(() => process.exit(0), 30);
    }});
    return;
  }}
  res.writeHead(200);
  res.end("ok");
}});
srv.listen({panel_port}, "127.0.0.1", () => {{
  fs.writeFileSync({ready_file:?}, "ready");
}});
"#,
            shutdown_log = dir.join("shutdown.json").to_string_lossy(),
            ready_file = dir.join("ready.txt").to_string_lossy(),
        ),
    )
    .unwrap();

    let mutex_name = format!("Local\\nexus-tray-test-{}", std::process::id());
    let pid_file = dir.join("child.pid");
    let show_signal_file = dir.join("show-signal.txt");
    let args_json = serde_json::to_string(&vec![stub_script.to_string_lossy().to_string()]).unwrap();

    drop((_mcp_hold, panel_hold));

    let mut first = Command::new(tray_bin())
        .env_remove("NEXUS_MCP_LOG_DIR")
        .env("NEXUS_TRAY_HEADLESS", "1")
        .env("NEXUS_TRAY_MUTEX", &mutex_name)
        .env("NEXUS_TRAY_MCP_PORT", mcp_port.to_string())
        .env("NEXUS_TRAY_PANEL_PORT", panel_port.to_string())
        .env("NEXUS_TRAY_SERVER_BIN", "node")
        .env("NEXUS_TRAY_SERVER_ARGS", &args_json)
        .env("NEXUS_TRAY_WORKDIR", &dir)
        .env("NEXUS_TRAY_CHILD_PID_FILE", &pid_file)
        .env("NEXUS_TRAY_SHOW_SIGNAL_FILE", &show_signal_file)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("启动首个托盘实例");

    let _ = wait_for_file(&dir.join("ready.txt"), Duration::from_secs(6));
    let _ = wait_for_file(
        &dir.join(nexus_tray::hotswap::CONTROL_FILE_NAME),
        Duration::from_secs(6),
    );
    let child_pid: u32 = wait_for_file(&pid_file, Duration::from_secs(3))
        .trim()
        .parse()
        .unwrap();
    assert!(is_pid_alive(child_pid), "子进程应正在运行");

    // 第二个实例应撞单实例锁，通过本地控制接口唤醒首个实例后立即退出
    let status = Command::new(tray_bin())
        .env_remove("NEXUS_MCP_LOG_DIR")
        .env("NEXUS_TRAY_HEADLESS", "1")
        .env("NEXUS_TRAY_MUTEX", &mutex_name)
        .env("NEXUS_TRAY_PANEL_PORT", panel_port.to_string())
        .env("NEXUS_TRAY_WORKDIR", &dir)
        .status()
        .expect("启动第二个托盘实例");
    assert!(status.success());
    let recorded = wait_for_file(&show_signal_file, Duration::from_secs(3));
    assert_eq!(recorded.trim(), "show");

    // 通知首个实例退出，验证走 /api/shutdown(includeTunnel: true) 优雅退出
    writeln!(first.stdin.as_mut().unwrap(), "quit").unwrap();
    let exit = first.wait().expect("等待首个实例退出");
    assert!(exit.success());
    assert!(wait_until_dead(child_pid, Duration::from_secs(5)));

    let shutdown_body = fs::read_to_string(dir.join("shutdown.json")).expect("应收到优雅关停请求");
    assert!(shutdown_body.contains("\"includeTunnel\":true"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unresponsive_server_is_tree_killed_after_timeout_without_orphans() {
    let _lock = SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = unique_temp_dir("nexus-tray-kill");
    let ((_mcp_hold, mcp_port), (panel_hold, panel_port)) = reserve_distinct_port_pair();
    let grandchild_pid_file = dir.join("grandchild.pid");
    let stub_script = dir.join("hang-server.cjs");
    // 故意不监听 panel_port，并再派生一个孙进程，验证 Job Object 树杀兜底零孤儿
    fs::write(
        &stub_script,
        format!(
            r#"
const {{ spawn }} = require("child_process");
const fs = require("fs");
const grand = spawn(process.execPath, ["-e", "setInterval(() => {{}}, 1000)"], {{ stdio: "ignore" }});
fs.writeFileSync({gc_file:?}, String(grand.pid));
setInterval(() => {{}}, 1000);
"#,
            gc_file = grandchild_pid_file.to_string_lossy(),
        ),
    )
    .unwrap();

    let mutex_name = format!("Local\\nexus-tray-kill-{}", std::process::id());
    let pid_file = dir.join("child.pid");
    let args_json = serde_json::to_string(&vec![stub_script.to_string_lossy().to_string()]).unwrap();

    drop((_mcp_hold, panel_hold));

    let mut tray = Command::new(tray_bin())
        .env_remove("NEXUS_MCP_LOG_DIR")
        .env("NEXUS_TRAY_HEADLESS", "1")
        .env("NEXUS_TRAY_MUTEX", &mutex_name)
        .env("NEXUS_TRAY_MCP_PORT", mcp_port.to_string())
        .env("NEXUS_TRAY_PANEL_PORT", panel_port.to_string())
        .env("NEXUS_TRAY_SHUTDOWN_TIMEOUT_MS", "400")
        .env("NEXUS_TRAY_SERVER_BIN", "node")
        .env("NEXUS_TRAY_SERVER_ARGS", &args_json)
        .env("NEXUS_TRAY_WORKDIR", &dir)
        .env("NEXUS_TRAY_CHILD_PID_FILE", &pid_file)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("启动托盘实例");

    let child_pid: u32 = wait_for_file(&pid_file, Duration::from_secs(5))
        .trim()
        .parse()
        .unwrap();
    let grandchild_pid: u32 = wait_for_file(&grandchild_pid_file, Duration::from_secs(5))
        .trim()
        .parse()
        .unwrap();
    assert!(is_pid_alive(child_pid));
    assert!(is_pid_alive(grandchild_pid));

    writeln!(tray.stdin.as_mut().unwrap(), "quit").unwrap();
    let exit = tray.wait().expect("等待托盘退出");
    assert!(exit.success());

    assert!(
        wait_until_dead(child_pid, Duration::from_secs(5)),
        "子进程应被树杀"
    );
    assert!(
        wait_until_dead(grandchild_pid, Duration::from_secs(5)),
        "孙进程应随 Job Object 一起被树杀，无孤儿残留"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cold_start_opens_panel_when_ready_unless_minimized() {
    let _lock = SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = unique_temp_dir("nexus-tray-autoopen");
    let ((_mcp_hold, mcp_port), (panel_hold, panel_port)) = reserve_distinct_port_pair();
    let stub_script = dir.join("stub-panel.cjs");
    fs::write(
        &stub_script,
        format!(
            r#"
const http = require("http");
const fs = require("fs");
const srv = http.createServer((req, res) => {{
  if (req.method === "POST" && req.url === "/api/shutdown") {{
    res.writeHead(200, {{ "Content-Type": "application/json" }});
    res.end('{{"ok":true}}');
    setTimeout(() => process.exit(0), 20);
    return;
  }}
  if (req.url === "/api/status") {{
    res.writeHead(200, {{ "Content-Type": "application/json" }});
    res.end('{{"service":{{"state":"running"}}}}');
    return;
  }}
  res.writeHead(200);
  res.end("ok");
}});
srv.listen({panel_port}, "127.0.0.1", () => {{
  fs.writeFileSync({ready_file:?}, "ready");
}});
"#,
            ready_file = dir.join("ready.txt").to_string_lossy(),
        ),
    )
    .unwrap();

    let args_json = serde_json::to_string(&vec![stub_script.to_string_lossy().to_string()]).unwrap();

    // 1. 普通冷启动（不带 --minimized）：管理接口就绪后发出就绪唤醒信号
    let ready_signal_cold = dir.join("ready-signal-cold.txt");
    let mutex_cold = format!("Local\\nexus-tray-cold-{}", std::process::id());
    drop((_mcp_hold, panel_hold));

    let mut cold = Command::new(tray_bin())
        .env_remove("NEXUS_MCP_LOG_DIR")
        .env("NEXUS_TRAY_HEADLESS", "1")
        .env("NEXUS_TRAY_MUTEX", &mutex_cold)
        .env("NEXUS_TRAY_MCP_PORT", mcp_port.to_string())
        .env("NEXUS_TRAY_PANEL_PORT", panel_port.to_string())
        .env("NEXUS_TRAY_SERVER_BIN", "node")
        .env("NEXUS_TRAY_SERVER_ARGS", &args_json)
        .env("NEXUS_TRAY_WORKDIR", &dir)
        .env("NEXUS_TRAY_READY_SIGNAL_FILE", &ready_signal_cold)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("启动普通冷启动托盘");

    let recorded = wait_for_file(&ready_signal_cold, Duration::from_secs(6));
    assert_eq!(recorded.trim(), "ready");
    writeln!(cold.stdin.as_mut().unwrap(), "quit").unwrap();
    assert!(cold.wait().expect("等待普通冷启动退出").success());

    // 2. 带 --minimized 启动：管理接口就绪后不触发自动唤起主窗
    let _ = fs::remove_file(dir.join("ready.txt"));
    let ((_mcp_hold2, mcp_port2), (panel_hold2, panel_port2)) = reserve_distinct_port_pair();
    let stub_script2 = dir.join("stub-panel-min.cjs");
    fs::write(
        &stub_script2,
        format!(
            r#"
const http = require("http");
const fs = require("fs");
const srv = http.createServer((req, res) => {{
  if (req.method === "POST" && req.url === "/api/shutdown") {{
    res.writeHead(200, {{ "Content-Type": "application/json" }});
    res.end('{{"ok":true}}');
    setTimeout(() => process.exit(0), 20);
    return;
  }}
  if (req.url === "/api/status") {{
    res.writeHead(200, {{ "Content-Type": "application/json" }});
    res.end('{{"service":{{"state":"running"}}}}');
    return;
  }}
  res.writeHead(200);
  res.end("ok");
}});
srv.listen({panel_port2}, "127.0.0.1", () => {{
  fs.writeFileSync({ready_file:?}, "ready");
}});
"#,
            ready_file = dir.join("ready.txt").to_string_lossy(),
        ),
    )
    .unwrap();
    let args_json2 =
        serde_json::to_string(&vec![stub_script2.to_string_lossy().to_string()]).unwrap();
    let ready_signal_min = dir.join("ready-signal-min.txt");
    let mutex_min = format!("Local\\nexus-tray-min-{}", std::process::id());
    drop((_mcp_hold2, panel_hold2));

    let mut min_proc = Command::new(tray_bin())
        .arg("--minimized")
        .env_remove("NEXUS_MCP_LOG_DIR")
        .env("NEXUS_TRAY_HEADLESS", "1")
        .env("NEXUS_TRAY_MUTEX", &mutex_min)
        .env("NEXUS_TRAY_MCP_PORT", mcp_port2.to_string())
        .env("NEXUS_TRAY_PANEL_PORT", panel_port2.to_string())
        .env("NEXUS_TRAY_SERVER_BIN", "node")
        .env("NEXUS_TRAY_SERVER_ARGS", &args_json2)
        .env("NEXUS_TRAY_WORKDIR", &dir)
        .env("NEXUS_TRAY_READY_SIGNAL_FILE", &ready_signal_min)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("启动 --minimized 托盘");

    let _ = wait_for_file(&dir.join("ready.txt"), Duration::from_secs(6));
    thread::sleep(Duration::from_millis(500));
    assert!(!ready_signal_min.exists(), "--minimized 启动不应自动唤起主窗");

    writeln!(min_proc.stdin.as_mut().unwrap(), "quit").unwrap();
    assert!(min_proc.wait().expect("等待 --minimized 退出").success());

    let _ = fs::remove_dir_all(&dir);
}
