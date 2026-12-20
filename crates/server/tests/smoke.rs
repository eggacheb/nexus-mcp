//! 开发态真启动集成冒烟测试：
//! 使用独立临时沙箱目录与随机端口拉起真实 `nexus-server` 二进制，
//! 端到端验证 `/health`、MCP `initialize`、`tools/list`、真实工具调用（`write`/`read`/`bash`）
//! 及旧版 `config.json` / `oauth-store.json` 零重配向后兼容，退出前彻底树杀子进程树。

use std::fs;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

fn reserve_distinct_port_pair() -> ((TcpListener, u16), (TcpListener, u16)) {
    let mcp_hold = match TcpListener::bind("0.0.0.0:0") {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            TcpListener::bind("127.0.0.1:0").expect("应能绑定随机本地回环 MCP 占位端口")
        }
        Err(e) => panic!("应能绑定随机 MCP 占位端口: {e}"),
    };
    let mcp_port = mcp_hold.local_addr().unwrap().port();
    let mut held = Vec::new();
    loop {
        let panel_hold =
            TcpListener::bind("127.0.0.1:0").expect("应能绑定随机本地回环面板占位端口");
        let panel_port = panel_hold.local_addr().unwrap().port();
        if panel_port != mcp_port {
            return ((mcp_hold, mcp_port), (panel_hold, panel_port));
        }
        held.push(panel_hold);
    }
}

fn make_temp_dir(tag: &str) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let dir = std::env::temp_dir().join(format!(
        "nexus-server-smoke-{tag}-{}-{ts}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

struct ChildTreeGuard {
    child: Option<Child>,
}

impl ChildTreeGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }
}

impl Drop for ChildTreeGuard {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let pid = child.id();
        #[cfg(windows)]
        {
            let _ = Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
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
            let _ = child.kill();
        }
        let _ = child.wait();
    }
}

#[tokio::test]
async fn dev_server_real_startup_smoke_and_legacy_config_compat() {
    let tmp = make_temp_dir("e2e");
    let workspace = tmp.join("workspace");
    fs::create_dir_all(&workspace).unwrap();

    let ((mcp_hold, mcp_port), (panel_hold, panel_port)) = reserve_distinct_port_pair();
    let token = "smoke_mcp_bearer_token_1234567890";

    // 写入旧版精简 config.json（不含新字段 remoteAdminToken / tunnelMode / historyRetentionDays）
    let cfg_path = tmp.join("config.json");
    fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": workspace.to_string_lossy().replace('\\', "/"),
            "port": mcp_port,
            "panelPort": panel_port,
            "token": token,
            "ingressMode": "any"
        }))
        .unwrap(),
    )
    .unwrap();

    // 写入旧版格式 oauth-store.json，验证零重配加载且不会触发损坏隔离备份
    let oauth_path = tmp.join("oauth-store.json");
    fs::write(
        &oauth_path,
        serde_json::to_string_pretty(&json!({
            "locked": true,
            "clients": {},
            "tokens": {},
            "codes": {}
        }))
        .unwrap(),
    )
    .unwrap();

    // 启动子进程前夕再成对释放占位端口，最小化 TOCTOU 窗口
    drop((mcp_hold, panel_hold));

    let bin = env!("CARGO_BIN_EXE_nexus-server");
    let child = Command::new(bin)
        .env_remove("NEXUS_MCP_LOG_DIR")
        .args(["--config", &cfg_path.to_string_lossy(), "--no-panel"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("应能拉起编译后的 nexus-server 二进制");
    let _guard = ChildTreeGuard::new(child);

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let base = format!("http://127.0.0.1:{mcp_port}");

    // 1. 轮询 /health 直到服务就绪
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut healthy = false;
    while Instant::now() < deadline {
        if let Ok(resp) = client.get(format!("{base}/health")).send().await
            && resp.status().is_success()
            && let Ok(body) = resp.json::<Value>().await
            && body.get("ok").and_then(Value::as_bool) == Some(true)
        {
            healthy = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    assert!(healthy, "nexus-server 未在 15 秒内通过 /health 检查");

    // 2. MCP initialize
    let init_resp = client
        .post(format!("{base}/mcp"))
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "smoke-test", "version": "1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(init_resp.status(), 200);
    let sid = init_resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .expect("initialize 必须返回 mcp-session-id")
        .to_string();

    // 3. MCP tools/list
    let list_resp = client
        .post(format!("{base}/mcp"))
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Mcp-Session-Id", &sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(list_resp.status(), 200);
    let list_json: Value = list_resp.json().await.unwrap();
    let tools = list_json["result"]["tools"]
        .as_array()
        .expect("tools/list 应返回工具数组");
    assert!(
        tools.iter().any(|t| t["name"] == "read")
            && tools.iter().any(|t| t["name"] == "write")
            && tools.iter().any(|t| t["name"] == "bash"),
        "tools/list 缺少核心内置工具"
    );

    // 4. 真实工具调用：write → read → bash
    let write_resp = client
        .post(format!("{base}/mcp"))
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Mcp-Session-Id", &sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "write",
                "arguments": {
                    "path": "hello.txt",
                    "content": "smoke_hello_world\n"
                }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(write_resp.status(), 200);
    let write_json: Value = write_resp.json().await.unwrap();
    assert_ne!(write_json["result"]["isError"].as_bool(), Some(true));

    let read_resp = client
        .post(format!("{base}/mcp"))
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Mcp-Session-Id", &sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "read",
                "arguments": { "path": "hello.txt" }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(read_resp.status(), 200);
    let read_body = read_resp.text().await.unwrap();
    assert!(
        read_body.contains("smoke_hello_world"),
        "read 应读回刚写入的内容: {read_body}"
    );

    let bash_resp = client
        .post(format!("{base}/mcp"))
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Mcp-Session-Id", &sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "bash",
                "arguments": { "command": "echo nexus_smoke_bash_ok" }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bash_resp.status(), 200);
    let bash_body = bash_resp.text().await.unwrap();
    assert!(
        bash_body.contains("nexus_smoke_bash_ok"),
        "bash 工具调用应正常返回输出: {bash_body}"
    );

    // 5. 验证旧版 oauth-store.json 零重配加载未触发 .corrupt 备份
    let has_corrupt = fs::read_dir(&tmp)
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().contains(".corrupt."));
    assert!(!has_corrupt, "合法旧版 oauth-store.json 不应触发损坏隔离");

    drop(_guard);
    let _ = fs::remove_dir_all(&tmp);
}
