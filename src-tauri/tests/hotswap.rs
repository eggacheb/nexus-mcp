#![cfg(feature = "local-engine")]
//! 票 04 端到端测试：托盘内无缝换核（保隧道、保护 config/oauth）与 10 秒 /health 失败自动回滚。

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use nexus_tray::hotswap::{CONTROL_FILE_NAME, ControlEndpointInfo};
use nexus_tray::http_client;
use nexus_tray::platform;

static SWAP_LOCK: Mutex<()> = Mutex::new(());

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

fn wait_for_control(dir: &Path, timeout: Duration) -> ControlEndpointInfo {
    let file = dir.join(CONTROL_FILE_NAME);
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(raw) = fs::read_to_string(&file)
            && let Ok(info) = serde_json::from_str::<ControlEndpointInfo>(&raw)
        {
            return info;
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!("等待控制文件超时: {}", file.display());
}

fn post_control(port: u16, token: &str, path: &str, body: &str) -> (u16, String) {
    let mut stream =
        TcpStream::connect(("127.0.0.1", port)).expect("连接托盘控制端口");
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Tray-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).unwrap();
    let mut raw = Vec::new();
    match stream.read_to_end(&mut raw) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::ConnectionReset => {
            let complete = raw
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .is_some_and(|sep| {
                    let head = std::str::from_utf8(&raw[..sep]).unwrap_or("");
                    let body_bytes = &raw[sep + 4..];
                    let expected = head.lines().find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        if k.eq_ignore_ascii_case("content-length") {
                            v.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    });
                    expected.is_some_and(|len| body_bytes.len() >= len)
                });
            if !complete {
                panic!("读取托盘控制响应在正文收齐前被重置: {err}");
            }
        }
        Err(err) => panic!("读取托盘控制响应失败: {err}"),
    }
    let text = String::from_utf8_lossy(&raw).to_string();
    let (head, resp_body) = text.split_once("\r\n\r\n").unwrap();
    let status: u16 = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (status, resp_body.to_string())
}

fn wait_health_contains(port: u16, needle: &str, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(resp) = http_client::get(port, "/health", Duration::from_millis(400))
            && resp.status == 200
            && resp.body.contains(needle)
        {
            return resp.body;
        }
        thread::sleep(Duration::from_millis(80));
    }
    panic!("等待 127.0.0.1:{port}/health 包含 {needle} 超时");
}

fn make_stub_server_js(mcp_port: u16, panel_port: u16, version: &str, shutdown_log: &Path) -> String {
    format!(
        r#"
const http = require("http");
const fs = require("fs");
const mcp = http.createServer((req, res) => {{
  if (req.url === "/health") {{
    res.writeHead(200, {{ "Content-Type": "application/json" }});
    res.end(JSON.stringify({{ ok: true, version: {version:?} }}));
    return;
  }}
  res.writeHead(404);
  res.end();
}});
const panel = http.createServer((req, res) => {{
  if (req.method === "POST" && req.url === "/api/shutdown") {{
    let body = "";
    req.on("data", c => body += c);
    req.on("end", () => {{
      fs.appendFileSync({shutdown_log:?}, body + "\n");
      res.writeHead(200, {{ "Content-Type": "application/json" }});
      res.end('{{"ok":true}}');
      setTimeout(() => {{
        panel.close();
        mcp.close();
        process.exit(0);
      }}, 30);
    }});
    return;
  }}
  res.writeHead(200);
  res.end("ok");
}});
mcp.listen({mcp_port}, "127.0.0.1");
panel.listen({panel_port}, "127.0.0.1");
"#,
        shutdown_log = shutdown_log.to_string_lossy(),
    )
}

#[test]
fn in_place_hotswap_upgrades_and_bad_binary_rolls_back_preserving_user_data() {
    let _lock = SWAP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = unique_temp_dir("nexus-tray-hotswap");
    let stage = dir.join("stage");
    fs::create_dir_all(&stage).unwrap();

    let ((mcp_hold, mcp_port), (panel_hold, panel_port)) = reserve_distinct_port_pair();
    let shutdown_log = dir.join("shutdown.log");

    // 预置用户敏感配置，换核与回滚全程必须字节级不变
    let config_content = format!(r#"{{"port":{mcp_port},"panelPort":{panel_port},"token":"keep-me"}}"#);
    let oauth_content = r#"{"clients":{"c1":"keep-oauth"}}"#;
    fs::write(dir.join("config.json"), &config_content).unwrap();
    fs::write(dir.join("oauth-store.json"), oauth_content).unwrap();
    fs::write(dir.join(platform::bin_name("nexus-executor")), b"exec-v1").unwrap();

    let runtime_server = dir.join("server-runtime.cjs");
    fs::write(
        &runtime_server,
        make_stub_server_js(mcp_port, panel_port, "v1", &shutdown_log),
    )
    .unwrap();

    let v2_server = stage.join("server-v2.cjs");
    fs::write(
        &v2_server,
        make_stub_server_js(mcp_port, panel_port, "v2", &shutdown_log),
    )
    .unwrap();
    let v2_exec = stage.join(platform::bin_name("nexus-executor"));
    fs::write(&v2_exec, b"exec-v2").unwrap();

    let bad_server = stage.join("server-bad.cjs");
    fs::write(&bad_server, "console.error('boom'); process.exit(42);\n").unwrap();
    let bad_exec = stage.join(platform::bin_name("nexus-executor-bad"));
    fs::write(&bad_exec, b"exec-bad").unwrap();

    let mutex_name = format!("Local\\nexus-tray-hotswap-{}", std::process::id());
    let args_json =
        serde_json::to_string(&vec![runtime_server.to_string_lossy().to_string()]).unwrap();

    drop((mcp_hold, panel_hold));

    let mut tray = Command::new(tray_bin())
        .env_remove("NEXUS_MCP_LOG_DIR")
        .env("NEXUS_ENABLE_DEV_HOTSWAP", "1")
        .env("NEXUS_TRAY_HEADLESS", "1")
        .env("NEXUS_TRAY_NO_BROWSER", "1")
        .env("NEXUS_TRAY_MUTEX", &mutex_name)
        .env("NEXUS_TRAY_MCP_PORT", mcp_port.to_string())
        .env("NEXUS_TRAY_PANEL_PORT", panel_port.to_string())
        .env("NEXUS_TRAY_SERVER_BIN", "node")
        .env("NEXUS_TRAY_SERVER_ARGS", &args_json)
        .env("NEXUS_TRAY_WORKDIR", &dir)
        .env("NEXUS_MCP_CONFIG", dir.join("config.json"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("启动托盘宿主");

    let ctrl = wait_for_control(&dir, Duration::from_secs(6));
    wait_health_contains(mcp_port, "\"v1\"", Duration::from_secs(6));

    // 鉴权检查：错误 token 被拒 403
    let (denied, _) = post_control(ctrl.port, "wrong-token", "/hotswap", "{}");
    assert_eq!(denied, 403);

    // 1) 正常无缝换核 v1 -> v2
    let swap_v2_body = serde_json::json!({
        "serverPath": v2_server.to_string_lossy(),
        "executorPath": v2_exec.to_string_lossy(),
        "delayMs": 200,
        "healthTimeoutMs": 5000,
    })
    .to_string();
    let (status, resp) = post_control(ctrl.port, &ctrl.token, "/hotswap", &swap_v2_body);
    assert_eq!(status, 202, "换核应立刻返回 202 Accepted: {resp}");
    assert!(resp.contains("\"queued\":true"));

    wait_health_contains(mcp_port, "\"v2\"", Duration::from_secs(8));
    let log_file = dir.join("logs").join("hotswap.log");
    let last_hotswap_file = dir.join("logs").join("last-hotswap.json");
    let v2_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < v2_deadline {
        if let Ok(text) = fs::read_to_string(&log_file)
            && text.contains("hotswap.success")
            && last_hotswap_file.is_file()
        {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(fs::read(dir.join(platform::bin_name("nexus-executor"))).unwrap(), b"exec-v2");
    let hs_ok: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&last_hotswap_file).unwrap()).unwrap();
    assert_eq!(hs_ok["status"], "ok");
    assert_eq!(hs_ok["mode"], "in-place");
    // 确认换核期间关停旧核传的是 includeTunnel: false（保隧道不断）
    let sd = fs::read_to_string(&shutdown_log).unwrap();
    assert!(sd.contains("\"includeTunnel\":false"));

    // 2) 投喂启动即崩溃的坏产物 -> 自动还原 .prev 回滚到 v2 并写可读日志
    let swap_bad_body = serde_json::json!({
        "serverPath": bad_server.to_string_lossy(),
        "executorPath": bad_exec.to_string_lossy(),
        "delayMs": 150,
        "healthTimeoutMs": 3000,
    })
    .to_string();
    let (bad_status, _) = post_control(ctrl.port, &ctrl.token, "/hotswap", &swap_bad_body);
    assert_eq!(bad_status, 202);

    // 等待自动回滚完成，hotswap.log 出现 rollback_done 且 last-hotswap.json 落盘为 rolled_back
    let last_hotswap_file = dir.join("logs").join("last-hotswap.json");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut rolled_back = false;
    while Instant::now() < deadline {
        let log_ok = fs::read_to_string(&log_file)
            .map(|text| text.contains("hotswap.rollback_done"))
            .unwrap_or(false);
        let json_ok = fs::read_to_string(&last_hotswap_file)
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .is_some_and(|v| v["status"] == "rolled_back");
        if log_ok && json_ok {
            rolled_back = true;
            break;
        }
        thread::sleep(Duration::from_millis(80));
    }
    assert!(rolled_back, "坏产物应触发自动回滚并记录 hotswap.log 与 last-hotswap.json");
    wait_health_contains(mcp_port, "\"v2\"", Duration::from_secs(6));
    assert_eq!(
        fs::read(dir.join(platform::bin_name("nexus-executor"))).unwrap(),
        b"exec-v2",
        "执行器也应一并回滚为 v2"
    );
    let hs_rb: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("logs").join("last-hotswap.json")).unwrap())
            .unwrap();
    assert_eq!(hs_rb["status"], "rolled_back");
    assert_eq!(hs_rb["mode"], "in-place");

    // 用户数据全程字节级不变
    assert_eq!(fs::read_to_string(dir.join("config.json")).unwrap(), config_content);
    assert_eq!(
        fs::read_to_string(dir.join("oauth-store.json")).unwrap(),
        oauth_content
    );

    // 通过 /quit 优雅关闭托盘
    let (quit_status, _) = post_control(ctrl.port, &ctrl.token, "/quit", r#"{"includeTunnel":true}"#);
    assert_eq!(quit_status, 200);
    let exit = tray.wait().expect("等待托盘退出");
    assert!(exit.success());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn control_server_show_endpoint_returns_ok_with_valid_token() {
    let _lock = SWAP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = unique_temp_dir("nexus-tray-show");
    let ((mcp_hold, mcp_port), (panel_hold, panel_port)) = reserve_distinct_port_pair();
    let shutdown_log = dir.join("shutdown.log");

    let config_content =
        format!(r#"{{"port":{mcp_port},"panelPort":{panel_port},"token":"show-test"}}"#);
    fs::write(dir.join("config.json"), &config_content).unwrap();

    let runtime_server = dir.join("server-show.cjs");
    fs::write(
        &runtime_server,
        make_stub_server_js(mcp_port, panel_port, "v1", &shutdown_log),
    )
    .unwrap();

    assert!(
        !nexus_tray::hotswap::notify_existing_instance_show(&dir),
        "控制文件尚未生成时应返回 false"
    );

    let mutex_name = format!("Local\\nexus-tray-show-{}", std::process::id());
    let args_json =
        serde_json::to_string(&vec![runtime_server.to_string_lossy().to_string()]).unwrap();

    drop((mcp_hold, panel_hold));

    let mut tray = Command::new(tray_bin())
        .env_remove("NEXUS_MCP_LOG_DIR")
        .env("NEXUS_ENABLE_DEV_HOTSWAP", "1")
        .env("NEXUS_TRAY_HEADLESS", "1")
        .env("NEXUS_TRAY_NO_BROWSER", "1")
        .env("NEXUS_TRAY_MUTEX", &mutex_name)
        .env("NEXUS_TRAY_MCP_PORT", mcp_port.to_string())
        .env("NEXUS_TRAY_PANEL_PORT", panel_port.to_string())
        .env("NEXUS_TRAY_SERVER_BIN", "node")
        .env("NEXUS_TRAY_SERVER_ARGS", &args_json)
        .env("NEXUS_TRAY_WORKDIR", &dir)
        .env("NEXUS_MCP_CONFIG", dir.join("config.json"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("启动无头托盘宿主");

    let ctrl = wait_for_control(&dir, Duration::from_secs(6));
    wait_health_contains(mcp_port, "\"v1\"", Duration::from_secs(6));

    let (denied, _) = post_control(ctrl.port, "wrong-token", "/show", "{}");
    assert_eq!(denied, 403, "错误 token 访问 POST /show 应返回 403");

    assert!(
        nexus_tray::hotswap::notify_existing_instance_show(&dir),
        "有效控制文件唤醒已运行实例应返回 true"
    );

    let (quit_status, _) =
        post_control(ctrl.port, &ctrl.token, "/quit", r#"{"includeTunnel":true}"#);
    assert_eq!(quit_status, 200);
    let exit = tray.wait().expect("等待托盘退出");
    assert!(exit.success());

    let _ = fs::remove_dir_all(&dir);
}
