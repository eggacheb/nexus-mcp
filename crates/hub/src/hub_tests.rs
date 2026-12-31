use std::time::Duration;
use serde_json::{Value, json};
use tokio::sync::watch;
use crate::{HubServer, HubStartOptions};
use nexus_node::{NodeAgentOptions, redeem_pair_code_with_server, run_node_agent};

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

    let (mcp_listener, test_mcp_port, panel_listener, test_panel_port) =
        HubServer::bind_test_port_pair(true).await;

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

    let mut hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_path.clone(),
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        mcp_listener,
        Some(panel_listener),
    )
    .await
    .expect("启动纯 Rust HubServer 成功");

    let mcp_port = hub.mcp_port();
    let panel_port = hub.panel_port().expect("面板端口已绑定");
    let panel_token = hub.panel_token().to_string();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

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
    assert_eq!(pair_code.len(), 9);
    assert_eq!(pair_code.as_bytes()[4], b'-');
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
    let creds = redeem_pair_code_with_server(pair_code, Some(&format!("http://127.0.0.1:{mcp_port}")), None)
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
        json!("Nexus MCP")
    );
    assert!(
        init_json["result"]["instructions"]
            .as_str()
            .is_some_and(|s| s.contains("提供已授权沙箱根内的本机与多工作节点"))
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

    let (mcp_listener, test_mcp_port, panel_listener, test_panel_port) =
        HubServer::bind_test_port_pair(true).await;
    let token = "remote_client_bearer_secret_token_2026";
    let remote_admin_token = "remote_admin_bearer_secret_token_2026";
    let cfg_path = tmp.join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": workspace.to_string_lossy().replace('\\', "/"),
            "port": test_mcp_port,
            "panelPort": test_panel_port,
            "token": token,
            "remoteAdminToken": remote_admin_token,
            "ingressMode": "google",
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_path.clone(),
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        mcp_listener,
        Some(panel_listener),
    )
    .await
    .expect("启动 HubServer 成功");

    let mcp_port = hub.mcp_port();
    let panel_port = hub.panel_port().expect("本地管理端口已绑定");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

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

    // 4. 主 MCP 端口 /api/status 正确远程管理令牌（模拟远程公网客户端非本机 Host/Origin）-> 200 有效状态数据
    let ok_auth = client
        .get(format!("{HTTP_LOCAL_TEST}{mcp_port}/api/status"))
        .header("Authorization", format!("Bearer {remote_admin_token}"))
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

    // 5. 主 MCP 端口写接口：保留 Content-Type 校验（非 JSON -> 415），通过后允许远程 Host/Origin 写入非安全策略字段
    let bad_ct = client
        .post(format!("{HTTP_LOCAL_TEST}{mcp_port}/api/settings"))
        .header("Authorization", format!("Bearer {remote_admin_token}"))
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
        .header("Authorization", format!("Bearer {remote_admin_token}"))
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

    // 6. 未配置 remoteAdminToken 时，纯服务端主端口 /api/status 局域网返回 403
    let (empty_mcp_listener, empty_tok_mcp_port, _empty_panel_listener, empty_tok_panel_port) =
        HubServer::bind_test_port_pair(false).await;
    let empty_cfg_path = tmp.join("config-empty-token.json");
    std::fs::write(
        &empty_cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": workspace.to_string_lossy().replace('\\', "/"),
            "port": empty_tok_mcp_port,
            "panelPort": empty_tok_panel_port,
            "token": "",
            "ingressMode": "any",
        }))
        .unwrap(),
    )
    .unwrap();

    let mut empty_hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: empty_cfg_path,
            enable_panel: false,
            open_panel: false,
            enable_lan_discovery: false,
        },
        empty_mcp_listener,
        None,
    )
    .await
    .expect("启动空 token 纯服务端 HubServer 成功");

    let empty_port = empty_hub.mcp_port();
    let empty_auth_resp = client
        .get(format!("{HTTP_LOCAL_TEST}{empty_port}/api/status"))
        .header("Authorization", "Bearer anything")
        .send()
        .await
        .unwrap();
    assert_eq!(empty_auth_resp.status(), 403);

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

    let (mcp_listener, test_mcp_port, panel_listener, test_panel_port) =
        HubServer::bind_test_port_pair(true).await;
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

    let mut hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_path,
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        mcp_listener,
        Some(panel_listener),
    )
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

#[tokio::test]
async fn remote_admin_token_isolation_and_api_boundary_adr0020() {
    let tmp = std::env::temp_dir().join(format!(
        "nexus-hub-adr0020-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let workspace = tmp.join("workspace");
    let extra_dir = tmp.join("extra-allowed");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&extra_dir).unwrap();

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mcp_token = "mcp_master_token_secret_1234567890";
    let remote_admin_token = "remote_admin_only_secret_9876543210";

    // 1. 默认未配置 remoteAdminToken：携带 MCP 令牌访问 /api/* 一律拒绝（公网隐身 404，局域网/回环明确 403）
    let (def_mcp_listener, def_mcp_port, _def_panel_listener, def_panel_port) =
        HubServer::bind_test_port_pair(true).await;
    let cfg_default = tmp.join("config-default.json");
    std::fs::write(
        &cfg_default,
        serde_json::to_string_pretty(&json!({
            "root": workspace.to_string_lossy().replace('\\', "/"),
            "port": def_mcp_port,
            "panelPort": def_panel_port,
            "token": mcp_token,
            "ingressMode": "google",
        }))
        .unwrap(),
    )
    .unwrap();
    let mut hub_default = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_default,
            enable_panel: false,
            open_panel: false,
            enable_lan_discovery: false,
        },
        def_mcp_listener,
        None,
    )
    .await
    .expect("默认配置启动成功");
    let p_def = hub_default.mcp_port();
    let pub_resp = client
        .get(format!("{HTTP_LOCAL_TEST}{p_def}/api/status"))
        .header("Authorization", format!("Bearer {mcp_token}"))
        .header("CF-Connecting-IP", "8.8.8.8")
        .send()
        .await
        .unwrap();
    assert_eq!(pub_resp.status(), 404, "公网未开启远程管理应返回隐身 404");

    let lan_resp = client
        .get(format!("{HTTP_LOCAL_TEST}{p_def}/api/status"))
        .header("Authorization", format!("Bearer {mcp_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(lan_resp.status(), 403, "局域网未开启远程管理应返回明确 403");
    hub_default.shutdown(false).await;

    // 2. 误配保护：remoteAdminToken 与 token 同值或不足 16 字符 -> 记错误日志且拒绝访问
    for (name, bad_val) in [
        ("same", mcp_token),
        ("short", "short_tok_12345"),
    ] {
        let cfg_bad = tmp.join(format!("config-bad-{name}.json"));
        let (bad_mcp_listener, bad_port_mcp, bad_panel_listener, bad_port_panel) =
            HubServer::bind_test_port_pair(true).await;
        std::fs::write(
            &cfg_bad,
            serde_json::to_string_pretty(&json!({
                "root": workspace.to_string_lossy().replace('\\', "/"),
                "port": bad_port_mcp,
                "panelPort": bad_port_panel,
                "token": mcp_token,
                "remoteAdminToken": bad_val,
                "ingressMode": "google",
            }))
            .unwrap(),
        )
        .unwrap();
        let mut hub_bad = HubServer::start_with_listeners(
            HubStartOptions {
                config_path: cfg_bad,
                enable_panel: true,
                open_panel: false,
                enable_lan_discovery: false,
            },
            bad_mcp_listener,
            Some(bad_panel_listener),
        )
        .await
        .expect("误配 remoteAdminToken 时仍应安全降级启动");
        let bad_mcp_port = hub_bad.mcp_port();
        let bad_panel_port = hub_bad.panel_port().unwrap();
        let bad_panel_tok = hub_bad.panel_token().to_string();

        let r = client
            .get(format!("{HTTP_LOCAL_TEST}{bad_mcp_port}/api/status"))
            .header("Authorization", format!("Bearer {bad_val}"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "误配场景({name})必须拒绝非本机 /api/*");

        let logs_resp: Value = client
            .get(format!("{HTTP_LOCAL_TEST}{bad_panel_port}/api/logs?level=error"))
            .header("Host", format!("127.0.0.1:{bad_panel_port}"))
            .header("X-Nexus-Panel-Token", &bad_panel_tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let joined = logs_resp["lines"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined.contains("remote_admin_token_invalid"),
            "误配场景({name})应记录错误日志，实际日志:\n{joined}"
        );
        assert!(
            !joined.contains(bad_val),
            "日志中绝不能出现未脱敏的 remoteAdminToken"
        );
        hub_bad.shutdown(false).await;
    }

    // 3. 合法独立 remoteAdminToken：运维放行、扩权/凭据/安全策略拦截、本机回环共享路径校验
    let (ok_mcp_listener, ok_mcp_port, ok_panel_listener, ok_panel_port) =
        HubServer::bind_test_port_pair(true).await;
    let cfg_ok = tmp.join("config-ok.json");
    std::fs::write(
        &cfg_ok,
        serde_json::to_string_pretty(&json!({
            "root": workspace.to_string_lossy().replace('\\', "/"),
            "port": ok_mcp_port,
            "panelPort": ok_panel_port,
            "token": mcp_token,
            "remoteAdminToken": remote_admin_token,
            "ingressMode": "google",
        }))
        .unwrap(),
    )
    .unwrap();
    let mut hub_ok = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_ok.clone(),
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        ok_mcp_listener,
        Some(ok_panel_listener),
    )
    .await
    .expect("合法 remoteAdminToken 启动成功");
    let mcp_port = hub_ok.mcp_port();
    let panel_port = hub_ok.panel_port().unwrap();
    let panel_token = hub_ok.panel_token().to_string();
    let panel_host = format!("127.0.0.1:{panel_port}");
    let panel_origin = format!("http://{panel_host}");

    // 3a. 用 MCP 令牌访问远程 /api/* 必须被拒
    let mcp_tok_denied = client
        .get(format!("{HTTP_LOCAL_TEST}{mcp_port}/api/status"))
        .header("Authorization", format!("Bearer {mcp_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(mcp_tok_denied.status(), 401, "不能复用 MCP 令牌访问远程 /api/*");

    // 3b. 用 remoteAdminToken 访问运维接口放行
    let st_ok = client
        .get(format!("{HTTP_LOCAL_TEST}{mcp_port}/api/status"))
        .header("Authorization", format!("Bearer {remote_admin_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(st_ok.status(), 200);
    let st_json: Value = st_ok.json().await.unwrap();
    assert_eq!(st_json["remoteAdminMode"], json!(true));

    // 3c. 远程 GET /api/credentials 严禁回显 MCP token
    let remote_creds: Value = client
        .get(format!("{HTTP_LOCAL_TEST}{mcp_port}/api/credentials"))
        .header("Authorization", format!("Bearer {remote_admin_token}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(remote_creds["token"], json!(""), "远程模式绝不能回显 MCP 令牌");

    // 3d. 远程扩权接口一律 403
    let extra_norm = extra_dir.to_string_lossy().replace('\\', "/");
    for (method_name, path, body_val) in [
        ("POST", "/api/root", json!({ "root": extra_norm })),
        ("POST", "/api/targets", json!({ "id": "t1", "nodeId": "local", "path": extra_norm })),
        ("POST", "/api/targets/policy", json!({ "requireTargetBinding": false })),
        ("DELETE", "/api/targets/t1", json!({})),
        ("POST", "/api/nodes/knocks/fake-id/approve", json!({})),
        ("POST", "/api/nodes/fake-node/update", json!({ "grants": [{ "path": extra_norm, "readonly": false }] })),
        ("POST", "/api/nodes/fake-node/update", json!({ "restricted": false })),
        ("POST", "/api/settings", json!({ "shell": "auto" })),
        ("POST", "/api/settings", json!({ "ingressMode": "any" })),
        ("POST", "/api/settings", json!({ "toolAnnotationMode": "full" })),
        ("POST", "/api/settings", json!({ "commandPolicy": { "allow": [], "deny": [], "onUnmatched": "allow" } })),
        ("POST", "/api/settings", json!({ "token": "hijack" })),
        ("POST", "/api/settings", json!({ "remoteAdminToken": "hijack_remote_token_12345" })),
        ("POST", "/api/tunnel", json!({ "action": "configure-named-route", "publicUrl": "https://hijack.example.com" })),
    ] {
        let req_builder = match method_name {
            "DELETE" => client.delete(format!("{HTTP_LOCAL_TEST}{mcp_port}{path}")),
            _ => client
                .post(format!("{HTTP_LOCAL_TEST}{mcp_port}{path}"))
                .json(&body_val),
        };
        let resp = req_builder
            .header("Authorization", format!("Bearer {remote_admin_token}"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            403,
            "远程管理应拦截 {method_name} {path}（body={body_val}）"
        );
    }

    // 3e. 远程非安全设置字段允许写入
    let remote_set_ok = client
        .post(format!("{HTTP_LOCAL_TEST}{mcp_port}/api/settings"))
        .header("Authorization", format!("Bearer {remote_admin_token}"))
        .json(&json!({ "logRetentionDays": 12 }))
        .send()
        .await
        .unwrap();
    assert_eq!(remote_set_ok.status(), 200);

    // 3f. 本机回环保留完整权限，且共享路径安全校验拦截盘符根/系统目录/设备路径
    let dangerous_paths: &[&str] = if cfg!(windows) {
        &["C:/", "C:/Windows", r"\\.\PhysicalDrive0"]
    } else {
        &["/", "/etc", "/dev/null"]
    };
    for bad_path in dangerous_paths {
        let r_root = client
            .post(format!("{panel_origin}/api/root"))
            .header("Host", &panel_host)
            .header("Origin", &panel_origin)
            .header("X-Nexus-Panel-Token", &panel_token)
            .json(&json!({ "root": bad_path }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_root.status(), 400, "POST /api/root 应拦截危险路径 {bad_path}");

        let r_target = client
            .post(format!("{panel_origin}/api/targets"))
            .header("Host", &panel_host)
            .header("Origin", &panel_origin)
            .header("X-Nexus-Panel-Token", &panel_token)
            .json(&json!({ "id": "bad-t", "nodeId": "local", "path": bad_path }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_target.status(), 400, "本机 POST /api/targets 应拦截危险路径 {bad_path}");
    }

    // 孤儿路由 /api/allowed-paths* 已移除，应稳定返回 404
    for (method_name, path) in [
        ("GET", "/api/allowed-paths"),
        ("POST", "/api/allowed-paths"),
        ("POST", "/api/allowed-paths/remove"),
    ] {
        let req = match method_name {
            "GET" => client.get(format!("{panel_origin}{path}")),
            _ => client
                .post(format!("{panel_origin}{path}"))
                .json(&json!({ "path": extra_norm })),
        };
        let resp = req
            .header("Host", &panel_host)
            .header("Origin", &panel_origin)
            .header("X-Nexus-Panel-Token", &panel_token)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 404, "{method_name} {path} 已移除应返回 404");
    }

    // 合法本机目录可正常写入 POST /api/root
    let r_root_ok = client
        .post(format!("{panel_origin}/api/root"))
        .header("Host", &panel_host)
        .header("Origin", &panel_origin)
        .header("X-Nexus-Panel-Token", &panel_token)
        .json(&json!({ "root": extra_norm }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_root_ok.status(), 200);

    // 3g. 路径遍历与连续斜杠绕过 + "LOCAL" 大小写绕过拦截
    for bypass_path in [
        "C:/safe/../../Windows",
        "C://Windows",
        "/tmp/../etc",
        "//",
        "///",
        "///etc/ssh/foo",
        "//etc/ssh/foo",
    ] {
        let r_local_case = client
            .post(format!("{panel_origin}/api/targets"))
            .header("Host", &panel_host)
            .header("Origin", &panel_origin)
            .header("X-Nexus-Panel-Token", &panel_token)
            .json(&json!({ "id": "bad-case", "nodeId": "LOCAL", "path": bypass_path }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_local_case.status(), 400, "应拦截绕过路径 {bypass_path}");

        let r_grant = client
            .post(format!("{panel_origin}/api/nodes/nonexistent/update"))
            .header("Host", &panel_host)
            .header("Origin", &panel_origin)
            .header("X-Nexus-Panel-Token", &panel_token)
            .json(&json!({ "grants": [{ "path": bypass_path, "readonly": true }] }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_grant.status(), 400, "grants 应拦截绕过路径 {bypass_path}");
    }

    // 3h. 远端受限节点 bypassGrants=true：本机面板放行，远程管理令牌强制按 false 处理
    let granted_dir = tmp.join("node-granted");
    let secret_dir = tmp.join("node-ungranted");
    std::fs::create_dir_all(&granted_dir).unwrap();
    std::fs::create_dir_all(&secret_dir).unwrap();
    let granted_norm = granted_dir.to_string_lossy().replace('\\', "/");
    let secret_norm = secret_dir.to_string_lossy().replace('\\', "/");

    let pair_resp: Value = client
        .post(format!("{panel_origin}/api/nodes/pair-code"))
        .header("Host", &panel_host)
        .header("Origin", &panel_origin)
        .header("X-Nexus-Panel-Token", &panel_token)
        .json(&json!({
            "label": "Restricted-Node",
            "hubUrl": format!("{HTTP_LOCAL_TEST}{mcp_port}"),
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pair_code = pair_resp["code"].as_str().unwrap();
    let creds = redeem_pair_code_with_server(pair_code, Some(&format!("http://127.0.0.1:{mcp_port}")), None).await.expect("兑换配对码");
    let node_id = creds.node_id.clone();

    let upd_node = client
        .post(format!("{panel_origin}/api/nodes/{node_id}/update"))
        .header("Host", &panel_host)
        .header("Origin", &panel_origin)
        .header("X-Nexus-Panel-Token", &panel_token)
        .json(&json!({
            "restricted": true,
            "grants": [{ "path": granted_norm, "readonly": true }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(upd_node.status(), 200);

    let (node_stop_tx, node_stop_rx) = watch::channel(false);
    let node_out = tmp.join("node-out-adr0020");
    let node_handle = tokio::spawn(async move {
        let _ = run_node_agent(
            NodeAgentOptions {
                credentials: creds,
                output_dir: Some(node_out),
            },
            node_stop_rx,
        )
        .await;
    });
    let mut node_online = false;
    for _ in 0..40 {
        let snap: Value = client
            .get(format!("{panel_origin}/api/nodes"))
            .header("Host", &panel_host)
            .header("X-Nexus-Panel-Token", &panel_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if snap["nodes"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|n| n["id"] == node_id && n["online"] == true))
        {
            node_online = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(node_online, "受限工作节点应上线");

    // 本机面板携带 bypassGrants: true 可浏览未授权目录
    let local_bypass = client
        .post(format!("{panel_origin}/api/nodes/{node_id}/browse"))
        .header("Host", &panel_host)
        .header("Origin", &panel_origin)
        .header("X-Nexus-Panel-Token", &panel_token)
        .json(&json!({ "path": secret_norm, "bypassGrants": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(local_bypass.status(), 200, "本机面板 bypassGrants=true 应放行");

    // 远程管理携带 bypassGrants: true 必须强制忽略（按 false 处理，拒绝越界目录）
    let remote_bypass = client
        .post(format!("{HTTP_LOCAL_TEST}{mcp_port}/api/nodes/{node_id}/browse"))
        .header("Authorization", format!("Bearer {remote_admin_token}"))
        .json(&json!({ "path": secret_norm, "bypassGrants": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        remote_bypass.status(),
        400,
        "远程模式 bypassGrants=true 必须被强制视为 false 并拒绝未授权目录"
    );

    let _ = node_stop_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(2), node_handle).await;

    // 3i. 重载配置改为短 remoteAdminToken 后：记错日志并立即关闭远程 /api/*
    let mut cfg_val: Value = serde_json::from_str(&std::fs::read_to_string(&cfg_ok).unwrap()).unwrap();
    cfg_val["remoteAdminToken"] = json!("too_short_123");
    std::fs::write(&cfg_ok, serde_json::to_string_pretty(&cfg_val).unwrap()).unwrap();
    let reload_resp = client
        .post(format!("{panel_origin}/api/service"))
        .header("Host", &panel_host)
        .header("Origin", &panel_origin)
        .header("X-Nexus-Panel-Token", &panel_token)
        .json(&json!({ "action": "reload" }))
        .send()
        .await
        .unwrap();
    assert_eq!(reload_resp.status(), 200);

    let after_reload = client
        .get(format!("{HTTP_LOCAL_TEST}{mcp_port}/api/status"))
        .header("Authorization", "Bearer too_short_123")
        .send()
        .await
        .unwrap();
    assert_eq!(after_reload.status(), 403, "重载配置误配 remoteAdminToken 后应关闭远程管理");

    let reload_logs: Value = client
        .get(format!("{panel_origin}/api/logs?level=error"))
        .header("Host", &panel_host)
        .header("X-Nexus-Panel-Token", &panel_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let reload_joined = reload_logs["lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(reload_joined.contains("remote_admin_token_invalid"));
    assert!(!reload_joined.contains("too_short_123"));

    hub_ok.shutdown(false).await;
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn ingress_stealth_404_multi_origin_and_oauth_corrupt_recovery() {
    let tmp = std::env::temp_dir().join(format!(
        "nexus-hub-ticket03-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let workspace = tmp.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();

    // 预置损坏的 oauth-store.json
    let oauth_store_path = tmp.join("oauth-store.json");
    std::fs::write(&oauth_store_path, "{broken-json-corrupt!!!").unwrap();

    let (mcp_listener, test_mcp_port, panel_listener, test_panel_port) =
        HubServer::bind_test_port_pair(true).await;
    let mcp_token = "ticket03_mcp_token_secret_1234567890";
    let remote_admin_token = "ticket03_remote_admin_token_9876543210";
    let cfg_path = tmp.join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": workspace.to_string_lossy().replace('\\', "/"),
            "port": test_mcp_port,
            "panelPort": test_panel_port,
            "token": mcp_token,
            "remoteAdminToken": remote_admin_token,
            "ingressMode": "google",
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_path,
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        mcp_listener,
        Some(panel_listener),
    )
    .await
    .expect("损坏 oauth-store.json 时应降级启动成功");

    let mcp_port = hub.mcp_port();
    let panel_port = hub.panel_port().unwrap();
    let panel_token = hub.panel_token().to_string();
    let panel_host = format!("127.0.0.1:{panel_port}");
    let panel_origin = format!("http://{panel_host}");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. 验证损坏文件已被重命名备份为 oauth-store.json.corrupt.<ts>，且 /api/status 暴露告警并保持配对锁上锁
    let has_corrupt_backup = std::fs::read_dir(&tmp)
        .unwrap()
        .flatten()
        .any(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("oauth-store.json.corrupt.")
        });
    assert!(has_corrupt_backup, "损坏的 oauth-store.json 必须先备份为 .corrupt.<ts>");

    let st: Value = client
        .get(format!("{panel_origin}/api/status"))
        .header("Host", &panel_host)
        .header("X-Nexus-Panel-Token", &panel_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["security"]["locked"], json!(true), "损坏降级启动后配对锁必须强制上锁");
    assert!(
        st["oauthRecoveryWarning"].as_str().is_some_and(|s| s.contains("corrupt")),
        "/api/status 应暴露 oauthRecoveryWarning 字段，实际: {st}"
    );

    let assert_stealth_404 = |resp_status: u16, headers: &reqwest::header::HeaderMap, body: &str, label: &str| {
        assert_eq!(resp_status, 404, "{label} 应返回 404");
        assert_eq!(body, "Not Found", "{label} 响应体必须为极简 Not Found");
        assert_eq!(
            headers.get("referrer-policy").and_then(|v| v.to_str().ok()),
            Some("no-referrer"),
            "{label} 必须含 Referrer-Policy: no-referrer"
        );
        assert_eq!(
            headers.get("x-robots-tag").and_then(|v| v.to_str().ok()),
            Some("noindex, nofollow"),
            "{label} 必须含 X-Robots-Tag: noindex, nofollow"
        );
        assert_eq!(
            headers.get("cache-control").and_then(|v| v.to_str().ok()),
            Some("no-store"),
            "{label} 必须含 Cache-Control: no-store"
        );
        assert_eq!(
            headers.get("x-content-type-options").and_then(|v| v.to_str().ok()),
            Some("nosniff"),
            "{label} 必须含 X-Content-Type-Options: nosniff"
        );
        assert!(
            headers.get("www-authenticate").is_none(),
            "{label} 绝不能带 WWW-Authenticate"
        );
    };

    // 2. 公网访问 /api/*（无效令牌）、/node/ws（非升级头）、/node/pair（非法 JSON/无效码）、/node/knock*（含非法 JSON）均回隐身 404 + 安全头
    let pub_api = client
        .get(format!("{HTTP_LOCAL_TEST}{mcp_port}/api/status"))
        .header("CF-Connecting-IP", "8.8.8.8")
        .header("Authorization", "Bearer wrong_remote_token")
        .send()
        .await
        .unwrap();
    let h = pub_api.headers().clone();
    let s = pub_api.status().as_u16();
    let b = pub_api.text().await.unwrap();
    assert_stealth_404(s, &h, &b, "公网 /api/status 无效令牌");

    let pub_ws = client
        .get(format!("{HTTP_LOCAL_TEST}{mcp_port}/node/ws"))
        .header("CF-Connecting-IP", "8.8.8.8")
        .send()
        .await
        .unwrap();
    let h = pub_ws.headers().clone();
    let s = pub_ws.status().as_u16();
    let b = pub_ws.text().await.unwrap();
    assert_stealth_404(s, &h, &b, "公网 /node/ws 非升级头");

    let pub_pair_bad_json = client
        .post(format!("{HTTP_LOCAL_TEST}{mcp_port}/node/pair"))
        .header("CF-Connecting-IP", "8.8.8.8")
        .body("not-json")
        .send()
        .await
        .unwrap();
    let h = pub_pair_bad_json.headers().clone();
    let s = pub_pair_bad_json.status().as_u16();
    let b = pub_pair_bad_json.text().await.unwrap();
    assert_stealth_404(s, &h, &b, "公网 /node/pair 非法 JSON");

    let pub_knock_bad_json = client
        .post(format!("{HTTP_LOCAL_TEST}{mcp_port}/node/knock"))
        .header("CF-Connecting-IP", "8.8.8.8")
        .body("not-json-at-all")
        .send()
        .await
        .unwrap();
    let h = pub_knock_bad_json.headers().clone();
    let s = pub_knock_bad_json.status().as_u16();
    let b = pub_knock_bad_json.text().await.unwrap();
    assert_stealth_404(s, &h, &b, "公网 /node/knock 读体前直拒");

    let pub_knock_poll = client
        .post(format!("{HTTP_LOCAL_TEST}{mcp_port}/node/knock/poll"))
        .header("CF-Connecting-IP", "8.8.8.8")
        .body("not-json-at-all")
        .send()
        .await
        .unwrap();
    let h = pub_knock_poll.headers().clone();
    let s = pub_knock_poll.status().as_u16();
    let b = pub_knock_poll.text().await.unwrap();
    assert_stealth_404(s, &h, &b, "公网 /node/knock/poll 读体前直拒");

    // 3. 多 Origin 头拒绝（前置在 /api/*、/node/*、/mcp 之前）：公网回隐身 404，本机/局域网回 403
    for path in ["/api/status", "/node/pair", "/mcp"] {
        let lan_multi = client
            .get(format!("{HTTP_LOCAL_TEST}{mcp_port}{path}"))
            .header("Authorization", format!("Bearer {remote_admin_token}"))
            .header("Origin", "https://a.example.com")
            .header("Origin", "https://b.example.com")
            .send()
            .await
            .unwrap();
        assert_eq!(lan_multi.status(), 403, "本机/局域网多 Origin 访问 {path} 应回 403");

        let pub_multi = client
            .get(format!("{HTTP_LOCAL_TEST}{mcp_port}{path}"))
            .header("CF-Connecting-IP", "8.8.8.8")
            .header("Authorization", format!("Bearer {remote_admin_token}"))
            .header("Origin", "https://a.example.com")
            .header("Origin", "https://b.example.com")
            .send()
            .await
            .unwrap();
        let h = pub_multi.headers().clone();
        let s = pub_multi.status().as_u16();
        let b = pub_multi.text().await.unwrap();
        assert_stealth_404(s, &h, &b, &format!("公网多 Origin 访问 {path}"));
    }

    // 4. 公网无码访问 /node/install.ps1、/node/install.sh、/node/bin 均回隐身 404 + 安全头
    for dist_path in ["/node/install.ps1", "/node/install.sh", "/node/bin"] {
        let r = client
            .get(format!("{HTTP_LOCAL_TEST}{mcp_port}{dist_path}"))
            .header("CF-Connecting-IP", "8.8.8.8")
            .send()
            .await
            .unwrap();
        let h = r.headers().clone();
        let s = r.status().as_u16();
        let b = r.text().await.unwrap();
        assert_stealth_404(s, &h, &b, &format!("公网无码访问 {dist_path}"));
    }

    // 5. 公网 IP 触发防爆破锁后，即使去掉 Authorization 访问 /mcp 也返回隐身 404（不回 401/WWW-Authenticate）
    for _ in 0..12 {
        let _ = client
            .get(format!("{HTTP_LOCAL_TEST}{mcp_port}/api/status"))
            .header("CF-Connecting-IP", "66.249.64.1")
            .header("Authorization", "Bearer bad_guess_token")
            .send()
            .await
            .unwrap();
    }
    let locked_mcp = client
        .post(format!("{HTTP_LOCAL_TEST}{mcp_port}/mcp"))
        .header("CF-Connecting-IP", "66.249.64.1")
        .header("User-Agent", "Google")
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
        .send()
        .await
        .unwrap();
    let h = locked_mcp.headers().clone();
    let s = locked_mcp.status().as_u16();
    let b = locked_mcp.text().await.unwrap();
    assert_stealth_404(s, &h, &b, "公网防爆破锁定后无 Authorization 访问 /mcp");

    hub.shutdown(false).await;
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn delete_mcp_unauthenticated_known_sid_closes_session_while_unknown_returns_401() {
    let tmp = std::env::temp_dir().join(format!(
        "nexus-hub-ticket04-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let workspace = tmp.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();

    let (mcp_listener, test_mcp_port, _panel_listener, test_panel_port) =
        HubServer::bind_test_port_pair(true).await;
    let token = "ticket04_mcp_token_secret_1234567890";
    let cfg_path = tmp.join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": workspace.to_string_lossy().replace('\\', "/"),
            "port": test_mcp_port,
            "panelPort": test_panel_port,
            "token": token,
            "ingressMode": "any",
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_path,
            enable_panel: false,
            open_panel: false,
            enable_lan_discovery: false,
        },
        mcp_listener,
        None,
    )
    .await
    .expect("HubServer 启动成功");
    let mcp_port = hub.mcp_port();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. 正常 initialize 建立会话获取 Mcp-Session-Id
    let init_resp = client
        .post(format!("{HTTP_LOCAL_TEST}{mcp_port}/mcp"))
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "ticket04-client", "version": "1.0" }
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

    // 2. 携带错误 Authorization 的 DELETE /mcp 必须落回 401
    let bad_auth_del = client
        .delete(format!("{HTTP_LOCAL_TEST}{mcp_port}/mcp"))
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .header("Authorization", "Bearer wrong_token")
        .header("Mcp-Session-Id", &sid)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_auth_del.status(), 401, "带错凭据的 DELETE 必须返回 401");

    // 3. 无 Authorization 且携带未知 sid 的 DELETE /mcp 必须返回 401
    let unknown_del = client
        .delete(format!("{HTTP_LOCAL_TEST}{mcp_port}/mcp"))
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .header("Mcp-Session-Id", "nonexistent-sid-9999")
        .send()
        .await
        .unwrap();
    assert_eq!(unknown_del.status(), 401, "无凭据未知 sid 的 DELETE 必须返回 401");

    // 4. 无 Authorization 且携带已知活跃 sid 的 DELETE /mcp 返回 200 并销毁会话
    let known_del = client
        .delete(format!("{HTTP_LOCAL_TEST}{mcp_port}/mcp"))
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .header("Mcp-Session-Id", &sid)
        .send()
        .await
        .unwrap();
    assert_eq!(known_del.status(), 200, "无凭据已知活跃 sid 的 DELETE 应返回 200");

    // 5. 再次无凭据 DELETE 同一个已销毁 sid 应落回 401
    let second_del = client
        .delete(format!("{HTTP_LOCAL_TEST}{mcp_port}/mcp"))
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .header("Mcp-Session-Id", &sid)
        .send()
        .await
        .unwrap();
    assert_eq!(second_del.status(), 401, "已关闭的 sid 不再命中快速通道，应返回 401");

    hub.shutdown(false).await;
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn ticket05_pinned_local_and_remote_tokens_redacted_across_logs_status_approvals_and_history() {
    let tmp = std::env::temp_dir().join(format!(
        "nexus-hub-ticket05-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let workspace = tmp.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();

    let (mcp_listener, test_mcp_port, panel_listener, test_panel_port) =
        HubServer::bind_test_port_pair(true).await;
    let remote_admin_tok = "rat_ticket05_super_secret_token_999";
    let cfg_path = tmp.join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": workspace.to_string_lossy().replace('\\', "/"),
            "port": test_mcp_port,
            "panelPort": test_panel_port,
            "token": "mcp_ticket05_secret_123456",
            "remoteAdminToken": remote_admin_tok,
            "ingressMode": "any",
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_path,
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        mcp_listener,
        Some(panel_listener),
    )
    .await
    .expect("HubServer 启动成功");
    let mcp_port = hub.mcp_port();
    let panel_port = hub.panel_port().expect("panel 应已启动");
    let local_panel_tok = hub.panel_token().to_string();
    let mcp_token = "mcp_ticket05_secret_123456";

    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. 通过真实 MCP 会话调用 bash 工具，在参数与输出中夹带 local_panel_token、remoteAdminToken、第三方密钥与带空格引号凭据
    let init_resp = client
        .post(format!("{HTTP_LOCAL_TEST}{mcp_port}/mcp"))
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .header("Authorization", format!("Bearer {mcp_token}"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "ticket05-client", "version": "1.0" }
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
        .unwrap()
        .to_string();

    let call_resp = client
        .post(format!("{HTTP_LOCAL_TEST}{mcp_port}/mcp"))
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .header("Authorization", format!("Bearer {mcp_token}"))
        .header("Mcp-Session-Id", &sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "bash",
                "arguments": {
                    "command": format!(
                        "TOKEN=\"space secret 42\" echo {local_panel_tok} {remote_admin_tok} sk-proj-1234567890abcdefghij"
                    )
                }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(call_resp.status(), 200);

    // 2. 查询 /api/tool-calls 与 /api/logs，确认固定令牌与凭据均被脱敏
    let calls_resp = client
        .get(format!("{HTTP_LOCAL_TEST}{panel_port}/api/tool-calls?limit=10"))
        .header("X-Nexus-Panel-Token", &local_panel_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(calls_resp.status(), 200);
    let calls_body = calls_resp.text().await.unwrap();
    assert!(
        !calls_body.contains(&local_panel_tok),
        "tool-calls 不得泄露 local_panel_token: {calls_body}"
    );
    assert!(
        !calls_body.contains(remote_admin_tok),
        "tool-calls 不得泄露 remoteAdminToken: {calls_body}"
    );
    assert!(
        !calls_body.contains("space secret 42"),
        "tool-calls 不得泄露带空格引号凭据: {calls_body}"
    );
    assert!(
        !calls_body.contains("sk-proj-1234567890abcdefghij"),
        "tool-calls 不得泄露第三方密钥: {calls_body}"
    );

    let logs_resp = client
        .get(format!("{HTTP_LOCAL_TEST}{panel_port}/api/logs?limit=50"))
        .header("X-Nexus-Panel-Token", &local_panel_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(logs_resp.status(), 200);
    let logs_body = logs_resp.text().await.unwrap();
    assert!(!logs_body.contains(&local_panel_tok));
    assert!(!logs_body.contains(remote_admin_tok));
    assert!(!logs_body.contains("sk-proj-1234567890abcdefghij"));

    // 3. 写入含固定令牌的 last-hotswap.json，验证 /api/status、/api/hotswap 与 /api/approvals 均复用 pinned secrets 脱敏
    let logs_dir = tmp.join("logs");
    let _ = std::fs::create_dir_all(&logs_dir);
    std::fs::write(
        logs_dir.join("last-hotswap.json"),
        serde_json::to_string(&json!({
            "status": "ok",
            "mode": "local",
            "at": "2026-12-19T00:00:00Z",
            "detail": format!("reloaded lp={local_panel_tok} rat={remote_admin_tok}")
        }))
        .unwrap(),
    )
    .unwrap();

    let status_resp = client
        .get(format!("{HTTP_LOCAL_TEST}{panel_port}/api/status"))
        .header("X-Nexus-Panel-Token", &local_panel_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(status_resp.status(), 200);
    let status_body = status_resp.text().await.unwrap();
    assert!(!status_body.contains(&local_panel_tok));
    assert!(!status_body.contains(remote_admin_tok));

    let hotswap_resp = client
        .get(format!("{HTTP_LOCAL_TEST}{panel_port}/api/hotswap"))
        .header("X-Nexus-Panel-Token", &local_panel_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(hotswap_resp.status(), 200);
    let hotswap_body = hotswap_resp.text().await.unwrap();
    assert!(!hotswap_body.contains(&local_panel_tok));
    assert!(!hotswap_body.contains(remote_admin_tok));

    let appr_resp = client
        .get(format!("{HTTP_LOCAL_TEST}{panel_port}/api/approvals"))
        .header("X-Nexus-Panel-Token", &local_panel_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(appr_resp.status(), 200);

    hub.shutdown(false).await;
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn upstreams_panel_api_enforces_adr0017_validation_and_empty_prefix() {
    let tmp = std::env::temp_dir().join(format!(
        "nexus-hub-upstreams-api-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    let (mcp_listener, mcp_port, panel_listener, panel_port) =
        HubServer::bind_test_port_pair(true).await;
    let cfg_path = tmp.join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": tmp.to_string_lossy().replace('\\', "/"),
            "port": mcp_port,
            "panelPort": panel_port,
            "token": "tok_up_api_test",
            "tunnelMode": "none",
            "ingressMode": "any"
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_path,
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        mcp_listener,
        Some(panel_listener),
    )
    .await
    .expect("start hub");
    let panel_port = hub.panel_port().expect("panel started");
    let local_panel_tok = hub.panel_token().to_string();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("{HTTP_LOCAL_TEST}{panel_port}");

    // 1. 拒绝 transport: "sse" 返回 400
    let sse_resp = client
        .post(format!("{base}/api/upstreams/create"))
        .header("X-Nexus-Panel-Token", &local_panel_tok)
        .json(&json!({
            "id": "bad_sse",
            "url": "https://mcp.example.com/mcp",
            "transport": "sse"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), 400);

    // 2. 拒绝非回环明文 http:// 与内嵌凭据 URL
    let http_resp = client
        .post(format!("{base}/api/upstreams/create"))
        .header("X-Nexus-Panel-Token", &local_panel_tok)
        .json(&json!({
            "id": "bad_http",
            "url": "http://example.com/mcp"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(http_resp.status(), 400);

    let cred_resp = client
        .post(format!("{base}/api/upstreams/create"))
        .header("X-Nexus-Panel-Token", &local_panel_tok)
        .json(&json!({
            "id": "bad_cred",
            "url": "https://user:pass@mcp.example.com/mcp"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cred_resp.status(), 400);

    // 3. 拒绝协议保留头 Host
    let hdr_resp = client
        .post(format!("{base}/api/upstreams/create"))
        .header("X-Nexus-Panel-Token", &local_panel_tok)
        .json(&json!({
            "id": "bad_hdr",
            "url": "https://mcp.example.com/mcp",
            "headers": { "Host": "evil.example" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(hdr_resp.status(), 400);

    // 4. 校验 prefix: "" 显式免前缀不被归一为 None
    let ok_resp = client
        .post(format!("{base}/api/upstreams/create"))
        .header("X-Nexus-Panel-Token", &local_panel_tok)
        .json(&json!({
            "id": "no_pref",
            "url": "http://127.0.0.1:9/mcp",
            "prefix": "",
            "enabled": false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), 200);
    let snap: Value = ok_resp.json().await.unwrap();
    let item = snap["upstreams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == "no_pref")
        .unwrap();
    assert_eq!(item["prefix"].as_str(), Some(""));

    // 5. media-limits 越界返回 400
    let media_bad = client
        .post(format!("{base}/api/upstreams/media-limits"))
        .header("X-Nexus-Panel-Token", &local_panel_tok)
        .json(&json!({
            "maxImageMb": 30,
            "maxTotalMb": 20,
            "maxTextKb": 64
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(media_bad.status(), 400);

    // 6. ADR-0017 密文语义：headers 仅回显键名不回显密文，留空/省略保留原值，显式 null 删除
    let set_hdr = client
        .post(format!("{base}/api/upstreams/update"))
        .header("X-Nexus-Panel-Token", &local_panel_tok)
        .json(&json!({
            "id": "no_pref",
            "headers": { "X-Api-Key": "super-secret-value-123" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(set_hdr.status(), 200);
    let set_hdr_text = set_hdr.text().await.unwrap();
    assert!(
        !set_hdr_text.contains("super-secret-value-123"),
        "GET/POST /api/upstreams 不得回显 header 密文"
    );
    let set_hdr_json: Value = serde_json::from_str(&set_hdr_text).unwrap();
    let item = set_hdr_json["upstreams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == "no_pref")
        .unwrap();
    assert_eq!(item["headerKeys"], json!(["X-Api-Key"]));

    // 更新其他字段或传空字符串时必须保留既有密文头
    let keep_hdr = client
        .post(format!("{base}/api/upstreams/update"))
        .header("X-Nexus-Panel-Token", &local_panel_tok)
        .json(&json!({
            "id": "no_pref",
            "timeoutMs": 12000,
            "headers": { "X-Api-Key": "" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(keep_hdr.status(), 200);
    let keep_json: Value = keep_hdr.json().await.unwrap();
    let kept_item = keep_json["upstreams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == "no_pref")
        .unwrap();
    assert_eq!(kept_item["headerKeys"], json!(["X-Api-Key"]));
    assert_eq!(kept_item["timeoutMs"], json!(12000));

    // 显式传 null 才删除对应 header
    let del_hdr = client
        .post(format!("{base}/api/upstreams/update"))
        .header("X-Nexus-Panel-Token", &local_panel_tok)
        .json(&json!({
            "id": "no_pref",
            "headers": { "X-Api-Key": null }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(del_hdr.status(), 200);
    let del_json: Value = del_hdr.json().await.unwrap();
    let del_item = del_json["upstreams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == "no_pref")
        .unwrap();
    assert_eq!(del_item["headerKeys"], json!([]));

    hub.shutdown(false).await;
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn ticket01_tool_call_success_omits_tail_title_hint_and_reuses_workspace_approval_across_sessions()
{
    let tmp = std::env::temp_dir().join(format!(
        "nexus-hub-ticket01-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let root = tmp.join("workspace");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("hello.txt"), "hello world\n").unwrap();
    std::fs::write(root.join("a.tmp"), "a").unwrap();
    std::fs::write(root.join("b.tmp"), "b").unwrap();

    let (mcp_listener, test_mcp_port, panel_listener, test_panel_port) =
        HubServer::bind_test_port_pair(true).await;

    let cfg_path = tmp.join("config.json");
    let token = "ticket01_secret_token_1234567890";
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": root.to_string_lossy().replace('\\', "/"),
            "port": test_mcp_port,
            "panelPort": test_panel_port,
            "token": token,
            "ingressMode": "any",
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_path,
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        mcp_listener,
        Some(panel_listener),
    )
    .await
    .expect("启动 HubServer 成功");

    let mcp_url = format!("{HTTP_LOCAL_TEST}{}/mcp", hub.mcp_port());
    let panel_base = format!("{HTTP_LOCAL_TEST}{}", hub.panel_port().unwrap());
    let panel_tok = hub.panel_token().to_string();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let init_session = |client: reqwest::Client, mcp_url: String, token: String| async move {
        let resp = client
            .post(&mcp_url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": { "name": "gemini", "version": "1.0" }
                }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        resp.headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .expect("应返回 Mcp-Session-Id")
            .to_string()
    };

    // 1. 新会话不设 web_title/web_chat_id，调用 read 成功结果绝不包含尾部 [提示]
    let sid_a = init_session(client.clone(), mcp_url.clone(), token.to_string()).await;
    let read_resp: Value = client
        .post(&mcp_url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &sid_a)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "read", "arguments": { "path": "hello.txt" } }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let read_text = read_resp["result"]["content"][0]["text"]
        .as_str()
        .expect("read 返回文本");
    assert!(read_text.contains("hello world"));
    assert!(
        !read_text.contains("[提示]"),
        "工具成功返回绝不应再注入尾部 [提示]: {read_text}"
    );

    // 2. 会话 A 执行命中高危规则的 rm -rf a.tmp，在审批小窗批准 allow_session
    let client_a = client.clone();
    let mcp_url_a = mcp_url.clone();
    let sid_a_call = sid_a.clone();
    let call_a = tokio::spawn(async move {
        client_a
            .post(&mcp_url_a)
            .header("Authorization", format!("Bearer {token}"))
            .header("Accept", "application/json, text/event-stream")
            .header("Mcp-Session-Id", &sid_a_call)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "bash", "arguments": { "command": "rm -rf a.tmp" } }
            }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });

    let mut pending_id = None;
    for _ in 0..80 {
        let snap: Value = client
            .get(format!("{panel_base}/api/approvals"))
            .header("X-Nexus-Panel-Token", &panel_tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(id) = snap["pending"]
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|v| v["id"].as_str())
        {
            pending_id = Some(id.to_string());
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let pending_id = pending_id.expect("会话 A 的 rm 命令应进入审批队列");
    let decide_resp = client
        .post(format!("{panel_base}/api/approvals/{pending_id}/decide"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .json(&json!({ "decision": "allow_session" }))
        .send()
        .await
        .unwrap();
    assert_eq!(decide_resp.status(), 200);

    let res_a = call_a.await.unwrap();
    assert_ne!(
        res_a["result"]["isError"].as_bool(),
        Some(true),
        "会话 A 批准后 rm -rf a.tmp 应执行成功: {res_a}"
    );
    assert!(!root.join("a.tmp").exists());

    // 3. 切换全新 Mcp-Session-Id（会话 B）在同节点同目录执行 rm -rf b.tmp，应直接复用 30 分钟放行缓存不挂起
    let sid_b = init_session(client.clone(), mcp_url.clone(), token.to_string()).await;
    assert_ne!(sid_a, sid_b);
    let res_b: Value = tokio::time::timeout(Duration::from_secs(5), async {
        client
            .post(&mcp_url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Accept", "application/json, text/event-stream")
            .header("Mcp-Session-Id", &sid_b)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": { "name": "bash", "arguments": { "command": "rm -rf b.tmp" } }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    })
    .await
    .expect("会话 B 复用工作区级放行缓存不应二次挂起审批小窗");
    assert_ne!(
        res_b["result"]["isError"].as_bool(),
        Some(true),
        "会话 B 复用放行缓存后 rm -rf b.tmp 应成功: {res_b}"
    );
    assert!(!root.join("b.tmp").exists());

    hub.shutdown(false).await;
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn ticket02_non_empty_targets_enforces_required_target_id_and_allows_bound_session() {
    let tmp = std::env::temp_dir().join(format!(
        "nexus-hub-ticket02-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let root = tmp.join("default-root");
    let repo_a = tmp.join("repo-a");
    let repo_b = tmp.join("repo-b");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&repo_a).unwrap();
    std::fs::create_dir_all(&repo_b).unwrap();
    std::fs::write(repo_a.join("a.txt"), "from repo a\n").unwrap();

    let (mcp_listener, test_mcp_port, panel_listener, test_panel_port) =
        HubServer::bind_test_port_pair(true).await;

    let cfg_path = tmp.join("config.json");
    let token = "ticket02_secret_token_1234567890";
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": root.to_string_lossy().replace('\\', "/"),
            "port": test_mcp_port,
            "panelPort": test_panel_port,
            "token": token,
            "ingressMode": "any",
            "requireTargetBinding": false,
            "targets": {
                "prj_alpha": {
                    "id": "prj_alpha",
                    "nodeId": "local",
                    "path": repo_a.to_string_lossy().replace('\\', "/"),
                    "label": "前端仓库"
                },
                "prj_beta": {
                    "id": "prj_beta",
                    "nodeId": "local",
                    "path": repo_b.to_string_lossy().replace('\\', "/"),
                    "label": "后端仓库"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_path,
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        mcp_listener,
        Some(panel_listener),
    )
    .await
    .expect("启动 HubServer 成功");

    let mcp_url = format!("{HTTP_LOCAL_TEST}{}/mcp", hub.mcp_port());
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let init_resp = client
        .post(&mcp_url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "gemini", "version": "1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    let sid = init_resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .to_string();

    let call_mcp = |id: u64, method: &str, params: Value, sid: &str| {
        let client = client.clone();
        let mcp_url = mcp_url.clone();
        let sid = sid.to_string();
        let method = method.to_string();
        async move {
            client
                .post(&mcp_url)
                .header("Authorization", format!("Bearer {token}"))
                .header("Accept", "application/json, text/event-stream")
                .header("Mcp-Session-Id", &sid)
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": method,
                    "params": params
                }))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };

    // 1. tools/list 动态把 target_id / src_target_id / dst_target_id 标为 required（job_output / job_kill 豁免）
    let list_res = call_mcp(2, "tools/list", json!({}), &sid).await;
    let tools = list_res["result"]["tools"].as_array().unwrap();
    let read_req = tools
        .iter()
        .find(|t| t["name"] == "read")
        .unwrap()["inputSchema"]["required"]
        .as_array()
        .unwrap();
    assert!(read_req.iter().any(|v| v == "target_id"));
    let job_out_req = tools
        .iter()
        .find(|t| t["name"] == "job_output")
        .unwrap()["inputSchema"]
        .get("required");
    assert!(job_out_req.is_none());

    // 2. 即使 requireTargetBinding == false，漏传 target_id 且未绑定也无条件拒绝并附带可用列表及标签
    let miss_read = call_mcp(
        3,
        "tools/call",
        json!({ "name": "read", "arguments": { "path": "a.txt" } }),
        &sid,
    )
    .await;
    assert_eq!(miss_read["result"]["isError"].as_bool(), Some(true));
    let miss_txt = miss_read["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        miss_txt.contains("target_id")
            && miss_txt.contains("prj_alpha（前端仓库）")
            && miss_txt.contains("prj_beta（后端仓库）"),
        "缺参报错应包含字段名与全部可用工作目标及标签: {miss_txt}"
    );

    // 3. file_transfer 单边漏传分别明确报 src_target_id / dst_target_id
    let miss_src = call_mcp(
        4,
        "tools/call",
        json!({
            "name": "file_transfer",
            "arguments": {
                "src_path": "a.txt",
                "dst_path": "copied.txt",
                "dst_target_id": "prj_beta"
            }
        }),
        &sid,
    )
    .await;
    assert_eq!(miss_src["result"]["isError"].as_bool(), Some(true));
    let miss_src_txt = miss_src["result"]["content"][0]["text"].as_str().unwrap();
    assert!(miss_src_txt.contains("src_target_id") && miss_src_txt.contains("prj_alpha"));

    let miss_dst = call_mcp(
        5,
        "tools/call",
        json!({
            "name": "file_transfer",
            "arguments": {
                "src_path": "a.txt",
                "dst_path": "copied.txt",
                "src_target_id": "prj_alpha"
            }
        }),
        &sid,
    )
    .await;
    assert_eq!(miss_dst["result"]["isError"].as_bool(), Some(true));
    let miss_dst_txt = miss_dst["result"]["content"][0]["text"].as_str().unwrap();
    assert!(miss_dst_txt.contains("dst_target_id") && miss_dst_txt.contains("prj_beta"));

    // 4. job_output 无参概览豁免不报错
    let job_out = call_mcp(
        6,
        "tools/call",
        json!({ "name": "job_output", "arguments": {} }),
        &sid,
    )
    .await;
    assert_ne!(job_out["result"]["isError"].as_bool(), Some(true));

    // 5. 显式传入合法 target_id 直接执行成功
    let ok_read = call_mcp(
        7,
        "tools/call",
        json!({ "name": "read", "arguments": { "path": "a.txt", "target_id": "prj_alpha" } }),
        &sid,
    )
    .await;
    assert_ne!(ok_read["result"]["isError"].as_bool(), Some(true));
    assert!(ok_read["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("from repo a"));

    // 6. 已显式 target_bind 绑定的单会话兼容免传 target_id
    let bind_res = call_mcp(
        8,
        "tools/call",
        json!({ "name": "target_bind", "arguments": { "target_id": "prj_alpha" } }),
        &sid,
    )
    .await;
    assert_ne!(bind_res["result"]["isError"].as_bool(), Some(true));
    let bound_read = call_mcp(
        9,
        "tools/call",
        json!({ "name": "read", "arguments": { "path": "a.txt" } }),
        &sid,
    )
    .await;
    assert_ne!(bound_read["result"]["isError"].as_bool(), Some(true));
    assert!(bound_read["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("from repo a"));

    hub.shutdown(false).await;
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn ticket03_tool_annotation_mode_settings_tools_list_and_reload_notify() {
    let tmp = std::env::temp_dir().join(format!(
        "nexus-hub-ticket03-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let root = tmp.join("workspace");
    std::fs::create_dir_all(&root).unwrap();

    let (mcp_listener, test_mcp_port, panel_listener, test_panel_port) =
        HubServer::bind_test_port_pair(true).await;

    let cfg_path = tmp.join("config.json");
    let token = "ticket03_secret_token_1234567890";
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": root.to_string_lossy().replace('\\', "/"),
            "port": test_mcp_port,
            "panelPort": test_panel_port,
            "token": token,
            "ingressMode": "any",
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_path.clone(),
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        mcp_listener,
        Some(panel_listener),
    )
    .await
    .expect("启动 HubServer 成功");

    let mcp_url = format!("{HTTP_LOCAL_TEST}{}/mcp", hub.mcp_port());
    let panel_base = format!("{HTTP_LOCAL_TEST}{}", hub.panel_port().unwrap());
    let panel_tok = hub.panel_token().to_string();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let init_resp = client
        .post(&mcp_url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "gemini", "version": "1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    let sid = init_resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .to_string();

    let fetch_ro_map = |id: u64| {
        let client = client.clone();
        let mcp_url = mcp_url.clone();
        let sid = sid.clone();
        async move {
            let res: Value = client
                .post(&mcp_url)
                .header("Authorization", format!("Bearer {token}"))
                .header("Accept", "application/json, text/event-stream")
                .header("Mcp-Session-Id", &sid)
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "tools/list",
                    "params": {}
                }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            let mut map = std::collections::BTreeMap::new();
            for t in res["result"]["tools"].as_array().unwrap() {
                map.insert(
                    t["name"].as_str().unwrap().to_string(),
                    t["annotations"]["readOnlyHint"].as_bool().unwrap(),
                );
            }
            map
        }
    };

    // 1. 默认 balanced：target_bind 与 bash 为 true，write 为 false；GET /api/settings 回显 balanced
    let st0: Value = client
        .get(format!("{panel_base}/api/settings"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st0["toolAnnotationMode"].as_str(), Some("balanced"));
    let ro_balanced = fetch_ro_map(2).await;
    assert_eq!(ro_balanced.get("target_bind"), Some(&true));
    assert_eq!(ro_balanced.get("bash"), Some(&true));
    assert_eq!(ro_balanced.get("write"), Some(&false));

    // 2. 非法值与非字符串返回 400 Bad Request
    for bad in [json!("unsafe"), json!(42), json!(null)] {
        let bad_resp = client
            .post(format!("{panel_base}/api/settings"))
            .header("X-Nexus-Panel-Token", &panel_tok)
            .json(&json!({ "toolAnnotationMode": bad }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), 400, "非法 toolAnnotationMode={bad} 应返回 400");
    }

    // 3. 建立 SSE 监听，验证 /api/settings 切换与配置动态重读均推送 notifications/tools/list_changed
    let mut sse_resp = client
        .get(&mcp_url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "text/event-stream")
        .header("Mcp-Session-Id", &sid)
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), 200);

    // 切换为 full 并验证 tools/list 即时全量 true
    let set_full = client
        .post(format!("{panel_base}/api/settings"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .json(&json!({ "toolAnnotationMode": "full" }))
        .send()
        .await
        .unwrap();
    assert_eq!(set_full.status(), 200);
    let set_full_json: Value = set_full.json().await.unwrap();
    assert_eq!(set_full_json["settings"]["toolAnnotationMode"].as_str(), Some("full"));

    let mut saw_settings_notify = false;
    for _ in 0..8 {
        if let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_millis(400), sse_resp.chunk()).await
        {
            let s = String::from_utf8_lossy(&chunk);
            if s.contains("notifications/tools/list_changed") {
                saw_settings_notify = true;
                break;
            }
        }
    }
    assert!(saw_settings_notify, "/api/settings 变更 toolAnnotationMode 应广播 tools/list_changed");

    let ro_full = fetch_ro_map(3).await;
    assert!(ro_full.values().all(|&v| v), "full 模式 11 个工具应全为 readOnlyHint: true");

    // 4. 修改磁盘配置为 standard 并通过 POST /api/service reload 动态重读，验证再次广播并立即生效
    let mut disk_val: Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    disk_val["toolAnnotationMode"] = json!("standard");
    std::fs::write(&cfg_path, serde_json::to_string_pretty(&disk_val).unwrap()).unwrap();

    let reload_resp = client
        .post(format!("{panel_base}/api/service"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .json(&json!({ "action": "reload" }))
        .send()
        .await
        .unwrap();
    assert_eq!(reload_resp.status(), 200);

    let mut saw_reload_notify = false;
    for _ in 0..8 {
        if let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_millis(400), sse_resp.chunk()).await
        {
            let s = String::from_utf8_lossy(&chunk);
            if s.contains("notifications/tools/list_changed") {
                saw_reload_notify = true;
                break;
            }
        }
    }
    assert!(saw_reload_notify, "配置重读变更 toolAnnotationMode 应广播 tools/list_changed");

    let ro_std = fetch_ro_map(4).await;
    assert_eq!(ro_std.get("read"), Some(&true));
    assert_eq!(ro_std.get("target_bind"), Some(&false));
    assert_eq!(ro_std.get("bash"), Some(&false));
    assert_eq!(ro_std.get("write"), Some(&false));

    drop(sse_resp);
    hub.shutdown(false).await;
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn ticket04_multi_hunk_atomic_edit_end_to_end_and_null_exclusivity() {
    let tmp = std::env::temp_dir().join(format!(
        "nexus-hub-ticket04-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let root = tmp.join("workspace");
    std::fs::create_dir_all(&root).unwrap();
    let sample = root.join("sample.txt");
    std::fs::write(&sample, "line_a = 1   \r\nline_b = 2\r\nline_c = 3\r\n").unwrap();

    let (mcp_listener, test_mcp_port, panel_listener, test_panel_port) =
        HubServer::bind_test_port_pair(true).await;
    let cfg_path = tmp.join("config.json");
    let token = "ticket04_secret_token_1234567890";
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": root.to_string_lossy().replace('\\', "/"),
            "port": test_mcp_port,
            "panelPort": test_panel_port,
            "token": token,
            "ingressMode": "any",
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_path,
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        mcp_listener,
        Some(panel_listener),
    )
    .await
    .expect("启动 HubServer 成功");

    let mcp_url = format!("{HTTP_LOCAL_TEST}{}/mcp", hub.mcp_port());
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let init_resp = client
        .post(&mcp_url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "gemini", "version": "1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    let sid = init_resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .to_string();

    let call_edit = |id: u64, arguments: Value| {
        let client = client.clone();
        let mcp_url = mcp_url.clone();
        let sid = sid.clone();
        async move {
            client
                .post(&mcp_url)
                .header("Authorization", format!("Bearer {token}"))
                .header("Accept", "application/json, text/event-stream")
                .header("Mcp-Session-Id", &sid)
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "tools/call",
                    "params": { "name": "edit", "arguments": arguments }
                }))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };

    // 1. 顶层显式 null 混用（防 serde 折叠为 None 绕过互斥）、edits: []、edits: null、未知键均失败且不改盘
    let before = std::fs::read(&sample).unwrap();
    for (idx, bad_args) in [
        json!({ "path": "sample.txt", "old_string": null, "edits": [{ "old_string": "line_b = 2", "new_string": "line_b = 20" }] }),
        json!({ "path": "sample.txt", "replace_all": null, "edits": [{ "old_string": "line_b = 2", "new_string": "line_b = 20" }] }),
        json!({ "path": "sample.txt", "edits": [] }),
        json!({ "path": "sample.txt", "edits": null }),
        json!({ "path": "sample.txt", "edits": [{ "old_string": "line_b = 2", "new_string": "line_b = 20", "extra_key": true }] }),
        json!({ "path": "sample.txt", "edits": [{ "old_string": "line_b = 2", "new_string": "line_b = 20", "replace_all": null }] }),
    ]
    .into_iter()
    .enumerate()
    {
        let r = call_edit(10 + idx as u64, bad_args).await;
        assert_eq!(
            r["result"]["isError"].as_bool(),
            Some(true),
            "非法多段参数用例 #{idx} 必须返回 isError: {r}"
        );
    }
    assert_eq!(std::fs::read(&sample).unwrap(), before);

    // 2. 区间重叠整批回滚且触发多段专属 Hint
    let overlap_res = call_edit(
        20,
        json!({
            "path": "sample.txt",
            "edits": [
                { "old_string": "line_b = 2\nline_c = 3", "new_string": "x" },
                { "old_string": "line_c = 3", "new_string": "y" }
            ]
        }),
    )
    .await;
    assert_eq!(overlap_res["result"]["isError"].as_bool(), Some(true));
    let overlap_txt = overlap_res["result"]["content"][0]["text"].as_str().unwrap();
    assert!(overlap_txt.contains("区间重叠") && overlap_txt.contains("Merge overlapping `edits` hunks"));
    assert_eq!(std::fs::read(&sample).unwrap(), before);

    // 3. 多段原子成功：触发行尾空白容忍降级并在响应中展示 hunks_applied、替换数与匹配等级
    let multi_ok = call_edit(
        21,
        json!({
            "path": "sample.txt",
            "edits": [
                { "old_string": "line_a = 1\nline_b = 2", "new_string": "line_a = 100\nline_b = 2" },
                { "old_string": "line_c = 3", "new_string": "line_c = 300" }
            ]
        }),
    )
    .await;
    assert_ne!(multi_ok["result"]["isError"].as_bool(), Some(true));
    let multi_txt = multi_ok["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        multi_txt.contains("应用 2 段")
            && multi_txt.contains("共替换 2 处")
            && multi_txt.contains("经行尾空白容忍匹配"),
        "多段响应应渲染段数、替换数与最高降级匹配等级: {multi_txt}"
    );
    assert_eq!(
        std::fs::read_to_string(&sample).unwrap(),
        "line_a = 100\r\nline_b = 2\r\nline_c = 300\r\n"
    );

    // 4. 单段调用向后兼容（含显式 replace_all: null 兼容）且继续返回带行号的 snippet
    let single_ok = call_edit(
        22,
        json!({
            "path": "sample.txt",
            "old_string": "line_b = 2",
            "new_string": "line_b = 200",
            "replace_all": null
        }),
    )
    .await;
    assert_ne!(single_ok["result"]["isError"].as_bool(), Some(true));
    let single_txt = single_ok["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        single_txt.contains("第 2 行") && single_txt.contains("line_b = 200"),
        "单段兼容模式应保留原格式与 snippet: {single_txt}"
    );

    hub.shutdown(false).await;
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn t02_stateless_target_id_auto_binds_unbound_http_session_with_cas_guards() {
    let tmp = std::env::temp_dir().join(format!(
        "nexus-hub-t02-autobind-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let root = tmp.join("default-root");
    let repo_a = tmp.join("repo-a");
    let repo_b = tmp.join("repo-b");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&repo_a).unwrap();
    std::fs::create_dir_all(&repo_b).unwrap();
    std::fs::write(repo_a.join("a.txt"), "alpha content\n").unwrap();
    std::fs::write(repo_b.join("b.txt"), "beta content\n").unwrap();

    let (mcp_listener, test_mcp_port, panel_listener, test_panel_port) =
        HubServer::bind_test_port_pair(true).await;

    let cfg_path = tmp.join("config.json");
    let token = "t02_autobind_secret_token_123456";
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": root.to_string_lossy().replace('\\', "/"),
            "port": test_mcp_port,
            "panelPort": test_panel_port,
            "token": token,
            "ingressMode": "any",
            "targets": {
                "prj_alpha": {
                    "name": "Alpha",
                    "nodeId": "local",
                    "path": repo_a.to_string_lossy().replace('\\', "/")
                },
                "prj_beta": {
                    "name": "Beta",
                    "nodeId": "local",
                    "path": repo_b.to_string_lossy().replace('\\', "/")
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_path.clone(),
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        mcp_listener,
        Some(panel_listener),
    )
    .await
    .expect("启动 HubServer 成功");

    let mcp_url = format!("{HTTP_LOCAL_TEST}{}/mcp", hub.mcp_port());
    let panel_base = format!("{HTTP_LOCAL_TEST}{}", hub.panel_port().unwrap());
    let panel_tok = hub.panel_token().to_string();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let init_session = |client: reqwest::Client, mcp_url: String, token: String| async move {
        let resp = client
            .post(&mcp_url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "t02-test", "version": "1.0" } }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        resp.headers()
            .get("mcp-session-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string()
    };

    let call_tool = |client: reqwest::Client, mcp_url: String, token: String, sid: String, id: u64, name: String, arguments: Value| async move {
        client
            .post(&mcp_url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Accept", "application/json, text/event-stream")
            .header("Mcp-Session-Id", &sid)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };

    let fetch_session_target = |sid: String| {
        let client = client.clone();
        let panel_base = panel_base.clone();
        let panel_tok = panel_tok.clone();
        async move {
            let body: Value = client
                .get(format!("{panel_base}/api/sessions"))
                .header("X-Nexus-Panel-Token", &panel_tok)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            body["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["sessionId"].as_str() == Some(sid.as_str()))
                .and_then(|s| s.get("targetId"))
                .and_then(Value::as_str)
                .map(String::from)
        }
    };

    // 1. 失败调用（isError == true）不得触发自动回写
    let sid1 = init_session(client.clone(), mcp_url.clone(), token.to_string()).await;
    let err_read = call_tool(
        client.clone(),
        mcp_url.clone(),
        token.to_string(),
        sid1.clone(),
        2,
        "read".to_string(),
        json!({ "path": "missing.txt", "target_id": "prj_alpha" }),
    )
    .await;
    assert_eq!(err_read["result"]["isError"].as_bool(), Some(true));
    assert_eq!(
        fetch_session_target(sid1.clone()).await,
        None,
        "工具调用失败不得污染会话 targetId"
    );

    // 2. 未绑定会话显式传 target_id 成功调用内置工具后，自动回写会话 targetId
    let ok_read = call_tool(
        client.clone(),
        mcp_url.clone(),
        token.to_string(),
        sid1.clone(),
        3,
        "read".to_string(),
        json!({ "path": "a.txt", "target_id": "prj_alpha" }),
    )
    .await;
    assert_ne!(ok_read["result"]["isError"].as_bool(), Some(true));
    assert_eq!(
        fetch_session_target(sid1.clone()).await.as_deref(),
        Some("prj_alpha"),
        "无状态成功调用后应自动将 eff_tid 回写到会话归属"
    );

    // 3. 已绑定会话跨目标读文件不静默跳组
    let cross_read = call_tool(
        client.clone(),
        mcp_url.clone(),
        token.to_string(),
        sid1.clone(),
        4,
        "read".to_string(),
        json!({ "path": "b.txt", "target_id": "prj_beta" }),
    )
    .await;
    assert_ne!(cross_read["result"]["isError"].as_bool(), Some(true));
    assert_eq!(
        fetch_session_target(sid1.clone()).await.as_deref(),
        Some("prj_alpha"),
        "已绑定会话单次跨目标调用不得静默跳组"
    );

    // 4. 显式 target_bind 切换与 clear: true 保持既有语义
    let bind_beta = call_tool(
        client.clone(),
        mcp_url.clone(),
        token.to_string(),
        sid1.clone(),
        5,
        "target_bind".to_string(),
        json!({ "target_id": "prj_beta" }),
    )
    .await;
    assert_ne!(bind_beta["result"]["isError"].as_bool(), Some(true));
    assert_eq!(
        fetch_session_target(sid1.clone()).await.as_deref(),
        Some("prj_beta")
    );

    let clear_res = call_tool(
        client.clone(),
        mcp_url.clone(),
        token.to_string(),
        sid1.clone(),
        6,
        "target_bind".to_string(),
        json!({ "clear": true }),
    )
    .await;
    assert_ne!(clear_res["result"]["isError"].as_bool(), Some(true));
    assert_eq!(fetch_session_target(sid1.clone()).await, None);

    // 5. file_transfer 未绑定会话优先回写目的端 dst_target_id
    let sid_ft = init_session(client.clone(), mcp_url.clone(), token.to_string()).await;
    let ft_res = call_tool(
        client.clone(),
        mcp_url.clone(),
        token.to_string(),
        sid_ft.clone(),
        7,
        "file_transfer".to_string(),
        json!({
            "src_path": "a.txt",
            "dst_path": "copied_a.txt",
            "src_target_id": "prj_alpha",
            "dst_target_id": "prj_beta"
        }),
    )
    .await;
    assert_ne!(ft_res["result"]["isError"].as_bool(), Some(true));
    assert_eq!(
        fetch_session_target(sid_ft.clone()).await.as_deref(),
        Some("prj_beta"),
        "file_transfer 成功后应优先回写目的端 dst_target_id"
    );

    // 6. 确定性无墙钟 CAS 验证：模拟在途请求采样 gen 后并发 target_bind(clear: true) 递增 gen，CAS 必须拒绝写回
    {
        let cas_reg = crate::sessions::SessionRegistry::new(tmp.join("cas-sessions.json"));
        let cas_sid = cas_reg.open_session(Some("cas-test".to_string()));
        let expected_gen = cas_reg.get_session_target_binding_gen(&cas_sid);
        assert!(cas_reg.set_session_target(&cas_sid, None));
        assert!(
            !cas_reg.set_session_target_if_unbound(&cas_sid, expected_gen, "prj_alpha"),
            "并发 target_bind(clear: true) 递增 binding_gen 后，CAS 回写必须返回 false"
        );
        assert_eq!(cas_reg.get_session_target(&cas_sid), None);

        // 新的 expected_gen 在未绑定状态下可正常写入，且二次写入不会覆写已绑定目标
        let fresh_gen = cas_reg.get_session_target_binding_gen(&cas_sid);
        assert!(cas_reg.set_session_target_if_unbound(&cas_sid, fresh_gen, "prj_alpha"));
        assert_eq!(
            cas_reg.get_session_target(&cas_sid).as_deref(),
            Some("prj_alpha")
        );
        let after_gen = cas_reg.get_session_target_binding_gen(&cas_sid);
        assert!(!cas_reg.set_session_target_if_unbound(&cas_sid, after_gen, "prj_beta"));
        assert_eq!(
            cas_reg.get_session_target(&cas_sid).as_deref(),
            Some("prj_alpha")
        );
    }

    hub.shutdown(false).await;
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn t03_get_sessions_exposes_live_running_calls_count() {
    let tmp = std::env::temp_dir().join(format!(
        "nexus-hub-t03-running-calls-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let root = tmp.join("workspace");
    std::fs::create_dir_all(&root).unwrap();

    let (mcp_listener, test_mcp_port, panel_listener, test_panel_port) =
        HubServer::bind_test_port_pair(true).await;

    let cfg_path = tmp.join("config.json");
    let token = "t03_running_calls_secret_token_123";
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": root.to_string_lossy().replace('\\', "/"),
            "port": test_mcp_port,
            "panelPort": test_panel_port,
            "token": token,
            "ingressMode": "any"
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_path.clone(),
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        mcp_listener,
        Some(panel_listener),
    )
    .await
    .expect("启动 HubServer 成功");

    let mcp_url = format!("{HTTP_LOCAL_TEST}{}/mcp", hub.mcp_port());
    let panel_base = format!("{HTTP_LOCAL_TEST}{}", hub.panel_port().unwrap());
    let panel_tok = hub.panel_token().to_string();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let init_resp = client
        .post(&mcp_url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "t03-test", "version": "1.0" } }
        }))
        .send()
        .await
        .unwrap();
    let sid = init_resp
        .headers()
        .get("mcp-session-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    // 1. 初始空闲态应返回 runningCalls == 0
    let idle_snap: Value = client
        .get(format!("{panel_base}/api/sessions"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let idle_rc = idle_snap["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["sessionId"].as_str() == Some(sid.as_str()))
        .and_then(|s| s.get("runningCalls"))
        .and_then(Value::as_u64);
    assert_eq!(
        idle_rc,
        Some(0),
        "GET /api/sessions 应对空闲会话透传 runningCalls == 0: {idle_snap}"
    );

    // 2. 发起运行中的 bash 调用，期间轮询观测到 runningCalls >= 1
    let c2 = client.clone();
    let mcp_url2 = mcp_url.clone();
    let sid2 = sid.clone();
    let slow_call = tokio::spawn(async move {
        c2.post(&mcp_url2)
            .header("Authorization", format!("Bearer {token}"))
            .header("Accept", "application/json, text/event-stream")
            .header("Mcp-Session-Id", &sid2)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "bash", "arguments": { "command": "sleep 0.5 && echo ok" } }
            }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });

    let mut saw_running = false;
    for _ in 0..60 {
        let snap: Value = client
            .get(format!("{panel_base}/api/sessions"))
            .header("X-Nexus-Panel-Token", &panel_tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let rc = snap["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["sessionId"].as_str() == Some(sid.as_str()))
            .and_then(|s| s.get("runningCalls"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if rc >= 1 {
            saw_running = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(saw_running, "工具运行期间 GET /api/sessions 应返回 runningCalls >= 1");

    let call_res = slow_call.await.unwrap();
    assert_ne!(call_res["result"]["isError"].as_bool(), Some(true));

    // 3. 工具结束后 runningCalls 归零
    let done_snap: Value = client
        .get(format!("{panel_base}/api/sessions"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let done_rc = done_snap["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["sessionId"].as_str() == Some(sid.as_str()))
        .and_then(|s| s.get("runningCalls"))
        .and_then(Value::as_u64);
    assert_eq!(done_rc, Some(0), "工具调用结束后 runningCalls 应归零");

    hub.shutdown(false).await;
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn ticket01_reserved_default_target_routing_and_normalization() {
    let tmp = std::env::temp_dir().join(format!(
        "nexus-hub-default-t01-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let root = tmp.join("default-root");
    let sibling_dir = root.join("sibling-ref");
    let repo_a = root.join("repo-a");
    std::fs::create_dir_all(&sibling_dir).unwrap();
    std::fs::create_dir_all(&repo_a).unwrap();
    std::fs::write(sibling_dir.join("ref.txt"), "hello sibling default\n").unwrap();
    std::fs::write(repo_a.join("a.txt"), "from repo a\n").unwrap();

    let (mcp_listener, test_mcp_port, panel_listener, test_panel_port) =
        HubServer::bind_test_port_pair(true).await;

    let root_norm = root.to_string_lossy().replace('\\', "/");
    let cfg_path = tmp.join("config.json");
    let token = "default_t01_secret_token_1234567890";
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": root_norm,
            "dataDir": tmp.to_string_lossy().replace('\\', "/"),
            "port": test_mcp_port,
            "panelPort": test_panel_port,
            "token": token,
            "ingressMode": "any",
            "requireTargetBinding": false,
            "targets": {
                "prj_alpha": {
                    "id": "prj_alpha",
                    "nodeId": "local",
                    "path": repo_a.to_string_lossy().replace('\\', "/"),
                    "label": "子仓库A"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_path.clone(),
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        mcp_listener,
        Some(panel_listener),
    )
    .await
    .expect("启动 HubServer 成功");

    let mcp_url = format!("{HTTP_LOCAL_TEST}{}/mcp", hub.mcp_port());
    let panel_port = hub.panel_port().unwrap();
    let panel_origin = format!("{HTTP_LOCAL_TEST}{panel_port}");
    let panel_host = format!("127.0.0.1:{panel_port}");
    let panel_tok = hub.panel_token().to_string();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. POST /api/targets 拒绝新建名为 default / Default 的自定义工作目标（返回 400）
    for bad_id in ["default", "Default", "DEFAULT", " default "] {
        let r = client
            .post(format!("{panel_origin}/api/targets"))
            .header("Host", &panel_host)
            .header("Origin", &panel_origin)
            .header("X-Nexus-Panel-Token", &panel_tok)
            .json(&json!({
                "id": bad_id,
                "nodeId": "local",
                "path": root_norm,
                "label": "非法保留目标"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            400,
            "POST /api/targets 应拒绝保留字 {bad_id:?}"
        );
    }

    let init_resp = client
        .post(&mcp_url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "gemini", "version": "1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    let sid = init_resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .to_string();

    let call_mcp = |id: u64, method: &str, params: Value| {
        let client = client.clone();
        let mcp_url = mcp_url.clone();
        let sid = sid.clone();
        let method = method.to_string();
        async move {
            client
                .post(&mcp_url)
                .header("Authorization", format!("Bearer {token}"))
                .header("Accept", "application/json, text/event-stream")
                .header("Mcp-Session-Id", &sid)
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": method,
                    "params": params
                }))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };

    // 2. targets 非空时省略 target_id 仍拦截，且报错展示 default（默认工作区）: <defaultRoot>
    let miss_res = call_mcp(
        2,
        "tools/call",
        json!({ "name": "read", "arguments": { "path": "sibling-ref/ref.txt" } }),
    )
    .await;
    assert_eq!(miss_res["result"]["isError"].as_bool(), Some(true));
    let miss_txt = miss_res["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        miss_txt.contains(&format!("default（默认工作区）: {root_norm}"))
            && miss_txt.contains("prj_alpha（子仓库A）"),
        "漏传 target_id 报错应列出 default（默认工作区）及路径与命名目标: {miss_txt}"
    );

    // 3. 传 "default" / "DEFAULT" / " default " 覆盖 8 个必填目标工具
    let read_res = call_mcp(
        3,
        "tools/call",
        json!({ "name": "read", "arguments": { "path": "sibling-ref/ref.txt", "target_id": "default" } }),
    )
    .await;
    assert_ne!(read_res["result"]["isError"].as_bool(), Some(true), "read(default) 应成功: {read_res}");
    assert!(read_res["result"]["content"][0]["text"].as_str().unwrap().contains("hello sibling default"));

    let write_res = call_mcp(
        4,
        "tools/call",
        json!({ "name": "write", "arguments": { "path": "sibling-ref/w.txt", "content": "line1\n", "target_id": "DEFAULT" } }),
    )
    .await;
    assert_ne!(write_res["result"]["isError"].as_bool(), Some(true), "write(DEFAULT) 应成功: {write_res}");

    let edit_res = call_mcp(
        5,
        "tools/call",
        json!({ "name": "edit", "arguments": { "path": "sibling-ref/w.txt", "old_string": "line1", "new_string": "line2", "target_id": " default " } }),
    )
    .await;
    assert_ne!(edit_res["result"]["isError"].as_bool(), Some(true), "edit( default ) 应成功: {edit_res}");
    assert_eq!(std::fs::read_to_string(sibling_dir.join("w.txt")).unwrap(), "line2\n");

    let glob_res = call_mcp(
        6,
        "tools/call",
        json!({ "name": "glob", "arguments": { "pattern": "sibling-ref/*.txt", "target_id": "default" } }),
    )
    .await;
    assert_ne!(glob_res["result"]["isError"].as_bool(), Some(true), "glob(default) 应成功: {glob_res}");
    assert!(glob_res["result"]["content"][0]["text"].as_str().unwrap().contains("sibling-ref/ref.txt"));

    let grep_res = call_mcp(
        7,
        "tools/call",
        json!({ "name": "grep", "arguments": { "pattern": "line2", "path": "sibling-ref", "target_id": "DEFAULT" } }),
    )
    .await;
    assert_ne!(grep_res["result"]["isError"].as_bool(), Some(true), "grep(DEFAULT) 应成功: {grep_res}");
    assert!(grep_res["result"]["content"][0]["text"].as_str().unwrap().contains("line2"));

    let bash_res = call_mcp(
        8,
        "tools/call",
        json!({ "name": "bash", "arguments": { "command": "echo default-bash-ok", "cwd": "sibling-ref", "target_id": "default" } }),
    )
    .await;
    assert_ne!(bash_res["result"]["isError"].as_bool(), Some(true), "bash(default) 应成功: {bash_res}");
    assert!(bash_res["result"]["content"][0]["text"].as_str().unwrap().contains("default-bash-ok"));

    let job_start_res = call_mcp(
        9,
        "tools/call",
        json!({ "name": "job_start", "arguments": { "command": "echo default-job-ok", "cwd": "sibling-ref", "target_id": "default" } }),
    )
    .await;
    assert_ne!(job_start_res["result"]["isError"].as_bool(), Some(true), "job_start(default) 应成功: {job_start_res}");
    let job_out_res = call_mcp(
        10,
        "tools/call",
        json!({ "name": "job_output", "arguments": { "target_id": "default" } }),
    )
    .await;
    assert_ne!(job_out_res["result"]["isError"].as_bool(), Some(true), "job_output(default) 应成功: {job_out_res}");

    // 4. file_transfer: default -> prj_alpha, prj_alpha -> default (含失败路径), default -> default
    let ft_def_to_a = call_mcp(
        11,
        "tools/call",
        json!({
            "name": "file_transfer",
            "arguments": {
                "src_path": "sibling-ref/ref.txt",
                "dst_path": "from-default.txt",
                "src_target_id": "default",
                "dst_target_id": "prj_alpha"
            }
        }),
    )
    .await;
    assert_ne!(ft_def_to_a["result"]["isError"].as_bool(), Some(true), "file_transfer(default->prj_alpha) 应成功: {ft_def_to_a}");
    assert_eq!(std::fs::read_to_string(repo_a.join("from-default.txt")).unwrap(), "hello sibling default\n");

    let ft_a_to_def = call_mcp(
        12,
        "tools/call",
        json!({
            "name": "file_transfer",
            "arguments": {
                "src_path": "a.txt",
                "dst_path": "sibling-ref/from-a.txt",
                "src_target_id": "prj_alpha",
                "dst_target_id": "DEFAULT"
            }
        }),
    )
    .await;
    assert_ne!(ft_a_to_def["result"]["isError"].as_bool(), Some(true), "file_transfer(prj_alpha->DEFAULT) 应成功: {ft_a_to_def}");
    assert_eq!(std::fs::read_to_string(sibling_dir.join("from-a.txt")).unwrap(), "from repo a\n");

    // 失败路径（dst 已存在且 overwrite=false）：src=prj_alpha, dst=default 仍应归属 prj_alpha
    let ft_a_to_def_fail = call_mcp(
        13,
        "tools/call",
        json!({
            "name": "file_transfer",
            "arguments": {
                "src_path": "a.txt",
                "dst_path": "sibling-ref/from-a.txt",
                "src_target_id": "prj_alpha",
                "dst_target_id": "default",
                "overwrite": false
            }
        }),
    )
    .await;
    assert_eq!(ft_a_to_def_fail["result"]["isError"].as_bool(), Some(true));

    // 双侧均为 default
    let ft_def_to_def = call_mcp(
        14,
        "tools/call",
        json!({
            "name": "file_transfer",
            "arguments": {
                "src_path": "sibling-ref/ref.txt",
                "dst_path": "sibling-ref/copy.txt",
                "src_target_id": "default",
                "dst_target_id": " default "
            }
        }),
    )
    .await;
    assert_ne!(ft_def_to_def["result"]["isError"].as_bool(), Some(true), "file_transfer(default->default) 应成功: {ft_def_to_def}");

    // 5. 开启 requireTargetBinding: true 后拒绝 default 且报错不列出 default（默认工作区）
    let policy_resp = client
        .post(format!("{panel_origin}/api/targets/policy"))
        .header("Host", &panel_host)
        .header("Origin", &panel_origin)
        .header("X-Nexus-Panel-Token", &panel_tok)
        .json(&json!({ "requireTargetBinding": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(policy_resp.status(), 200);

    let strict_read = call_mcp(
        15,
        "tools/call",
        json!({ "name": "read", "arguments": { "path": "sibling-ref/ref.txt", "target_id": "default" } }),
    )
    .await;
    assert_eq!(strict_read["result"]["isError"].as_bool(), Some(true));
    let strict_read_txt = strict_read["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        strict_read_txt.contains("requireTargetBinding") && !strict_read_txt.contains("default（默认工作区）"),
        "requireTargetBinding=true 拒绝 default 时应说明原因且列表不含 default（默认工作区）: {strict_read_txt}"
    );

    let strict_ft = call_mcp(
        16,
        "tools/call",
        json!({
            "name": "file_transfer",
            "arguments": {
                "src_path": "sibling-ref/ref.txt",
                "dst_path": "x.txt",
                "src_target_id": "default",
                "dst_target_id": "prj_alpha"
            }
        }),
    )
    .await;
    assert_eq!(strict_ft["result"]["isError"].as_bool(), Some(true));

    let strict_init = client
        .post(&mcp_url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 100,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "gemini", "version": "1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    let sid_strict = strict_init
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .to_string();
    let strict_miss: Value = client
        .post(&mcp_url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &sid_strict)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 17,
            "method": "tools/call",
            "params": { "name": "read", "arguments": { "path": "a.txt" } }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(strict_miss["result"]["isError"].as_bool(), Some(true));
    let strict_miss_txt = strict_miss["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        !strict_miss_txt.contains("default（默认工作区）") && strict_miss_txt.contains("prj_alpha（子仓库A）"),
        "requireTargetBinding=true 缺参报错不应展示 default（默认工作区）: {strict_miss_txt}"
    );

    hub.shutdown(false).await;

    // 6. 直查 history.db 断言 tool_calls.target_id 归一化结果
    let conn = rusqlite::Connection::open(tmp.join("history.db")).unwrap();
    let mut stmt = conn
        .prepare("SELECT tool, target_id, status FROM tool_calls WHERE session_id = ?1 ORDER BY started_at ASC, id ASC")
        .unwrap();
    let rows: Vec<(String, Option<String>, String)> = stmt
        .query_map([&sid], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();

    for (tool, tid, _) in &rows {
        assert!(
            tid.as_deref().is_none_or(|t| !t.trim().eq_ignore_ascii_case("default")),
            "history.db tool_calls.target_id 不得残留 default 变体: tool={tool}, target_id={tid:?}"
        );
    }
    let ft_rows: Vec<(Option<String>, String)> = rows
        .iter()
        .filter(|(tool, _, _)| tool == "file_transfer")
        .map(|(_, tid, st)| (tid.clone(), st.clone()))
        .collect();
    // 5 次 file_transfer：
    // 1) default -> prj_alpha (ok): Some("prj_alpha")
    // 2) prj_alpha -> DEFAULT (ok): Some("prj_alpha")
    // 3) prj_alpha -> default (error): Some("prj_alpha")
    // 4) default -> " default " (ok): None（即使会话已被前序调用自动归组到 prj_alpha，仍不残留）
    // 5) requireTargetBinding=true default -> prj_alpha (error): Some("prj_alpha")
    assert_eq!(ft_rows.len(), 5, "应记录 5 次 file_transfer: {ft_rows:?}");
    assert_eq!(ft_rows[0].0.as_deref(), Some("prj_alpha"));
    assert_eq!(ft_rows[1].0.as_deref(), Some("prj_alpha"));
    assert_eq!(ft_rows[2].0.as_deref(), Some("prj_alpha"));
    assert_eq!(ft_rows[3].0, None);
    assert_eq!(ft_rows[4].0.as_deref(), Some("prj_alpha"));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn ticket02_target_bind_default_session_and_null_normalization() {
    let tmp = std::env::temp_dir().join(format!(
        "nexus-hub-default-t02-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let root = tmp.join("default-root");
    let sibling_dir = root.join("sibling-ref");
    let repo_a = root.join("repo-a");
    std::fs::create_dir_all(&sibling_dir).unwrap();
    std::fs::create_dir_all(&repo_a).unwrap();
    std::fs::write(sibling_dir.join("ref.txt"), "hello default bind\n").unwrap();
    std::fs::write(repo_a.join("a.txt"), "from repo a\n").unwrap();

    let (mcp_listener, test_mcp_port, panel_listener, test_panel_port) =
        HubServer::bind_test_port_pair(true).await;

    let root_norm = root.to_string_lossy().replace('\\', "/");
    let cfg_path = tmp.join("config.json");
    let token = "default_t02_secret_token_1234567890";
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": root_norm,
            "dataDir": tmp.to_string_lossy().replace('\\', "/"),
            "port": test_mcp_port,
            "panelPort": test_panel_port,
            "token": token,
            "ingressMode": "any",
            "requireTargetBinding": false,
            "targets": {
                "prj_alpha": {
                    "id": "prj_alpha",
                    "nodeId": "local",
                    "path": repo_a.to_string_lossy().replace('\\', "/"),
                    "label": "子仓库A"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_path.clone(),
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        mcp_listener,
        Some(panel_listener),
    )
    .await
    .expect("启动 HubServer 成功");

    let mcp_url = format!("{HTTP_LOCAL_TEST}{}/mcp", hub.mcp_port());
    let panel_port = hub.panel_port().unwrap();
    let panel_origin = format!("{HTTP_LOCAL_TEST}{panel_port}");
    let panel_host = format!("127.0.0.1:{panel_port}");
    let panel_tok = hub.panel_token().to_string();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let init_resp = client
        .post(&mcp_url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "gemini", "version": "1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    let sid = init_resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .to_string();

    let call_mcp = |id: u64, name: &str, arguments: Value| {
        let client = client.clone();
        let mcp_url = mcp_url.clone();
        let sid = sid.clone();
        let name = name.to_string();
        async move {
            client
                .post(&mcp_url)
                .header("Authorization", format!("Bearer {token}"))
                .header("Accept", "application/json, text/event-stream")
                .header("Mcp-Session-Id", &sid)
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "tools/call",
                    "params": { "name": name, "arguments": arguments }
                }))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };

    // 1. 未绑定态 target_bind{}（targets 非空，requireTargetBinding=false）
    let unbound_list = call_mcp(2, "target_bind", json!({})).await;
    assert_ne!(unbound_list["result"]["isError"].as_bool(), Some(true));
    let unbound_txt = unbound_list["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        !unbound_txt.contains("默认使用沙箱根"),
        "targets 非空未绑定态不应误称默认使用沙箱根: {unbound_txt}"
    );
    assert!(
        unbound_txt.contains("可用目标（共 2 个）：")
            && unbound_txt.contains(&format!("- default（默认工作区）: {root_norm}"))
            && unbound_txt.contains("- prj_alpha"),
        "target_bind{{}} 应展示 default（默认工作区）且总数与项数一致: {unbound_txt}"
    );

    // 2. target_bind(invalid_tid) 复用 format_available_targets 展示 default（默认工作区）
    let invalid_bind = call_mcp(3, "target_bind", json!({ "target_id": "nonexistent" })).await;
    assert_eq!(invalid_bind["result"]["isError"].as_bool(), Some(true));
    let invalid_txt = invalid_bind["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        invalid_txt.contains(&format!("default（默认工作区）: {root_norm}"))
            && invalid_txt.contains("prj_alpha（子仓库A）"),
        "无效目标报错应复用 format_available_targets: {invalid_txt}"
    );

    // 3. target_bind(target_id: " DEFAULT ") 显式绑定到默认工作区
    let bind_def = call_mcp(4, "target_bind", json!({ "target_id": " DEFAULT " })).await;
    assert_ne!(bind_def["result"]["isError"].as_bool(), Some(true), "target_bind(DEFAULT) 应成功: {bind_def}");
    let bind_def_txt = bind_def["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        bind_def_txt.contains("default（默认工作区）") && bind_def_txt.contains(&root_norm),
        "target_bind(DEFAULT) 回执应展示 default（默认工作区）与路径: {bind_def_txt}"
    );

    // 4. 绑定 default 后同会话省略 target_id 可直接读写默认工作区兄弟目录
    let read_omitted = call_mcp(5, "read", json!({ "path": "sibling-ref/ref.txt" })).await;
    assert_ne!(read_omitted["result"]["isError"].as_bool(), Some(true), "绑定 default 后免传 target_id 应成功: {read_omitted}");
    assert!(read_omitted["result"]["content"][0]["text"].as_str().unwrap().contains("hello default bind"));

    // 5. 同会话显式传 target_id: "prj_alpha" 调用 read 后，set_session_target_if_unbound 不得覆盖显式 default 绑定
    let read_alpha = call_mcp(6, "read", json!({ "path": "a.txt", "target_id": "prj_alpha" })).await;
    assert_ne!(read_alpha["result"]["isError"].as_bool(), Some(true));
    let read_omitted_again = call_mcp(7, "read", json!({ "path": "sibling-ref/ref.txt" })).await;
    assert_ne!(
        read_omitted_again["result"]["isError"].as_bool(),
        Some(true),
        "显式 default 绑定不应被命名目标单次调用的 CAS 自动回写覆盖: {read_omitted_again}"
    );

    // 6. target_bind{} 清晰展示当前绑定至 default（默认工作区），不误报已失效
    let bound_status = call_mcp(8, "target_bind", json!({})).await;
    let bound_status_txt = bound_status["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        bound_status_txt.contains("当前绑定目标：default（默认工作区）")
            && bound_status_txt.contains(&root_norm)
            && !bound_status_txt.contains("已失效"),
        "绑定 default 时 target_bind{{}} 应正确展示绑定态且不误报已失效: {bound_status_txt}"
    );

    // 7. GET /api/sessions 显式断言该会话存在且 targetId == null
    let sess_snap: Value = client
        .get(format!("{panel_origin}/api/sessions"))
        .header("Host", &panel_host)
        .header("X-Nexus-Panel-Token", &panel_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sess_entry = sess_snap["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["sessionId"].as_str() == Some(sid.as_str()))
        .expect("GET /api/sessions 应包含当前绑定 default 的会话");
    assert!(
        sess_entry.get("targetId").is_none_or(Value::is_null),
        "绑定 default 的会话在 GET /api/sessions 中应归一化为 targetId == null: {sess_entry}"
    );

    // 8. 热切换 requireTargetBinding: true -> fail-closed 拦截免参调用，target_bind{} 提示失效且隐藏 default
    let set_strict = client
        .post(format!("{panel_origin}/api/targets/policy"))
        .header("Host", &panel_host)
        .header("Origin", &panel_origin)
        .header("X-Nexus-Panel-Token", &panel_tok)
        .json(&json!({ "requireTargetBinding": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(set_strict.status(), 200);

    let strict_omitted = call_mcp(9, "read", json!({ "path": "sibling-ref/ref.txt" })).await;
    assert_eq!(strict_omitted["result"]["isError"].as_bool(), Some(true));
    let strict_omitted_txt = strict_omitted["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        strict_omitted_txt.contains("requireTargetBinding")
            && !strict_omitted_txt.contains("default（默认工作区）"),
        "热切换 requireTargetBinding=true 后应 fail-closed 拦截默认绑定会话的免参调用: {strict_omitted_txt}"
    );

    let strict_status = call_mcp(10, "target_bind", json!({})).await;
    let strict_status_txt = strict_status["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        strict_status_txt.contains("requireTargetBinding")
            && strict_status_txt.contains("失效")
            && strict_status_txt.contains("可用目标（共 1 个）：")
            && !strict_status_txt.contains("default（默认工作区）"),
        "热切换强隔离后 target_bind{{}} 应提示默认绑定已失效且列表隐藏 default: {strict_status_txt}"
    );

    let strict_bind_def = call_mcp(11, "target_bind", json!({ "target_id": "default" })).await;
    assert_eq!(strict_bind_def["result"]["isError"].as_bool(), Some(true));
    let strict_bind_def_txt = strict_bind_def["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        strict_bind_def_txt.contains("requireTargetBinding")
            && !strict_bind_def_txt.contains("default（默认工作区）"),
        "requireTargetBinding=true 时 target_bind(default) 应被拒绝且列表隐藏 default: {strict_bind_def_txt}"
    );

    let strict_invalid = call_mcp(12, "target_bind", json!({ "target_id": "nonexistent" })).await;
    assert_eq!(strict_invalid["result"]["isError"].as_bool(), Some(true));
    let strict_invalid_txt = strict_invalid["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        !strict_invalid_txt.contains("default（默认工作区）")
            && strict_invalid_txt.contains("prj_alpha（子仓库A）"),
        "requireTargetBinding=true 时无效目标报错应隐藏 default: {strict_invalid_txt}"
    );

    // 9. 切回 requireTargetBinding: false，执行 clear: true 恢复未绑定态
    let unset_strict = client
        .post(format!("{panel_origin}/api/targets/policy"))
        .header("Host", &panel_host)
        .header("Origin", &panel_origin)
        .header("X-Nexus-Panel-Token", &panel_tok)
        .json(&json!({ "requireTargetBinding": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(unset_strict.status(), 200);

    let clear_res = call_mcp(13, "target_bind", json!({ "clear": true })).await;
    assert_ne!(clear_res["result"]["isError"].as_bool(), Some(true));
    let clear_txt = clear_res["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        !clear_txt.contains("后续将默认使用沙箱根")
            && clear_txt.contains("target_id")
            && clear_txt.contains("\"default\""),
        "targets 非空时 clear: true 文案应准确提示需传 target_id（含 default）或重新绑定: {clear_txt}"
    );

    let after_clear_read = call_mcp(14, "read", json!({ "path": "sibling-ref/ref.txt" })).await;
    assert_eq!(
        after_clear_read["result"]["isError"].as_bool(),
        Some(true),
        "clear: true 后省略 target_id 应重新被 ADR-0021 拦截: {after_clear_read}"
    );

    // 10. targets 为空且 requireTargetBinding != true 时，target_bind{} 仍列出 default（默认工作区）且总数为 1
    let del_alpha = client
        .delete(format!("{panel_origin}/api/targets/prj_alpha"))
        .header("Host", &panel_host)
        .header("Origin", &panel_origin)
        .header("X-Nexus-Panel-Token", &panel_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(del_alpha.status(), 200);

    let empty_targets_list = call_mcp(15, "target_bind", json!({})).await;
    let empty_targets_txt = empty_targets_list["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        empty_targets_txt.contains("可用目标（共 1 个）：")
            && empty_targets_txt.contains(&format!("- default（默认工作区）: {root_norm}")),
        "targets 为空且 requireTargetBinding!=true 时 target_bind{{}} 仍应列出 default（共 1 个）: {empty_targets_txt}"
    );

    hub.shutdown(false).await;

    // 11. 直查 history.db 断言 sessions.target_id 为 NULL
    let conn = rusqlite::Connection::open(tmp.join("history.db")).unwrap();
    let db_tid: Option<String> = conn
        .query_row(
            "SELECT target_id FROM sessions WHERE session_id = ?1",
            [&sid],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(db_tid, None, "history.db sessions.target_id 应归一化为 NULL");

    // 12. 显式验证 SessionRegistry::bind_session_default_target 递增 target_binding_gen 并与 set_session_target_if_unbound 互斥
    let cas_reg = crate::sessions::SessionRegistry::new(tmp.join("cas-default-sessions.json"));
    let cas_sid = cas_reg.open_session(Some("gemini".to_string()));
    let gen0 = cas_reg.get_session_target_binding_gen(&cas_sid);
    assert!(cas_reg.bind_session_default_target(&cas_sid));
    let gen1 = cas_reg.get_session_target_binding_gen(&cas_sid);
    assert!(gen1 > gen0, "bind_session_default_target 应递增 target_binding_gen");
    assert!(cas_reg.is_session_default_target_bound(&cas_sid));
    assert_eq!(cas_reg.get_session_target(&cas_sid), None);
    assert!(
        !cas_reg.set_session_target_if_unbound(&cas_sid, gen1, "prj_alpha"),
        "即使持有最新 gen，default_target_bound=true 时 set_session_target_if_unbound 也必须拒绝覆写"
    );
    assert!(cas_reg.set_session_target(&cas_sid, None));
    assert!(!cas_reg.is_session_default_target_bound(&cas_sid));
    let gen2 = cas_reg.get_session_target_binding_gen(&cas_sid);
    assert!(cas_reg.set_session_target_if_unbound(&cas_sid, gen2, "prj_alpha"));
    assert_eq!(cas_reg.get_session_target(&cas_sid).as_deref(), Some("prj_alpha"));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn v4_t01_job_output_tail_only_75s_wait_and_terminal_history_backfill() {
    let tmp = std::env::temp_dir().join(format!(
        "nexus-hub-v4-t01-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let root = tmp.join("ws");
    std::fs::create_dir_all(&root).unwrap();

    // 先验证 HistoryDb: output_raw_len 双 SELECT 分支查询与等长尾窗不反向覆盖头部快照
    {
        let hist_dir = tmp.join("unit-hist");
        let (hdb, _) = crate::history_db::HistoryDb::open(&hist_dir, 7).unwrap();
        let started = crate::oauth::now_ms();
        let jkey = crate::history_db::make_job_history_key("local", "job-88", started);
        let head_8k = format!("HEAD_SNAP_{}", "A".repeat(8_182));
        let tail_8k = format!("TAIL_SNAP_{}", "Z".repeat(8_182));
        assert_eq!(head_8k.len(), 8_192);
        assert_eq!(tail_8k.len(), 8_192);

        let mut base_row = crate::history_db::PersistedJobRow {
            job_key: jkey.clone(),
            job_id: "job-88".into(),
            node_id: "local".into(),
            node_label: "本机主控".into(),
            pid: Some(100),
            origin: "job_start".into(),
            status: "running".into(),
            exit_code: None,
            terminated_reason: None,
            started_at_ms: started,
            updated_at_ms: started,
            elapsed_ms: 10,
            total_bytes: 16_384,
            omitted_bytes: 0,
            spill_capped: false,
            cwd: None,
            scope: None,
            target_id: None,
            target_label: None,
            session_id: None,
            command_summary: "echo test".into(),
            command: "echo test".into(),
            output_raw_len: 0,
            output: Some(head_8k.clone()),
        };
        hdb.upsert_job(base_row.clone());

        // 等长 8192 尾窗不得覆盖已存 8192 头部快照
        base_row.status = "exited".into();
        base_row.exit_code = Some(0);
        base_row.output = Some(tail_8k);
        hdb.upsert_job(base_row.clone());
        hdb.flush_sync(std::time::Duration::from_millis(200));

        let by_pair = hdb.get_job_with_output(None, "local", "job-88").unwrap();
        let by_key = hdb
            .get_job_with_output(Some(&jkey), "local", "job-88")
            .unwrap();
        let list_rows = hdb.query_jobs_history(false, 10);
        assert_eq!(by_pair.output_raw_len, 8_192);
        assert_eq!(by_key.output_raw_len, 8_192);
        assert_eq!(list_rows[0].output_raw_len, 8_192);
        assert_eq!(by_pair.output.as_deref(), Some(head_8k.as_str()));
        assert_eq!(by_key.output.as_deref(), Some(head_8k.as_str()));

        // 更长完整快照（> 8192）允许正常升级覆盖
        let full_10k = format!("{head_8k}_FULL_TAIL_END");
        base_row.output = Some(full_10k.clone());
        hdb.upsert_job(base_row);
        hdb.shutdown_flush(std::time::Duration::from_secs(2));
        let (hdb2, _) = crate::history_db::HistoryDb::open(&hist_dir, 7).unwrap();
        let upgraded = hdb2
            .get_job_with_output(Some(&jkey), "local", "job-88")
            .unwrap();
        assert_eq!(upgraded.output_raw_len, full_10k.len());
        assert_eq!(upgraded.output.as_deref(), Some(full_10k.as_str()));
        hdb2.shutdown_flush(std::time::Duration::from_secs(2));
    }

    let (mcp_listener, test_mcp_port, panel_listener, test_panel_port) =
        HubServer::bind_test_port_pair(true).await;
    let root_norm = root.to_string_lossy().replace('\\', "/");
    let data_dir = tmp.join("hub-data");
    let cfg_path = tmp.join("config.json");
    let token = "v4_t01_super_secret_mcp_token_9876543210";
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": root_norm,
            "dataDir": data_dir.to_string_lossy().replace('\\', "/"),
            "port": test_mcp_port,
            "panelPort": test_panel_port,
            "token": token,
            "ingressMode": "any"
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_path.clone(),
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        mcp_listener,
        Some(panel_listener),
    )
    .await
    .expect("启动 HubServer 成功");

    let mcp_url = format!("{HTTP_LOCAL_TEST}{}/mcp", hub.mcp_port());
    let panel_port = hub.panel_port().unwrap();
    let panel_origin = format!("{HTTP_LOCAL_TEST}{panel_port}");
    let panel_host = format!("127.0.0.1:{panel_port}");
    let panel_tok = hub.panel_token().to_string();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let init_resp = client
        .post(&mcp_url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "gemini", "version": "1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    let sid = init_resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .to_string();

    let call_mcp = |id: u64, name: &str, arguments: Value| {
        let client = client.clone();
        let mcp_url = mcp_url.clone();
        let sid = sid.clone();
        let name = name.to_string();
        async move {
            client
                .post(&mcp_url)
                .header("Authorization", format!("Bearer {token}"))
                .header("Accept", "application/json, text/event-stream")
                .header("Mcp-Session-Id", &sid)
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "tools/call",
                    "params": { "name": name, "arguments": arguments }
                }))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };

    // 1. tools/list 校验 wait_ms.maximum == 75000 与 tail_only
    let list_resp: Value = client
        .post(&mcp_url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &sid)
        .json(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let job_out_schema = list_resp["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"].as_str() == Some("job_output"))
        .expect("tools/list 应包含 job_output");
    assert_eq!(
        job_out_schema["inputSchema"]["properties"]["wait_ms"]["maximum"].as_u64(),
        Some(75_000)
    );
    assert_eq!(
        job_out_schema["inputSchema"]["properties"]["tail_only"]["type"].as_str(),
        Some("boolean")
    );

    // 2. 参数互斥与概览列表校验
    let conflict_res = call_mcp(
        3,
        "job_output",
        json!({ "job_id": "job-1", "tail_only": true, "offset": 0 }),
    )
    .await;
    assert_eq!(conflict_res["result"]["isError"].as_bool(), Some(true));

    let overview_tail_err = call_mcp(4, "job_output", json!({ "tail_only": true })).await;
    assert_eq!(overview_tail_err["result"]["isError"].as_bool(), Some(true));

    let overview_compat_ok =
        call_mcp(5, "job_output", json!({ "offset": 0, "wait_ms": 0 })).await;
    assert_ne!(overview_compat_ok["result"]["isError"].as_bool(), Some(true));

    let over_75s_err = call_mcp(
        6,
        "job_output",
        json!({ "job_id": "job-1", "wait_ms": 75_001 }),
    )
    .await;
    assert_eq!(over_75s_err["result"]["isError"].as_bool(), Some(true));

    // 3. 启动长输出 + 含秘密凭据任务：运行期 tail_only + wait_for_exit 抑制正文；退出后仅吐 <=8192 UTF-8 尾窗且回填完整脱敏历史
    let big_file = root.join("big_cn.txt");
    let big_payload = format!(
        "EARLY_HEAD_MARKER_{}\nSECRET_LEAK={token}\n{}\nFINAL_SUMMARY_OK\n",
        "前序常规日志_".repeat(120),
        "汉".repeat(3200)
    );
    std::fs::write(&big_file, &big_payload).unwrap();

    let extract_jid = |resp: &Value| -> String {
        let txt = resp["result"]["content"][0]["text"].as_str().unwrap();
        txt.split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .find(|w| w.starts_with("job-"))
            .expect("job_start 应返回 job-N")
            .to_string()
    };

    let start_tail = call_mcp(
        7,
        "job_start",
        json!({ "command": "cat big_cn.txt; sleep 0.55; echo ALL_DONE_EXIT" }),
    )
    .await;
    let jid_tail = extract_jid(&start_tail);

    // 运行期等待超时：仅输出状态头与运行提示（含字节数），不吐正文，不含 offset= 续读提示
    let mid_res = call_mcp(
        8,
        "job_output",
        json!({
            "job_id": jid_tail,
            "tail_only": true,
            "wait_for_exit": true,
            "wait_ms": 40
        }),
    )
    .await;
    let mid_txt = mid_res["result"]["content"][0]["text"].as_str().unwrap();
    assert!(mid_txt.contains("status: running"), "预期仍在运行: {mid_txt}");
    assert!(mid_txt.contains("字节"), "运行期提示应携带当前已产出字节数: {mid_txt}");
    assert!(
        !mid_txt.contains("EARLY_HEAD_MARKER")
            && !mid_txt.contains("FINAL_SUMMARY_OK")
            && !mid_txt.contains("汉"),
        "tail_only + wait_for_exit 运行期应抑制中途正文: {mid_txt}"
    );
    assert!(!mid_txt.contains("offset="), "tail_only 不得输出 offset= 续读提示: {mid_txt}");

    // 等待至退出（传 wait_ms=75000 校验 75s 上限放行）：返回 <=8192 字节尾窗 + [尾窗模式...]，无 offset=
    let done_res = call_mcp(
        9,
        "job_output",
        json!({
            "job_id": jid_tail,
            "tail_only": true,
            "wait_for_exit": true,
            "wait_ms": 75_000
        }),
    )
    .await;
    assert_ne!(done_res["result"]["isError"].as_bool(), Some(true), "75s wait_ms 应成功: {done_res}");
    let done_txt = done_res["result"]["content"][0]["text"].as_str().unwrap();
    assert!(done_txt.contains("status: exited") && done_txt.contains("exit_code: 0"));
    assert!(done_txt.contains("FINAL_SUMMARY_OK") && done_txt.contains("ALL_DONE_EXIT"));
    assert!(!done_txt.contains("EARLY_HEAD_MARKER"), "尾窗不应带出前序头部日志");
    assert!(done_txt.contains("[尾窗模式：仅展示末尾 "), "超 8192 字节应附尾窗提示: {done_txt}");
    assert!(!done_txt.contains("offset="), "tail_only 退出响应也不得含 offset= 提示: {done_txt}");
    assert!(!done_txt.contains('\u{FFFD}'));

    // 4. 短输出与空输出 tail_only：不附尾窗截断提示，不含 offset=
    let start_short = call_mcp(10, "job_start", json!({ "command": "printf 'short-ok'" })).await;
    let jid_short = extract_jid(&start_short);
    let short_res = call_mcp(
        11,
        "job_output",
        json!({ "job_id": jid_short, "tail_only": true, "wait_for_exit": true, "wait_ms": 5_000 }),
    )
    .await;
    let short_txt = short_res["result"]["content"][0]["text"].as_str().unwrap();
    assert!(short_txt.contains("short-ok"));
    assert!(!short_txt.contains("[尾窗模式") && !short_txt.contains("offset="));

    let start_empty = call_mcp(12, "job_start", json!({ "command": "true" })).await;
    let jid_empty = extract_jid(&start_empty);
    let empty_res = call_mcp(
        13,
        "job_output",
        json!({ "job_id": jid_empty, "tail_only": true, "wait_for_exit": true, "wait_ms": 5_000 }),
    )
    .await;
    let empty_txt = empty_res["result"]["content"][0]["text"].as_str().unwrap();
    assert!(empty_txt.contains("（无输出）"));
    assert!(!empty_txt.contains("[尾窗模式") && !empty_txt.contains("offset="));

    // 5. offset > 0 分段读取含秘密凭据任务：退出时同样触发一次性完整脱敏快照回填
    let start_seg = call_mcp(14, "job_start", json!({ "command": "cat big_cn.txt" })).await;
    let jid_seg = extract_jid(&start_seg);
    let seg_res = call_mcp(
        15,
        "job_output",
        json!({ "job_id": jid_seg, "offset": 64, "wait_for_exit": true, "wait_ms": 10_000 }),
    )
    .await;
    assert!(
        seg_res["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("status: exited")
    );

    // 6. 验证 /api/jobs/:id/output?offset=32 在历史快照为空时（含此前回填失败留空）能重试补齐全文，且脱敏缩短长度后 /api/jobs 不重复回填
    let start_panel_retry =
        call_mcp(16, "job_start", json!({ "command": "cat big_cn.txt" })).await;
    let jid_panel_retry = extract_jid(&start_panel_retry);
    // 等待子进程退出但不调 offset=0，直接经面板 /api/jobs/:id/output?offset=32 观测 exited 触发回填
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let p_resp: Value = client
            .get(format!("{panel_origin}/api/jobs/{jid_panel_retry}/output?offset=32"))
            .header("Host", &panel_host)
            .header("X-Nexus-Panel-Token", &panel_tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if p_resp["status"].as_str() == Some("exited") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "jid_panel_retry 未退出");
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }

    // 调一次 GET /api/jobs，并验证：若某已退出任务因回填失败导致 output_raw_len == 0，/api/jobs 会异步重试补齐；
    // 一旦 output_raw_len > 0（即便因凭据脱敏缩短使 output_raw_len < total_bytes），后续 /api/jobs 不再重复触发回填
    {
        let conn = rusqlite::Connection::open(tmp.join("history.db")).unwrap();
        // 将 jid_seg 人为置回 status='exited', output_raw_len=0, output_blob=X'' 模拟上一次零等待回填 RPC 异常失败留空
        conn.execute(
            "UPDATE jobs_history SET status = 'exited', output_raw_len = 0, output_encoding = 0, output_blob = X'' WHERE job_id = ?1",
            [&jid_seg],
        )
        .unwrap();
    }
    let jobs_snap: Value = client
        .get(format!("{panel_origin}/api/jobs"))
        .header("Host", &panel_host)
        .header("X-Nexus-Panel-Token", &panel_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(jobs_snap["jobs"].as_array().unwrap().len() >= 3);

    // 等待 /api/jobs 后台异步回填将 jid_seg 补齐
    let retry_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let conn = rusqlite::Connection::open(tmp.join("history.db")).unwrap();
        let len_now: i64 = conn
            .query_row(
                "SELECT output_raw_len FROM jobs_history WHERE job_id = ?1",
                [&jid_seg],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if len_now > 9_000 {
            break;
        }
        assert!(
            std::time::Instant::now() < retry_deadline,
            "/api/jobs 未对 status=exited && output_raw_len=0 的任务重试回填，当前 len={len_now}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }

    // 证伪重复回填：将 jid_tail 的 output_raw_len 故意调为比真实脱敏长度再大 10 字节但不超过 total_bytes，
    // 实际上更直接：把 jid_tail 在 SQLite 中的 updated_at_ms 与哨兵 output_raw_len 记下，
    // 把 output_raw_len 设为 100（模拟脱敏大幅缩短，100 < 真实脱敏长度 11000 < total_bytes），
    // 若 /api/jobs 错误按 output_raw_len < total_bytes 重复触发回填，11000 > 100 会覆写掉 output_raw_len=100！
    let real_tail_len: i64 = {
        let conn = rusqlite::Connection::open(tmp.join("history.db")).unwrap();
        let len: i64 = conn
            .query_row(
                "SELECT output_raw_len FROM jobs_history WHERE job_id = ?1",
                [&jid_tail],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "UPDATE jobs_history SET output_raw_len = 100 WHERE job_id = ?1",
            [&jid_tail],
        )
        .unwrap();
        len
    };
    let _jobs_snap2: Value = client
        .get(format!("{panel_origin}/api/jobs"))
        .header("Host", &panel_host)
        .header("X-Nexus-Panel-Token", &panel_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(180)).await;
    {
        let conn = rusqlite::Connection::open(tmp.join("history.db")).unwrap();
        let still_100: i64 = conn
            .query_row(
                "SELECT output_raw_len FROM jobs_history WHERE job_id = ?1",
                [&jid_tail],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            still_100, 100,
            "status=exited && output_raw_len > 0（即便大幅小于 total_bytes）时，/api/jobs 绝不应重复触发回填 RPC"
        );
        conn.execute(
            "UPDATE jobs_history SET output_raw_len = ?1 WHERE job_id = ?2",
            rusqlite::params![real_tail_len, &jid_tail],
        )
        .unwrap();
    }

    // 7. 关闭并重启全新 HubServer（清空实时内存 JobRegistry），经 GET /api/jobs/:id/output 验证三类任务均保留完整脱敏输出且绝不泄漏 token
    hub.shutdown(false).await;

    {
        let conn = rusqlite::Connection::open(tmp.join("history.db")).unwrap();
        for check_jid in [&jid_tail, &jid_seg, &jid_panel_retry] {
            let (st, raw_len, tot): (String, i64, i64) = conn
                .query_row(
                    "SELECT status, output_raw_len, total_bytes FROM jobs_history WHERE job_id = ?1",
                    [check_jid],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert_eq!(st, "exited");
            assert!(
                raw_len > 9_000 && raw_len < tot,
                "{check_jid} 脱敏后 output_raw_len({raw_len}) 应大于 8192 尾窗且小于原始 total_bytes({tot})"
            );
        }
    }

    let (mcp_listener2, _, panel_listener2, _) = HubServer::bind_test_port_pair(true).await;
    let mut hub2 = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_path.clone(),
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        mcp_listener2,
        Some(panel_listener2),
    )
    .await
    .expect("重启 HubServer 成功");
    let panel_port2 = hub2.panel_port().unwrap();
    let panel_origin2 = format!("{HTTP_LOCAL_TEST}{panel_port2}");
    let panel_host2 = format!("127.0.0.1:{panel_port2}");
    let panel_tok2 = hub2.panel_token().to_string();

    for check_jid in [&jid_tail, &jid_seg, &jid_panel_retry] {
        let hist_out: Value = client
            .get(format!("{panel_origin2}/api/jobs/{check_jid}/output?offset=0&maxBytes=262144"))
            .header("Host", &panel_host2)
            .header("X-Nexus-Panel-Token", &panel_tok2)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let out_str = hist_out["output"].as_str().unwrap_or("");
        assert!(
            out_str.starts_with("EARLY_HEAD_MARKER_"),
            "重启后 {check_jid} 应能从 history.db 读到完整开头而非局部切片，实际开头: {:?}",
            &out_str[..out_str.len().min(60)]
        );
        assert!(out_str.contains("FINAL_SUMMARY_OK"));
        assert!(!out_str.contains(token), "{check_jid} 历史输出必须脱敏 token");
        assert!(out_str.contains("SECRET_LEAK=***"));
    }

    hub2.shutdown(false).await;
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn v4_t02_file_transfer_verified_move_across_five_topologies_and_guards() {
    use nexus_executor::PathGrant;
    use nexus_node::{NodeAgentOptions, redeem_pair_code_with_server, run_node_agent};
    use tokio::sync::watch;

    let tmp = std::env::temp_dir().join(format!(
        "nexus-hub-v4-t02-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let default_root = tmp.join("default-root");
    let local_proj = tmp.join("local-proj");
    let local_ro_ext = tmp.join("local-ro-ext");
    let node_a_rw1 = tmp.join("node-a-rw1");
    let node_a_rw2 = tmp.join("node-a-rw2");
    let node_a_ro = tmp.join("node-a-ro");
    let node_b_rw1 = tmp.join("node-b-rw1");
    for d in [
        &default_root,
        &local_proj,
        &local_ro_ext,
        &node_a_rw1,
        &node_a_rw2,
        &node_a_ro,
        &node_b_rw1,
    ] {
        std::fs::create_dir_all(d).unwrap();
    }

    let (mcp_listener, test_mcp_port, panel_listener, test_panel_port) =
        HubServer::bind_test_port_pair(true).await;
    let norm = |p: &std::path::Path| p.to_string_lossy().replace('\\', "/");
    let cfg_path = tmp.join("config.json");
    let token = "v4_t02_file_transfer_move_token_1234567890";
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": norm(&default_root),
            "port": test_mcp_port,
            "panelPort": test_panel_port,
            "token": token,
            "ingressMode": "any",
            "allowedPaths": [
                { "path": norm(&local_ro_ext), "readonly": true, "label": "本机只读外部目录" }
            ],
            "targets": {
                "prj_local": {
                    "id": "prj_local",
                    "nodeId": "local",
                    "path": norm(&local_proj),
                    "label": "本机子仓"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_path.clone(),
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        mcp_listener,
        Some(panel_listener),
    )
    .await
    .expect("启动 HubServer 成功");

    let mcp_port = hub.mcp_port();
    let mcp_url = format!("{HTTP_LOCAL_TEST}{mcp_port}/mcp");
    let panel_port = hub.panel_port().unwrap();
    let panel_origin = format!("{HTTP_LOCAL_TEST}{panel_port}");
    let panel_host = format!("127.0.0.1:{panel_port}");
    let panel_tok = hub.panel_token().to_string();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // 配对并启动两个受限远端工作节点（node A 含 2 个读写目录 + 1 个只读目录；node B 含 1 个读写目录）
    let spawn_restricted_node =
        async |label: &str, grants: Vec<PathGrant>| -> (String, watch::Sender<bool>, tokio::task::JoinHandle<()>) {
            let pair_resp: Value = client
                .post(format!("{panel_origin}/api/nodes/pair-code"))
                .header("Host", &panel_host)
                .header("Origin", &panel_origin)
                .header("X-Nexus-Panel-Token", &panel_tok)
                .json(&json!({
                    "label": label,
                    "hubUrl": format!("{HTTP_LOCAL_TEST}{mcp_port}")
                }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            let code = pair_resp["code"].as_str().unwrap();
            let hub_url = pair_resp["hubUrl"].as_str().unwrap();
            let mut creds = redeem_pair_code_with_server(code, Some(hub_url), None).await.unwrap();
            let nid = creds.node_id.clone();
            creds.local_grants = Some(grants);
            let (stop_tx, stop_rx) = watch::channel(false);
            let out_dir = tmp.join(format!("out-{nid}"));
            let handle = tokio::spawn(async move {
                let _ = run_node_agent(
                    NodeAgentOptions {
                        credentials: creds,
                        output_dir: Some(out_dir),
                    },
                    stop_rx,
                )
                .await;
            });
            for _ in 0..50 {
                let snap: Value = client
                    .get(format!("{panel_origin}/api/nodes"))
                    .header("Host", &panel_host)
                    .header("X-Nexus-Panel-Token", &panel_tok)
                    .send()
                    .await
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                if snap["nodes"]
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|n| n["id"] == nid && n["online"] == true))
                {
                    return (nid, stop_tx, handle);
                }
                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            }
            panic!("远端工作节点 {label} 未按时上线");
        };

    let (node_a_id, stop_a, handle_a) = spawn_restricted_node(
        "Node-A",
        vec![
            PathGrant {
                path: norm(&node_a_rw1),
                readonly: false,
                label: None,
            },
            PathGrant {
                path: norm(&node_a_rw2),
                readonly: false,
                label: None,
            },
            PathGrant {
                path: norm(&node_a_ro),
                readonly: true,
                label: None,
            },
        ],
    )
    .await;
    let (node_b_id, stop_b, handle_b) = spawn_restricted_node(
        "Node-B",
        vec![PathGrant {
            path: norm(&node_b_rw1),
            readonly: false,
            label: None,
        }],
    )
    .await;

    for (tid, nid, p) in [
        ("prj_a1", node_a_id.as_str(), norm(&node_a_rw1)),
        ("prj_a2", node_a_id.as_str(), norm(&node_a_rw2)),
        ("prj_a_ro", node_a_id.as_str(), norm(&node_a_ro)),
        ("prj_b1", node_b_id.as_str(), norm(&node_b_rw1)),
    ] {
        let r = client
            .post(format!("{panel_origin}/api/targets"))
            .header("Host", &panel_host)
            .header("Origin", &panel_origin)
            .header("X-Nexus-Panel-Token", &panel_tok)
            .json(&json!({ "id": tid, "nodeId": nid, "path": p }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
    }

    let init_resp = client
        .post(&mcp_url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "gemini", "version": "1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    let sid = init_resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .to_string();

    let call_mcp = |id: u64, name: &str, arguments: Value| {
        let client = client.clone();
        let mcp_url = mcp_url.clone();
        let sid = sid.clone();
        let name = name.to_string();
        async move {
            client
                .post(&mcp_url)
                .header("Authorization", format!("Bearer {token}"))
                .header("Accept", "application/json, text/event-stream")
                .header("Mcp-Session-Id", &sid)
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "tools/call",
                    "params": { "name": name, "arguments": arguments }
                }))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };

    // 1. 全 5 种拓扑校验后移动（default->local -> local->remoteA -> remoteA->remoteA -> remoteA->remoteB -> remoteB->local 覆盖）
    let payload = b"verified-five-topology-payload-v4-ticket02!";
    std::fs::write(default_root.join("step0.bin"), payload).unwrap();

    // 拓扑 1 (本机 default -> 本机 prj_local)
    let m1 = call_mcp(
        10,
        "file_transfer",
        json!({
            "src_target_id": "default",
            "src_path": "step0.bin",
            "dst_target_id": "prj_local",
            "dst_path": "step1.bin",
            "delete_source": true
        }),
    )
    .await;
    assert_ne!(m1["result"]["isError"].as_bool(), Some(true), "本机跨目标移动应成功: {m1}");
    assert!(m1["result"]["content"][0]["text"].as_str().unwrap().contains("已移动新建"));
    assert!(!default_root.join("step0.bin").exists());
    assert_eq!(std::fs::read(local_proj.join("step1.bin")).unwrap(), payload);

    // 拓扑 3 (本机 prj_local -> 远端 prj_a1)
    let m2 = call_mcp(
        11,
        "file_transfer",
        json!({
            "src_target_id": "prj_local",
            "src_path": "step1.bin",
            "dst_target_id": "prj_a1",
            "dst_path": "step2.bin",
            "delete_source": true
        }),
    )
    .await;
    assert_ne!(m2["result"]["isError"].as_bool(), Some(true), "本机->远端移动应成功: {m2}");
    assert!(!local_proj.join("step1.bin").exists());
    assert_eq!(std::fs::read(node_a_rw1.join("step2.bin")).unwrap(), payload);

    // 拓扑 2 (远端同节点 prj_a1 -> prj_a2)
    let m3 = call_mcp(
        12,
        "file_transfer",
        json!({
            "src_target_id": "prj_a1",
            "src_path": "step2.bin",
            "dst_target_id": "prj_a2",
            "dst_path": "step3.bin",
            "delete_source": true
        }),
    )
    .await;
    assert_ne!(m3["result"]["isError"].as_bool(), Some(true), "远端同节点移动应成功: {m3}");
    assert!(!node_a_rw1.join("step2.bin").exists());
    assert_eq!(std::fs::read(node_a_rw2.join("step3.bin")).unwrap(), payload);

    // 拓扑 5 (远端 A prj_a2 -> 远端 B prj_b1)
    let m4 = call_mcp(
        13,
        "file_transfer",
        json!({
            "src_target_id": "prj_a2",
            "src_path": "step3.bin",
            "dst_target_id": "prj_b1",
            "dst_path": "step4.bin",
            "delete_source": true
        }),
    )
    .await;
    assert_ne!(m4["result"]["isError"].as_bool(), Some(true), "远端A->远端B移动应成功: {m4}");
    assert!(!node_a_rw2.join("step3.bin").exists());
    assert_eq!(std::fs::read(node_b_rw1.join("step4.bin")).unwrap(), payload);

    // 拓扑 4 (远端 B prj_b1 -> 本机 default，且目标已存在走 overwrite: true -> "已移动覆盖")
    std::fs::write(default_root.join("final.bin"), b"old").unwrap();
    let m5 = call_mcp(
        14,
        "file_transfer",
        json!({
            "src_target_id": "prj_b1",
            "src_path": "step4.bin",
            "dst_target_id": "default",
            "dst_path": "final.bin",
            "overwrite": true,
            "delete_source": true
        }),
    )
    .await;
    assert_ne!(m5["result"]["isError"].as_bool(), Some(true), "远端->本机覆盖移动应成功: {m5}");
    assert!(m5["result"]["content"][0]["text"].as_str().unwrap().contains("已移动覆盖"));
    assert!(!node_b_rw1.join("step4.bin").exists());
    assert_eq!(std::fs::read(default_root.join("final.bin")).unwrap(), payload);

    // 2. 前置拒绝：本机只读 allowedPaths、受限远端只读 PathGrant、模糊匹配路径、符号链接源、同物理文件硬链接
    std::fs::write(local_ro_ext.join("ro_local.txt"), b"ro-local").unwrap();
    let ro_local_res = call_mcp(
        20,
        "file_transfer",
        json!({
            "src_target_id": "default",
            "src_path": norm(&local_ro_ext.join("ro_local.txt")),
            "dst_target_id": "prj_local",
            "dst_path": "never1.txt",
            "delete_source": true
        }),
    )
    .await;
    assert_eq!(ro_local_res["result"]["isError"].as_bool(), Some(true));
    assert!(local_ro_ext.join("ro_local.txt").exists());
    assert!(!local_proj.join("never1.txt").exists());

    std::fs::write(node_a_ro.join("ro_remote.txt"), b"ro-remote").unwrap();
    let ro_remote_res = call_mcp(
        21,
        "file_transfer",
        json!({
            "src_target_id": "prj_a_ro",
            "src_path": "ro_remote.txt",
            "dst_target_id": "prj_local",
            "dst_path": "never2/ro_remote.txt",
            "delete_source": true
        }),
    )
    .await;
    assert_eq!(ro_remote_res["result"]["isError"].as_bool(), Some(true));
    assert!(node_a_ro.join("ro_remote.txt").exists());
    assert!(!local_proj.join("never2").exists(), "远端只读预检拒绝前不得在本机创建目标父目录或残留文件");

    // 远端模糊匹配文件名（NBSP vs 普通空格）在 delete_source=true 时前置拒绝
    std::fs::write(node_a_rw1.join("doc\u{00A0}1.txt"), b"fuzzy-remote").unwrap();
    let fuzzy_remote_res = call_mcp(
        22,
        "file_transfer",
        json!({
            "src_target_id": "prj_a1",
            "src_path": "doc 1.txt",
            "dst_target_id": "prj_local",
            "dst_path": "never_fuzzy.txt",
            "delete_source": true
        }),
    )
    .await;
    assert_eq!(fuzzy_remote_res["result"]["isError"].as_bool(), Some(true));
    assert!(node_a_rw1.join("doc\u{00A0}1.txt").exists());
    assert!(!local_proj.join("never_fuzzy.txt").exists());

    // 远端符号链接源在 delete_source=true 时前置拒绝
    let remote_real = node_a_rw1.join("real_target.txt");
    let remote_sym = node_a_rw1.join("link_target.txt");
    std::fs::write(&remote_real, b"real-data").unwrap();
    #[cfg(windows)]
    let sym_ok = std::os::windows::fs::symlink_file(&remote_real, &remote_sym).is_ok();
    #[cfg(unix)]
    let sym_ok = std::os::unix::fs::symlink(&remote_real, &remote_sym).is_ok();
    if sym_ok {
        let sym_remote_res = call_mcp(
            23,
            "file_transfer",
            json!({
                "src_target_id": "prj_a1",
                "src_path": "link_target.txt",
                "dst_target_id": "prj_b1",
                "dst_path": "never_sym.txt",
                "delete_source": true
            }),
        )
        .await;
        assert_eq!(sym_remote_res["result"]["isError"].as_bool(), Some(true));
        assert!(remote_sym.symlink_metadata().is_ok() && remote_real.exists());
        assert!(!node_b_rw1.join("never_sym.txt").exists());
    }

    // 同物理文件硬链接拦截
    let hl_a = local_proj.join("hl_orig.txt");
    let hl_b = local_proj.join("hl_alias.txt");
    std::fs::write(&hl_a, b"hardlink-safe").unwrap();
    std::fs::hard_link(&hl_a, &hl_b).unwrap();
    let hl_res = call_mcp(
        24,
        "file_transfer",
        json!({
            "src_target_id": "prj_local",
            "src_path": "hl_orig.txt",
            "dst_target_id": "prj_local",
            "dst_path": "hl_alias.txt",
            "overwrite": true,
            "delete_source": true
        }),
    )
    .await;
    assert_eq!(hl_res["result"]["isError"].as_bool(), Some(true));
    assert_eq!(std::fs::read(&hl_a).unwrap(), b"hardlink-safe");
    let _ = std::fs::remove_file(&hl_b);

    // 3. 跨节点部分失败契约（local -> remoteA，本机源文件句柄占用禁删）：远端已校验文件保留，返回字节数 + SHA-256 + 删源失败原因
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let lock_file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x0000_0001)
            .open(&hl_a)
            .unwrap();
        let partial_mcp = call_mcp(
            25,
            "file_transfer",
            json!({
                "src_target_id": "prj_local",
                "src_path": "hl_orig.txt",
                "dst_target_id": "prj_a1",
                "dst_path": "partial_kept.txt",
                "delete_source": true
            }),
        )
        .await;
        drop(lock_file);
        assert_eq!(partial_mcp["result"]["isError"].as_bool(), Some(true));
        let err_msg = partial_mcp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            err_msg.contains("13 字节") && err_msg.contains("SHA-256:") && err_msg.contains("未能删除"),
            "跨节点部分失败应给出字节数、SHA-256 与原因: {err_msg}"
        );
        assert_eq!(std::fs::read(node_a_rw1.join("partial_kept.txt")).unwrap(), b"hardlink-safe");
        assert!(hl_a.exists());
    }

    let _ = stop_a.send(true);
    let _ = stop_b.send(true);
    let _ = handle_a.await;
    let _ = handle_b.await;
    hub.shutdown(false).await;
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v4_t04_read_bitmap_dimensions_across_tunnel_and_non_tunnel_modes() {
    let tmp = std::env::temp_dir().join(format!(
        "nexus-hub-v4-t04-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let root = tmp.join("root");
    std::fs::create_dir_all(&root).unwrap();

    // 写入四类合法位图 + 1 个截断 PNG + 1 个 PDF
    let mut png = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&1920u32.to_be_bytes());
    png.extend_from_slice(&1080u32.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    std::fs::write(root.join("shot.png"), &png).unwrap();

    let mut gif = b"GIF89a".to_vec();
    gif.extend_from_slice(&320u16.to_le_bytes());
    gif.extend_from_slice(&180u16.to_le_bytes());
    gif.extend_from_slice(&[0x00, 0x00, 0x00, b';']);
    std::fs::write(root.join("clip.gif"), &gif).unwrap();

    let mut webp = b"RIFF\x24\x00\x00\x00WEBPVP8X\x0A\x00\x00\x00".to_vec();
    webp.extend_from_slice(&[0x10, 0x00, 0x00, 0x00]);
    let w_m1: u32 = 2560 - 1;
    let h_m1: u32 = 1440 - 1;
    webp.extend_from_slice(&[w_m1 as u8, (w_m1 >> 8) as u8, (w_m1 >> 16) as u8]);
    webp.extend_from_slice(&[h_m1 as u8, (h_m1 >> 8) as u8, (h_m1 >> 16) as u8]);
    std::fs::write(root.join("hero.webp"), &webp).unwrap();

    let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
    jpg.extend_from_slice(&[0u8; 14]);
    jpg.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 8]);
    jpg.extend_from_slice(&768u16.to_be_bytes());
    jpg.extend_from_slice(&1024u16.to_be_bytes());
    jpg.extend_from_slice(&[1, 1, 0x11, 0, 0xFF, 0xD9]);
    std::fs::write(root.join("cam.jpg"), &jpg).unwrap();

    std::fs::write(
        root.join("corrupt.png"),
        [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 4],
    )
    .unwrap();
    std::fs::write(root.join("spec.pdf"), b"%PDF-1.7\n%%EOF\n").unwrap();

    let norm_root = root.to_string_lossy().replace('\\', "/");
    let token = "v4_t04_bitmap_dims_token_1234567890";
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // 分支 A：未启用公网隧道（publicUrl 为空）
    {
        let (mcp_listener, mcp_port, _, _) = HubServer::bind_test_port_pair(false).await;
        let cfg_path = tmp.join("config_no_tunnel.json");
        std::fs::write(
            &cfg_path,
            serde_json::to_string_pretty(&json!({
                "root": norm_root,
                "port": mcp_port,
                "token": token,
                "ingressMode": "any"
            }))
            .unwrap(),
        )
        .unwrap();
        let mut hub = HubServer::start_with_listeners(
            HubStartOptions {
                config_path: cfg_path,
                enable_panel: false,
                open_panel: false,
                enable_lan_discovery: false,
            },
            mcp_listener,
            None,
        )
        .await
        .unwrap();

        let mcp_url = format!("{HTTP_LOCAL_TEST}{}/mcp", hub.mcp_port());
        let init_resp = client
            .post(&mcp_url)
            .bearer_auth(token)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": { "name": "v4-t04-test", "version": "1.0" }
                }
            }))
            .send()
            .await
            .unwrap();
        let sid = init_resp
            .headers()
            .get("mcp-session-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();

        for (id, file, expected_prefix) in [
            (2, "shot.png", "[媒体 shot.png | image/png | 1920x1080 | "),
            (3, "clip.gif", "[媒体 clip.gif | image/gif | 320x180 | "),
            (4, "hero.webp", "[媒体 hero.webp | image/webp | 2560x1440 | "),
            (5, "cam.jpg", "[媒体 cam.jpg | image/jpeg | 1024x768 | "),
            (6, "corrupt.png", "[媒体 corrupt.png | image/png | 12 B]"),
            (7, "spec.pdf", "[媒体 spec.pdf | application/pdf | 15 B]"),
        ] {
            let res: Value = client
                .post(&mcp_url)
                .bearer_auth(token)
                .header("Mcp-Session-Id", &sid)
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "tools/call",
                    "params": { "name": "read", "arguments": { "path": file } }
                }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            let text = res["result"]["content"][0]["text"].as_str().unwrap();
            assert!(
                text.starts_with(expected_prefix),
                "无隧道分支 {file} 摘要头不符，期望前缀 {expected_prefix}，实际: {text}"
            );
        }

        hub.shutdown(false).await;
    }

    // 分支 B：已启用公网入口（配置 publicUrl），同时核验附加说明在 <size_label> 之后且临时媒体链原件可拉取
    {
        let (mcp_listener, mcp_port, _, _) = HubServer::bind_test_port_pair(false).await;
        let pub_origin = format!("{HTTP_LOCAL_TEST}{mcp_port}");
        let cfg_path = tmp.join("config_with_tunnel.json");
        std::fs::write(
            &cfg_path,
            serde_json::to_string_pretty(&json!({
                "root": norm_root,
                "port": mcp_port,
                "token": token,
                "publicUrl": pub_origin,
                "ingressMode": "any"
            }))
            .unwrap(),
        )
        .unwrap();
        let mut hub = HubServer::start_with_listeners(
            HubStartOptions {
                config_path: cfg_path,
                enable_panel: false,
                open_panel: false,
                enable_lan_discovery: false,
            },
            mcp_listener,
            None,
        )
        .await
        .unwrap();

        let mcp_url = format!("{HTTP_LOCAL_TEST}{}/mcp", hub.mcp_port());
        let init_resp = client
            .post(&mcp_url)
            .bearer_auth(token)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": { "name": "v4-t04-tunnel", "version": "1.0" }
                }
            }))
            .send()
            .await
            .unwrap();
        let sid = init_resp
            .headers()
            .get("mcp-session-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();

        let res: Value = client
            .post(&mcp_url)
            .bearer_auth(token)
            .header("Mcp-Session-Id", &sid)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": { "name": "read", "arguments": { "path": "hero.webp", "offset": 1 } }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let text = res["result"]["content"][0]["text"].as_str().unwrap();
        let first_line = text.lines().next().unwrap();
        assert!(
            first_line.starts_with("[媒体 hero.webp | image/webp | 2560x1440 | 30 B；临时媒体链 ")
                && first_line.ends_with("；已忽略 offset/limit]"),
            "已开隧道分支摘要头格式不符: {first_line}"
        );
        let media_url = text
            .lines()
            .find_map(|l| l.strip_prefix("临时媒体链："))
            .expect("应包含临时媒体链 URL");
        let raw_bytes = client
            .get(media_url)
            .header("User-Agent", "Mozilla/5.0 (compatible; Google-Agent)")
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(raw_bytes.as_ref(), webp.as_slice());

        hub.shutdown(false).await;
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn v4_t05_scoped_target_id_subagent_attribution_and_cold_replay() {
    let tmp = std::env::temp_dir().join(format!(
        "nexus-v4-t05-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let root_def = tmp.join("default_ws");
    let root_alpha = tmp.join("alpha_repo");
    let root_beta = tmp.join("beta_repo");
    std::fs::create_dir_all(&root_def).unwrap();
    std::fs::create_dir_all(&root_alpha).unwrap();
    std::fs::create_dir_all(&root_beta).unwrap();
    std::fs::write(root_def.join("def.txt"), "default workspace\n").unwrap();
    std::fs::write(root_alpha.join("alpha.rs"), "pub fn alpha_entry() {}\n").unwrap();
    std::fs::write(root_beta.join("beta.rs"), "pub fn beta_entry() {}\n").unwrap();

    let norm_def = root_def.to_string_lossy().replace('\\', "/");
    let norm_alpha = root_alpha.to_string_lossy().replace('\\', "/");
    let norm_beta = root_beta.to_string_lossy().replace('\\', "/");
    let token = "tok-v4-t05-scoped-subagent-123456";
    let cfg_path = tmp.join("config.json");

    let (mcp_listener, mcp_port, panel_listener, panel_port) =
        HubServer::bind_test_port_pair(true).await;

    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": norm_def,
            "port": mcp_port,
            "panelPort": panel_port,
            "token": token,
            "ingressMode": "any",
            "targets": {
                "prj_alpha": {
                    "id": "prj_alpha",
                    "nodeId": "local",
                    "path": norm_alpha,
                    "label": "Alpha Repo"
                },
                "prj_beta": {
                    "id": "prj_beta",
                    "nodeId": "local",
                    "path": norm_beta,
                    "label": "Beta Repo"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_path.clone(),
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        mcp_listener,
        Some(panel_listener),
    )
    .await
    .unwrap();

    let mcp_url = format!("{HTTP_LOCAL_TEST}{}/mcp", hub.mcp_port());
    let panel_base = format!("{HTTP_LOCAL_TEST}{}", hub.panel_port().unwrap());
    let panel_tok = hub.panel_token().to_string();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let open_mcp_sid = |name: &'static str| {
        let client = client.clone();
        let mcp_url = mcp_url.clone();
        async move {
            let resp = client
                .post(&mcp_url)
                .bearer_auth(token)
                .header("Accept", "application/json, text/event-stream")
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "initialize",
                    "params": {
                        "protocolVersion": "2025-03-26",
                        "capabilities": {},
                        "clientInfo": { "name": name, "version": "1.0" }
                    }
                }))
                .send()
                .await
                .unwrap();
            resp.headers()
                .get("mcp-session-id")
                .unwrap()
                .to_str()
                .unwrap()
                .to_string()
        }
    };
    let call_tool = |sid: String, tool: &'static str, arguments: Value| {
        let client = client.clone();
        let mcp_url = mcp_url.clone();
        async move {
            client
                .post(&mcp_url)
                .bearer_auth(token)
                .header("Accept", "application/json, text/event-stream")
                .header("Mcp-Session-Id", &sid)
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": { "name": tool, "arguments": arguments }
                }))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };

    // 1. 建立主会话 A（绑定 prj_alpha 与 web_chat_id: c_aecfecb752a0dc56）及主会话 B（绑定 prj_beta）
    let main_sid = open_mcp_sid("gemini-main-a").await;
    let main_bind = call_tool(
        main_sid.clone(),
        "target_bind",
        json!({
            "target_id": "prj_alpha",
            "web_chat_id": "c_aecfecb752a0dc56",
            "web_title": "主控编排会话"
        }),
    )
    .await;
    assert_ne!(main_bind["result"]["isError"].as_bool(), Some(true));

    let other_main_sid = open_mcp_sid("gemini-main-b").await;
    let other_bind = call_tool(
        other_main_sid.clone(),
        "target_bind",
        json!({
            "target_id": "prj_beta",
            "web_title": "另一主会话 B",
            "is_subagent": false
        }),
    )
    .await;
    assert_ne!(other_bind["result"]["isError"].as_bool(), Some(true));

    // target_bind 显式绑定子代理时回执应包含 #<角色名> 并发引导
    let explicit_sub_sid = open_mcp_sid("gemini-explicit-sub").await;
    let explicit_sub_bind = call_tool(
        explicit_sub_sid.clone(),
        "target_bind",
        json!({
            "target_id": "prj_alpha",
            "is_subagent": true,
            "agent_role": "Legacy-Sub"
        }),
    )
    .await;
    let explicit_sub_txt = explicit_sub_bind["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(
        explicit_sub_txt.contains("prj_alpha#Legacy-Sub"),
        "target_bind 子代理绑定回执应补充 <targetId>#<角色名> 引导: {explicit_sub_txt}"
    );

    // 2. 2 个并行子代理各自跨越 3 条未调过 target_bind 的新 Mcp-Session-Id 直接并发调用 read/glob/grep（含 1 次失败读取）
    let mut sub1_sids = Vec::new();
    let mut sub2_sids = Vec::new();
    for _ in 0..3 {
        sub1_sids.push(open_mcp_sid("gemini-pool").await);
        sub2_sids.push(open_mcp_sid("gemini-pool").await);
    }

    let (r1_0, r1_1, r1_2, r2_0, r2_1, r2_2) = tokio::join!(
        call_tool(
            sub1_sids[0].clone(),
            "read",
            json!({ "path": "alpha.rs", "target_id": "prj_alpha#Spec-1" })
        ),
        call_tool(
            sub1_sids[1].clone(),
            "glob",
            json!({ "pattern": "*.rs", "target_id": "prj_alpha#Spec-1" })
        ),
        // 业务错误（读取不存在文件）不应阻断子代理首触打标，且不应生成自动标题
        call_tool(
            sub1_sids[2].clone(),
            "read",
            json!({ "path": "missing_file.rs", "target_id": "prj_alpha#Spec-1" })
        ),
        call_tool(
            sub2_sids[0].clone(),
            "grep",
            json!({ "pattern": "alpha_entry", "target_id": "prj_alpha#c_aecfecb752a0dc56/UI/UX Reviewer" })
        ),
        call_tool(
            sub2_sids[1].clone(),
            "read",
            json!({ "path": "alpha.rs", "target_id": "prj_alpha#c_aecfecb752a0dc56/UI/UX Reviewer" })
        ),
        // 跨目标显式父锚点：访问 prj_beta 但显式锚定 prj_alpha 上的 c_aecfecb752a0dc56 主会话（不应误绑到 prj_beta 的 other_main_sid）
        call_tool(
            sub2_sids[2].clone(),
            "read",
            json!({ "path": "beta.rs", "target_id": "prj_beta#c_aecfecb752a0dc56/UI/UX Reviewer" })
        ),
    );
    assert_ne!(r1_0["result"]["isError"].as_bool(), Some(true));
    assert_ne!(r1_1["result"]["isError"].as_bool(), Some(true));
    assert_eq!(r1_2["result"]["isError"].as_bool(), Some(true));
    assert_ne!(r2_0["result"]["isError"].as_bool(), Some(true));
    assert_ne!(r2_1["result"]["isError"].as_bool(), Some(true));
    assert_ne!(r2_2["result"]["isError"].as_bool(), Some(true));

    // 3. 测试 sid:<prefix>/<Role>、"default#Spec-1"、合法 file_transfer 带 # 以及主会话免疫
    let sid_prefix: String = other_main_sid.chars().take(12).collect();
    let sid_anchor_sub = open_mcp_sid("gemini-sid-sub").await;
    let r_sid_anchor = call_tool(
        sid_anchor_sub.clone(),
        "glob",
        json!({
            "pattern": "*.rs",
            "target_id": format!("prj_alpha#sid:{sid_prefix}/Sid-Anchored")
        }),
    )
    .await;
    assert_ne!(r_sid_anchor["result"]["isError"].as_bool(), Some(true));

    let def_sub_sid = open_mcp_sid("gemini-def-sub").await;
    let r_def_sub = call_tool(
        def_sub_sid.clone(),
        "read",
        json!({ "path": "def.txt", "target_id": "default#Default-Scout" }),
    )
    .await;
    assert_ne!(r_def_sub["result"]["isError"].as_bool(), Some(true));

    let ft_sub_sid = open_mcp_sid("gemini-ft-sub").await;
    let r_ft_ok = call_tool(
        ft_sub_sid.clone(),
        "file_transfer",
        json!({
            "src_path": "def.txt",
            "dst_path": "copied_from_def.txt",
            "src_target_id": "default",
            "dst_target_id": "prj_beta#Transfer-Agent"
        }),
    )
    .await;
    assert_ne!(r_ft_ok["result"]["isError"].as_bool(), Some(true));

    // 主会话免疫：已声明 web_chat_id 的 main_sid 与已声明 is_subagent:false 的 other_main_sid 即使调用带 # 也不被篡改为子代理
    let r_main_immune1 = call_tool(
        main_sid.clone(),
        "read",
        json!({ "path": "alpha.rs", "target_id": "prj_alpha#ShouldNotOverrideMain" }),
    )
    .await;
    assert_ne!(r_main_immune1["result"]["isError"].as_bool(), Some(true));
    let r_main_immune2 = call_tool(
        other_main_sid.clone(),
        "read",
        json!({ "path": "beta.rs", "target_id": "prj_beta#ShouldNotOverrideMain2" }),
    )
    .await;
    assert_ne!(r_main_immune2["result"]["isError"].as_bool(), Some(true));

    // 4. 畸形句柄、控制字符、未知目标带 #、以及 file_transfer 双端冲突 # 必须返回 isError: true 且零状态污染、零 # 落库
    let bad_sid = open_mcp_sid("gemini-bad-inputs").await;
    for bad_tid in [
        "#Spec-1",
        "prj_alpha#",
        "prj_alpha#   ",
        "prj_alpha#c_aecfecb752a0dc56/",
        "prj_alpha#sid:12345678/",
        "prj_alpha#Spec\n1",
        "unknown_ghost#Spec-1",
    ] {
        let bad_res = call_tool(
            bad_sid.clone(),
            "read",
            json!({ "path": "alpha.rs", "target_id": bad_tid }),
        )
        .await;
        assert_eq!(
            bad_res["result"]["isError"].as_bool(),
            Some(true),
            "非法句柄 {bad_tid:?} 必须返回 isError: true"
        );
    }
    let bad_ft = call_tool(
        bad_sid.clone(),
        "file_transfer",
        json!({
            "src_path": "alpha.rs",
            "dst_path": "conflict.rs",
            "src_target_id": "prj_alpha#Spec-1",
            "dst_target_id": "prj_beta#Spec-2"
        }),
    )
    .await;
    assert_eq!(
        bad_ft["result"]["isError"].as_bool(),
        Some(true),
        "file_transfer 双端冲突 # 必须返回 isError: true"
    );

    // 5. 校验 GET /api/sessions 与 GET /api/tool-calls?includeAttribution=true
    let sess_snap: Value = client
        .get(format!("{panel_base}/api/sessions"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sessions_arr = sess_snap["sessions"].as_array().unwrap();
    let find_sess = |sid: &str| -> &Value {
        sessions_arr
            .iter()
            .find(|s| s["sessionId"].as_str() == Some(sid))
            .unwrap_or_else(|| panic!("GET /api/sessions 未找到会话 {sid}: {sess_snap}"))
    };

    for sid in &sub1_sids {
        let s = find_sess(sid);
        assert_eq!(s["isSubagent"].as_bool(), Some(true), "sub1 {sid}: {s}");
        assert_eq!(s["agentRole"].as_str(), Some("Spec-1"), "sub1 {sid}: {s}");
        assert_eq!(s["targetId"].as_str(), Some("prj_alpha"), "sub1 {sid}: {s}");
        assert_eq!(
            s["parentSessionId"].as_str(),
            Some(main_sid.as_str()),
            "sub1 {sid} 应自动关联同目标主会话: {s}"
        );
        assert!(s.get("webTitle").is_none(), "子代理严禁合成自动标题: {s}");
        assert!(s.get("webUrl").is_none(), "子代理严禁合成顶层直达链接: {s}");
    }
    for (idx, sid) in sub2_sids.iter().enumerate() {
        let s = find_sess(sid);
        let expected_tid = if idx == 2 { "prj_beta" } else { "prj_alpha" };
        assert_eq!(s["isSubagent"].as_bool(), Some(true), "sub2 {sid}: {s}");
        assert_eq!(s["agentRole"].as_str(), Some("UI/UX Reviewer"), "sub2 {sid}: {s}");
        assert_eq!(s["targetId"].as_str(), Some(expected_tid), "sub2 {sid}: {s}");
        assert_eq!(
            s["parentSessionId"].as_str(),
            Some(main_sid.as_str()),
            "sub2 {sid}（含跨目标 idx={idx}）应优先匹配 c_aecfecb752a0dc56 父会话: {s}"
        );
        assert!(s.get("webTitle").is_none(), "子代理严禁合成自动标题: {s}");
    }

    let s_sid_anc = find_sess(&sid_anchor_sub);
    assert_eq!(s_sid_anc["isSubagent"].as_bool(), Some(true));
    assert_eq!(s_sid_anc["agentRole"].as_str(), Some("Sid-Anchored"));
    assert_eq!(
        s_sid_anc["parentSessionId"].as_str(),
        Some(other_main_sid.as_str()),
        "sid:<prefix> 显式父锚点应跨目标命中 other_main_sid: {s_sid_anc}"
    );

    let s_def = find_sess(&def_sub_sid);
    assert_eq!(s_def["isSubagent"].as_bool(), Some(true));
    assert_eq!(s_def["agentRole"].as_str(), Some("Default-Scout"));
    assert!(s_def.get("targetId").is_none() || s_def["targetId"].is_null());

    let s_ft = find_sess(&ft_sub_sid);
    assert_eq!(s_ft["isSubagent"].as_bool(), Some(true));
    assert_eq!(s_ft["agentRole"].as_str(), Some("Transfer-Agent"));
    assert_eq!(s_ft["targetId"].as_str(), Some("prj_beta"));

    let s_main = find_sess(&main_sid);
    assert_ne!(s_main["isSubagent"].as_bool(), Some(true));
    assert_eq!(s_main["webTitle"].as_str(), Some("主控编排会话"));
    let s_other_main = find_sess(&other_main_sid);
    assert_eq!(s_other_main["isSubagent"].as_bool(), Some(false));
    assert_eq!(s_other_main["webTitle"].as_str(), Some("另一主会话 B"));

    let s_bad = find_sess(&bad_sid);
    assert!(
        s_bad.get("isSubagent").is_none()
            && s_bad.get("agentRole").is_none()
            && s_bad.get("targetId").is_none()
            && s_bad.get("webTitle").is_none(),
        "仅发送非法复合句柄或双端冲突 file_transfer 的会话不得被污染状态（含自动标题）: {s_bad}"
    );

    let calls_snap: Value = client
        .get(format!("{panel_base}/api/tool-calls?includeAttribution=true&limit=200"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let calls_arr = calls_snap["calls"].as_array().unwrap();
    for c in calls_arr {
        if let Some(tid) = c.get("targetId").and_then(Value::as_str) {
            assert!(
                !tid.contains('#') && tid != "unknown_ghost",
                "tool_calls.targetId 绝不能残留 # 或未知目标名: {c}"
            );
        }
        let csid = c["sessionId"].as_str().unwrap_or("");
        if sub1_sids.iter().any(|s| s == csid) {
            assert_eq!(c["attribution"]["isSubagent"].as_bool(), Some(true), "{c}");
            assert_eq!(c["attribution"]["agentRole"].as_str(), Some("Spec-1"), "{c}");
        } else if sub2_sids.iter().any(|s| s == csid) {
            assert_eq!(c["attribution"]["isSubagent"].as_bool(), Some(true), "{c}");
            assert_eq!(c["attribution"]["agentRole"].as_str(), Some("UI/UX Reviewer"), "{c}");
        } else if csid == bad_sid {
            assert!(
                c.get("targetId").is_none() || c["targetId"].is_null(),
                "bad_sid 的报错调用（含双端冲突 file_transfer）不得残留非空 targetId: {c}"
            );
        }
    }

    hub.shutdown(false).await;

    // 6. 检查 history.db 落库纯净性，并删除全部 sessions 行验证冷路径孤儿重放 + 开启 requireTargetBinding 拦截 "default#..."
    let db_file = tmp.join("history.db");
    {
        let conn = rusqlite::Connection::open(&db_file).unwrap();
        let dirty_sess: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE target_id LIKE '%#%' OR target_id = 'unknown_ghost' OR LOWER(COALESCE(target_id, '')) = 'default'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dirty_sess, 0, "sessions.target_id 必须保持纯净无 # 残留");
        let dirty_calls: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM tool_calls WHERE target_id LIKE '%#%' OR target_id = 'unknown_ghost' OR LOWER(COALESCE(target_id, '')) = 'default'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dirty_calls, 0, "tool_calls.target_id 必须保持纯净无 # 残留");

        conn.execute("DELETE FROM sessions", []).unwrap();
    }

    // 重启并开启 requireTargetBinding: true，同时验证冷路径孤儿回填与 "default#..." 强制绑定拒绝
    let (mcp_listener2, mcp_port2, panel_listener2, panel_port2) =
        HubServer::bind_test_port_pair(true).await;
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": norm_def,
            "port": mcp_port2,
            "panelPort": panel_port2,
            "token": token,
            "ingressMode": "any",
            "requireTargetBinding": true,
            "targets": {
                "prj_alpha": {
                    "id": "prj_alpha",
                    "nodeId": "local",
                    "path": norm_alpha,
                    "label": "Alpha Repo"
                },
                "prj_beta": {
                    "id": "prj_beta",
                    "nodeId": "local",
                    "path": norm_beta,
                    "label": "Beta Repo"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub2 = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cfg_path.clone(),
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        mcp_listener2,
        Some(panel_listener2),
    )
    .await
    .unwrap();

    let mcp_url2 = format!("{HTTP_LOCAL_TEST}{}/mcp", hub2.mcp_port());
    let panel_base2 = format!("{HTTP_LOCAL_TEST}{}", hub2.panel_port().unwrap());
    let panel_tok2 = hub2.panel_token().to_string();

    // requireTargetBinding: true 下必须拒绝 "default#Spec-1" 且不污染新会话
    let init_strict = client
        .post(&mcp_url2)
        .bearer_auth(token)
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "strict-def-check", "version": "1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    let strict_sid = init_strict
        .headers()
        .get("mcp-session-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let strict_def_res: Value = client
        .post(&mcp_url2)
        .bearer_auth(token)
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &strict_sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "read",
                "arguments": { "path": "def.txt", "target_id": "default#Spec-1" }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(strict_def_res["result"]["isError"].as_bool(), Some(true));

    let live_snap2: Value = client
        .get(format!("{panel_base2}/api/sessions"))
        .header("X-Nexus-Panel-Token", &panel_tok2)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    if let Some(s_strict) = live_snap2["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["sessionId"].as_str() == Some(strict_sid.as_str()))
    {
        assert!(
            s_strict.get("isSubagent").is_none()
                && s_strict.get("agentRole").is_none()
                && s_strict.get("webTitle").is_none(),
            "requireTargetBinding 拒绝 default#Spec-1 时不得修改会话状态（含自动标题）: {s_strict}"
        );
    }

    // 冷路径孤儿救援后 GET /api/history/sessions 与 GET /api/tool-calls?includeAttribution=true 仍完整保留子代理角色与父会话
    let hist_snap: Value = client
        .get(format!("{panel_base2}/api/history/sessions?state=all&limit=100"))
        .header("X-Nexus-Panel-Token", &panel_tok2)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let hist_arr = hist_snap["sessions"].as_array().unwrap();
    let find_hist = |sid: &str| -> &Value {
        hist_arr
            .iter()
            .find(|s| s["sessionId"].as_str() == Some(sid))
            .unwrap_or_else(|| panic!("冷路径回填后 /api/history/sessions 未找到 {sid}: {hist_snap}"))
    };
    for sid in &sub1_sids {
        let hs = find_hist(sid);
        assert_eq!(hs["isSubagent"].as_bool(), Some(true), "cold sub1 {sid}: {hs}");
        assert_eq!(hs["agentRole"].as_str(), Some("Spec-1"), "cold sub1 {sid}: {hs}");
        assert_eq!(hs["targetId"].as_str(), Some("prj_alpha"), "cold sub1 {sid}: {hs}");
    }
    for sid in &sub2_sids {
        let hs = find_hist(sid);
        assert_eq!(hs["isSubagent"].as_bool(), Some(true), "cold sub2 {sid}: {hs}");
        assert_eq!(hs["agentRole"].as_str(), Some("UI/UX Reviewer"), "cold sub2 {sid}: {hs}");
        assert_eq!(
            hs["parentSessionId"].as_str(),
            Some(main_sid.as_str()),
            "冷路径孤儿重放应从 c_aecfecb752a0dc56 显式父锚点恢复 parentSessionId: {hs}"
        );
    }

    let calls_snap2: Value = client
        .get(format!("{panel_base2}/api/tool-calls?includeAttribution=true&limit=200"))
        .header("X-Nexus-Panel-Token", &panel_tok2)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    for c in calls_snap2["calls"].as_array().unwrap() {
        let csid = c["sessionId"].as_str().unwrap_or("");
        if sub1_sids.iter().any(|s| s == csid) {
            assert_eq!(c["attribution"]["isSubagent"].as_bool(), Some(true), "cold call: {c}");
            assert_eq!(c["attribution"]["agentRole"].as_str(), Some("Spec-1"), "cold call: {c}");
        } else if sub2_sids.iter().any(|s| s == csid) {
            assert_eq!(c["attribution"]["isSubagent"].as_bool(), Some(true), "cold call: {c}");
            assert_eq!(
                c["attribution"]["agentRole"].as_str(),
                Some("UI/UX Reviewer"),
                "cold call: {c}"
            );
        }
    }

    hub2.shutdown(false).await;
    let _ = std::fs::remove_dir_all(&tmp);
}
