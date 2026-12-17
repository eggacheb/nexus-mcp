use std::time::Duration;
use serde_json::{Value, json};
use tokio::sync::watch;
use crate::{HubServer, HubStartOptions};
use nexus_node::{NodeAgentOptions, redeem_pair_code, run_node_agent};

const HTTP_LOCAL_TEST: &str = concat!("http:", "//127.0.0.1:");
const REMOTE_ORIGIN_TEST: &str = concat!("https:", "//desktop.nexus.example");

#[tokio::test]
async fn end_to_end_multi_node_install_dist_pairing_remote_exec_and_stream_transfer() {
    let tmp = std::env::temp_dir().join(format!(
        "nexus-hub-e2e-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let local_root = tmp.join("local-workspace");
    let remote_root = tmp.join("remote-workspace");
    std::fs::create_dir_all(&local_root).unwrap();
    std::fs::create_dir_all(&remote_root).unwrap();

    let alloc_free_port = || -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    };
    let test_mcp_port = alloc_free_port();
    let test_panel_port = alloc_free_port();

    let cfg_path = tmp.join("config.json");
    let token = "e2e_secret_master_token_1234567890";
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": local_root.to_string_lossy().replace('\\', "/"),
            "port": test_mcp_port,
            "panelPort": test_panel_port,
            "token": token,
            "ingressMode": "google",
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start(HubStartOptions {
        config_path: cfg_path.clone(),
        enable_panel: true,
        open_panel: false,
    })
    .await
    .expect("启动纯 Rust HubServer 成功");

    let mcp_port = hub.mcp_port();
    let panel_port = hub.panel_port().expect("面板端口已绑定");
    let panel_token = hub.panel_token().to_string();
    let client = reqwest::Client::new();

    // 1. 验证面板 /api/status 与托盘状态灯契约
    let st_resp: Value = client
        .get(format!("http://127.0.0.1:{panel_port}/api/status"))
        .header("Host", format!("127.0.0.1:{panel_port}"))
        .header("X-Nexus-Panel-Token", &panel_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st_resp["service"]["state"], "running");
    assert_eq!(st_resp["executor"]["state"], "up");

    for non_api_path in [
        "/",
        "/index.html",
        "/settings/nodes",
        "/jobs",
        "/dashboard",
        "/sessions/f2ac24fc",
    ] {
        let non_api_resp = client
            .get(format!("{HTTP_LOCAL_TEST}{panel_port}{non_api_path}"))
            .header("Host", format!("127.0.0.1:{panel_port}"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            non_api_resp.status(),
            404,
            "去网页化后非 API 路径 {non_api_path} 应返回 404 JSON"
        );
        let ct = non_api_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            ct.contains("application/json"),
            "非 API 路径 {non_api_path} 应返回 JSON 而不是 HTML，实际为 {ct}"
        );
        let body: Value = non_api_resp.json().await.unwrap();
        assert_eq!(
            body["error"],
            json!("本地管理接口不提供浏览器网页，请使用 Nexus MCP 桌面客户端")
        );
    }

    // 2. 面板签发一次性配对码 nxp1_...，验证公网无码访问 /node/install.ps1 回隐身 404，携有效码返回完整脚本与 SHA-256 二进制头
    let pair_resp: Value = client
        .post(format!("http://127.0.0.1:{panel_port}/api/nodes/pair-code"))
        .header("Host", format!("127.0.0.1:{panel_port}"))
        .header("Origin", format!("http://127.0.0.1:{panel_port}"))
        .header("X-Nexus-Panel-Token", &panel_token)
        .json(&json!({
            "label": "Office-Workstation",
            "hubUrl": format!("http://127.0.0.1:{mcp_port}"),
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pair_code = pair_resp["code"].as_str().unwrap();
    assert!(pair_code.starts_with("nxp1_"));
    assert!(pair_resp["installWin"].as_str().unwrap().contains("/node/install.ps1?code="));

    // 模拟经公网反代（携带 CF-Connecting-IP）无配对码访问 /node/install.ps1 -> 必须隐身 404
    let unauth_pub = client
        .get(format!("http://127.0.0.1:{mcp_port}/node/install.ps1"))
        .header("CF-Connecting-IP", "8.8.8.8")
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_pub.status(), 404);

    // 模拟经公网反代携带有效配对码访问 /node/install.ps1 -> 200 OK 且不提前消耗配对码
    let auth_ps1 = client
        .get(format!(
            "http://127.0.0.1:{mcp_port}/node/install.ps1?code={pair_code}"
        ))
        .header("CF-Connecting-IP", "8.8.8.8")
        .send()
        .await
        .unwrap();
    assert_eq!(auth_ps1.status(), 200);
    let ps1_text = auth_ps1.text().await.unwrap();
    assert!(ps1_text.contains("--install"));

    // 3. 兑换配对码并启动真实客户端节点反向连入 WebSocket
    let creds = redeem_pair_code(pair_code, None)
        .await
        .expect("客户端成功兑换配对码");
    let remote_node_id = creds.node_id.clone();

    let (node_stop_tx, node_stop_rx) = watch::channel(false);
    let node_out_dir = tmp.join("node-out");
    let node_handle = tokio::spawn(async move {
        let _ = run_node_agent(
            NodeAgentOptions {
                credentials: creds,
                output_dir: Some(node_out_dir),
            },
            node_stop_rx,
        )
        .await;
    });

    let mut online = false;
    for _ in 0..40 {
        let nodes_snap: Value = client
            .get(format!("http://127.0.0.1:{panel_port}/api/nodes"))
            .header("Host", format!("127.0.0.1:{panel_port}"))
            .header("X-Nexus-Panel-Token", &panel_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if nodes_snap["nodes"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|n| n["id"] == remote_node_id && n["online"] == true))
        {
            online = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(online, "远端客户端节点应在 2 秒内上线");

    // 4. 验证远程目录树浏览 /api/nodes/:id/browse
    let remote_root_norm = remote_root.to_string_lossy().replace('\\', "/");
    let browse_res: Value = client
        .post(format!(
            "http://127.0.0.1:{panel_port}/api/nodes/{remote_node_id}/browse"
        ))
        .header("Host", format!("127.0.0.1:{panel_port}"))
        .header("Origin", format!("http://127.0.0.1:{panel_port}"))
        .header("X-Nexus-Panel-Token", &panel_token)
        .json(&json!({ "path": remote_root_norm }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(browse_res["ok"], true);

    // 5. 在面板登记本机项目与远端节点项目
    for (tid, nid, p) in [
        (
            "local-box",
            "local",
            local_root.to_string_lossy().replace('\\', "/"),
        ),
        ("remote-box", remote_node_id.as_str(), remote_root_norm.clone()),
    ] {
        let r = client
            .post(format!("http://127.0.0.1:{panel_port}/api/targets"))
            .header("Host", format!("127.0.0.1:{panel_port}"))
            .header("Origin", format!("http://127.0.0.1:{panel_port}"))
            .header("X-Nexus-Panel-Token", &panel_token)
            .json(&json!({ "id": tid, "nodeId": nid, "path": p }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
    }

    // 6. MCP Streamable HTTP 会话初始化（验证 2025-11-25 协议协商与 serverInfo.title）、远端节点写入与跨节点零落盘流式对拷 (file_transfer)
    let init_http = client
        .post(format!("http://127.0.0.1:{mcp_port}/mcp"))
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "e2e-rust-client", "version": "1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(init_http.status(), 200);
    let sid = init_http
        .headers()
        .get("mcp-session-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let init_json: Value = init_http.json().await.unwrap();
    assert_eq!(init_json["result"]["protocolVersion"], json!("2025-11-25"));
    assert_eq!(
        init_json["result"]["serverInfo"]["title"],
        json!("Nexus MCP Workspace Hub")
    );
    assert!(
        init_json["result"]["instructions"]
            .as_str()
            .is_some_and(|s| s.contains("Provides authenticated, sandboxed access"))
    );

    let payload_text = "Pure-Rust-Multi-Node-Stream-Pipe-OK!\n".repeat(7000);
    let write_rpc: Value = client
        .post(format!("http://127.0.0.1:{mcp_port}/mcp"))
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("mcp-session-id", &sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "write",
                "arguments": {
                    "target_id": "remote-box",
                    "path": "artifact.txt",
                    "content": payload_text,
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(write_rpc["result"]["isError"], json!(true));

    let transfer_rpc: Value = client
        .post(format!("http://127.0.0.1:{mcp_port}/mcp"))
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("mcp-session-id", &sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "file_transfer",
                "arguments": {
                    "src_target_id": "remote-box",
                    "src_path": "artifact.txt",
                    "dst_target_id": "local-box",
                    "dst_path": "copied/artifact.txt"
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(
        transfer_rpc["result"]["isError"],
        json!(true),
        "file_transfer (remote -> local) 失败: {transfer_rpc}"
    );

    let landed = std::fs::read_to_string(local_root.join("copied").join("artifact.txt"))
        .expect("本机应收到完整流式传输文件");
    assert_eq!(landed.len(), payload_text.len());
    assert_eq!(landed, payload_text);

    // 反向验证 local-box -> remote-box 零落盘下行流式写入与 SHA-256 校验
    let reverse_rpc: Value = client
        .post(format!("http://127.0.0.1:{mcp_port}/mcp"))
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("mcp-session-id", &sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "file_transfer",
                "arguments": {
                    "src_target_id": "local-box",
                    "src_path": "copied/artifact.txt",
                    "dst_target_id": "remote-box",
                    "dst_path": "roundtrip/back.txt"
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(
        reverse_rpc["result"]["isError"],
        json!(true),
        "file_transfer (local -> remote) 失败: {reverse_rpc}"
    );
    let back_landed = std::fs::read_to_string(remote_root.join("roundtrip").join("back.txt"))
        .expect("远端节点应收到完整流式回传文件");
    assert_eq!(back_landed, payload_text);

    // 7. 验证子代理并发会话 target_bind 元数据与跨节点后台进程面板接口 (/api/jobs, /output, /kill)
    let sub_init = client
        .post(format!("http://127.0.0.1:{mcp_port}/mcp"))
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "e2e-subagent-worker", "version": "1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(sub_init.status(), 200);
    let sub_sid = sub_init
        .headers()
        .get("mcp-session-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let bind_rpc: Value = client
        .post(format!("http://127.0.0.1:{mcp_port}/mcp"))
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("mcp-session-id", &sub_sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "target_bind",
                "arguments": {
                    "target_id": "remote-box",
                    "is_subagent": true,
                    "agent_role": "Remote Build Subagent",
                    "parent_session_id": sid,
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(bind_rpc["result"]["isError"], json!(true));

    let sess_list: Value = client
        .get(format!("http://127.0.0.1:{panel_port}/api/sessions"))
        .header("Host", format!("127.0.0.1:{panel_port}"))
        .header("X-Nexus-Panel-Token", &panel_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sub_sess = sess_list["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["sessionId"].as_str() == Some(sub_sid.as_str()))
        .expect("面板 /api/sessions 应包含并发子代理会话");
    assert_eq!(sub_sess["isSubagent"], json!(true));
    assert_eq!(sub_sess["agentRole"], json!("Remote Build Subagent"));
    assert_eq!(sub_sess["parentSessionId"], json!(sid));
    assert!(sub_sess["createdAt"].as_u64().unwrap_or(0) > 1_700_000_000_000);

    let job_rpc: Value = client
        .post(format!("http://127.0.0.1:{mcp_port}/mcp"))
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("mcp-session-id", &sub_sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "job_start",
                "arguments": {
                    "command": "echo remote-bg-live-stream && sleep 15"
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(
        job_rpc["result"]["isError"],
        json!(true),
        "远端节点 job_start 失败: {job_rpc}"
    );

    let expected_job_prefix = format!("{remote_node_id}:job-");
    let mut found_job_id = String::new();
    let mut streamed_out = String::new();
    for _ in 0..40 {
        let jobs_snap: Value = client
            .get(format!("http://127.0.0.1:{panel_port}/api/jobs"))
            .header("Host", format!("127.0.0.1:{panel_port}"))
            .header("X-Nexus-Panel-Token", &panel_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(j) = jobs_snap["jobs"].as_array().and_then(|arr| {
            arr.iter().find(|item| {
                item["jobId"]
                    .as_str()
                    .is_some_and(|id| id.starts_with(&expected_job_prefix))
            })
        }) {
            let jid = j["jobId"].as_str().unwrap().to_string();
            assert_eq!(j["nodeId"], json!(remote_node_id));
            assert_eq!(j["targetId"], json!("remote-box"));
            assert_eq!(j["sessionId"], json!(sub_sid));
            assert_eq!(j["origin"], json!("job_start"));
            assert!(j["pid"].as_u64().unwrap_or(0) > 0);
            assert!(j["startedAtMs"].as_u64().unwrap_or(0) > 1_700_000_000_000);

            let encoded_jid = jid.replace(':', "%3A");
            let out_snap: Value = client
                .get(format!(
                    "http://127.0.0.1:{panel_port}/api/jobs/{encoded_jid}/output?offset=0"
                ))
                .header("Host", format!("127.0.0.1:{panel_port}"))
                .header("X-Nexus-Panel-Token", &panel_token)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            let text = out_snap["output"].as_str().unwrap_or("");
            if text.contains("remote-bg-live-stream") {
                found_job_id = jid;
                streamed_out = text.to_string();
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(
        !found_job_id.is_empty() && streamed_out.contains("remote-bg-live-stream"),
        "面板 /api/jobs 与 /output 应实时汇总远端节点后台进程输出"
    );

    let encoded_jid = found_job_id.replace(':', "%3A");
    let kill_snap: Value = client
        .post(format!(
            "http://127.0.0.1:{panel_port}/api/jobs/{encoded_jid}/kill"
        ))
        .header("Host", format!("127.0.0.1:{panel_port}"))
        .header("Origin", format!("http://127.0.0.1:{panel_port}"))
        .header("X-Nexus-Panel-Token", &panel_token)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(kill_snap["ok"], json!(true));
    assert_eq!(kill_snap["killed"], json!(true));
    assert_eq!(kill_snap["terminatedReason"], json!("killed"));

    let _ = node_stop_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(2), node_handle).await;
    hub.shutdown(true).await;
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn web_free_panel_404_and_main_port_bearer_management_api() {
    let tmp = std::env::temp_dir().join(format!(
        "nexus-hub-remote-api-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let workspace = tmp.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();

    let alloc_free_port = || -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    };
    let test_mcp_port = alloc_free_port();
    let test_panel_port = alloc_free_port();
    let token = "remote_client_bearer_secret_token_2026";
    let cfg_path = tmp.join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": workspace.to_string_lossy().replace('\\', "/"),
            "port": test_mcp_port,
            "panelPort": test_panel_port,
            "token": token,
            "ingressMode": "google",
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start(HubStartOptions {
        config_path: cfg_path.clone(),
        enable_panel: true,
        open_panel: false,
    })
    .await
    .expect("启动 HubServer 成功");

    let mcp_port = hub.mcp_port();
    let panel_port = hub.panel_port().expect("本地管理端口已绑定");
    let client = reqwest::Client::new();

    // 1. 访问本地管理端口根路径应返回 404 JSON 而非 HTML
    let root_resp = client
        .get(format!("{HTTP_LOCAL_TEST}{panel_port}/"))
        .header("Host", format!("127.0.0.1:{panel_port}"))
        .send()
        .await
        .unwrap();
    assert_eq!(root_resp.status(), 404);
    let root_ct = root_resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(root_ct.contains("application/json"));
    let root_body: Value = root_resp.json().await.unwrap();
    assert_eq!(
        root_body["error"],
        json!("本地管理接口不提供浏览器网页，请使用 Nexus MCP 桌面客户端")
    );

    // 2. 主 MCP 端口 /api/status 无 Bearer Token -> 401 JSON
    let no_auth = client
        .get(format!("{HTTP_LOCAL_TEST}{mcp_port}/api/status"))
        .send()
        .await
        .unwrap();
    assert_eq!(no_auth.status(), 401);
    let no_auth_body: Value = no_auth.json().await.unwrap();
    assert!(no_auth_body["error"].as_str().is_some());

    // 3. 主 MCP 端口 /api/status 错误 Bearer Token -> 401 JSON
    let bad_auth = client
        .get(format!("{HTTP_LOCAL_TEST}{mcp_port}/api/status"))
        .header("Authorization", "Bearer wrong_token_value")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_auth.status(), 401);

    // 4. 主 MCP 端口 /api/status 正确 Bearer Token（模拟远程公网客户端非本机 Host/Origin）-> 200 有效状态数据
    let ok_auth = client
        .get(format!("{HTTP_LOCAL_TEST}{mcp_port}/api/status"))
        .header("Authorization", format!("Bearer {token}"))
        .header("CF-Connecting-IP", "8.8.8.8")
        .header("Host", "remote-hub.example.com")
        .header("Origin", REMOTE_ORIGIN_TEST)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_auth.status(), 200);
    let st_json: Value = ok_auth.json().await.unwrap();
    assert_eq!(st_json["service"]["state"], json!("running"));
    assert_eq!(st_json["service"]["port"], json!(mcp_port));
    assert_eq!(st_json["executor"]["state"], json!("up"));

    // 5. 主 MCP 端口写接口：保留 Content-Type 校验（非 JSON -> 415），通过后允许远程 Host/Origin 写入
    let bad_ct = client
        .post(format!("{HTTP_LOCAL_TEST}{mcp_port}/api/settings"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Host", "remote-hub.example.com")
        .header("Origin", REMOTE_ORIGIN_TEST)
        .header("Content-Type", "text/plain")
        .body("not-json")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_ct.status(), 415);

    let ok_write = client
        .post(format!("{HTTP_LOCAL_TEST}{mcp_port}/api/settings"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Host", "remote-hub.example.com")
        .header("Origin", REMOTE_ORIGIN_TEST)
        .json(&json!({ "logRetentionDays": 10 }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_write.status(), 200);
    let write_body: Value = ok_write.json().await.unwrap();
    assert_eq!(write_body["settings"]["logRetentionDays"], json!(10));

    hub.shutdown(false).await;

    // 6. config.token 为空时，纯服务端主端口 /api/status 一律返回 401
    let empty_tok_mcp_port = alloc_free_port();
    let empty_cfg_path = tmp.join("config-empty-token.json");
    std::fs::write(
        &empty_cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": workspace.to_string_lossy().replace('\\', "/"),
            "port": empty_tok_mcp_port,
            "panelPort": alloc_free_port(),
            "token": "",
            "ingressMode": "any",
        }))
        .unwrap(),
    )
    .unwrap();

    let mut empty_hub = HubServer::start(HubStartOptions {
        config_path: empty_cfg_path,
        enable_panel: false,
        open_panel: false,
    })
    .await
    .expect("启动空 token 纯服务端 HubServer 成功");

    let empty_port = empty_hub.mcp_port();
    let empty_auth_resp = client
        .get(format!("{HTTP_LOCAL_TEST}{empty_port}/api/status"))
        .header("Authorization", "Bearer anything")
        .send()
        .await
        .unwrap();
    assert_eq!(empty_auth_resp.status(), 401);

    empty_hub.shutdown(false).await;
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn local_panel_requires_token_and_rejects_unauthenticated_requests() {
    let tmp = std::env::temp_dir().join(format!(
        "nexus-hub-panel-auth-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let workspace = tmp.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();

    let alloc_free_port = || -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    };
    let test_mcp_port = alloc_free_port();
    let test_panel_port = alloc_free_port();
    let master_token = "panel_auth_master_token_secret_2026";
    let cfg_path = tmp.join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": workspace.to_string_lossy().replace('\\', "/"),
            "port": test_mcp_port,
            "panelPort": test_panel_port,
            "token": master_token,
            "ingressMode": "any",
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start(HubStartOptions {
        config_path: cfg_path,
        enable_panel: true,
        open_panel: false,
    })
    .await
    .expect("启动 HubServer 成功");

    let panel_port = hub.panel_port().expect("本地管理端口已绑定");
    let panel_token = hub.panel_token().to_string();
    assert_eq!(panel_token.len(), 64, "local_panel_token 应为 256-bit 十六进制字符串");
    assert!(panel_token.chars().all(|c| c.is_ascii_hexdigit()));

    // 校验 .panel-token 已原子落盘且内容一致
    let disk_token = crate::panel::read_panel_token_file(&tmp).expect(".panel-token 应已写入 data_dir");
    assert_eq!(disk_token, panel_token);

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let panel_host = format!("127.0.0.1:{panel_port}");
    let panel_origin = format!("{HTTP_LOCAL_TEST}{panel_port}");

    // 1. 未携带 X-Nexus-Panel-Token 的本机请求一律返回 401
    let unauth_creds = client
        .get(format!("{panel_origin}/api/credentials"))
        .header("Host", &panel_host)
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_creds.status(), 401);

    let unauth_decide = client
        .post(format!("{panel_origin}/api/approvals/req_fake_123/decide"))
        .header("Host", &panel_host)
        .header("Origin", &panel_origin)
        .json(&json!({ "decision": "allow_once" }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_decide.status(), 401);

    let unauth_status = client
        .get(format!("{panel_origin}/api/status"))
        .header("Host", &panel_host)
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_status.status(), 401);

    // 2. 错误 X-Nexus-Panel-Token 返回 401
    let wrong_tok_resp = client
        .get(format!("{panel_origin}/api/credentials"))
        .header("Host", &panel_host)
        .header("X-Nexus-Panel-Token", "0".repeat(64))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_tok_resp.status(), 401);

    // 3. 正确 X-Nexus-Panel-Token 允许访问 /api/credentials、/api/status 与 /api/approvals/:id/decide
    let ok_creds = client
        .get(format!("{panel_origin}/api/credentials"))
        .header("Host", &panel_host)
        .header("X-Nexus-Panel-Token", &panel_token)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_creds.status(), 200);
    let creds_json: Value = ok_creds.json().await.unwrap();
    assert_eq!(creds_json["token"], json!(master_token));

    let ok_decide = client
        .post(format!("{panel_origin}/api/approvals/req_fake_123/decide"))
        .header("Host", &panel_host)
        .header("Origin", &panel_origin)
        .header("X-Nexus-Panel-Token", &panel_token)
        .json(&json!({ "decision": "allow_once" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        ok_decide.status(),
        404,
        "携带合法令牌应通过鉴权并由 approvals_api 返回 404（非 401）"
    );

    hub.shutdown(false).await;
    assert!(
        !tmp.join(crate::panel::PANEL_TOKEN_FILE_NAME).exists(),
        "Hub 关闭后应清理自身的 .panel-token 文件"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}
