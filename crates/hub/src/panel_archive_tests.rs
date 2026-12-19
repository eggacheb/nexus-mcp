use serde_json::{Value, json};

use crate::{HubServer, HubStartOptions};

const HTTP_LOCAL: &str = concat!("http:", "//127.0.0.1:");
const GEMINI_APP_BASE: &str = concat!("https:", "//gemini.google.com/app/");

#[tokio::test]
async fn end_to_end_panel_history_archive_restore_pin_global_calls_and_lifecycle_apis() {
    let tmp = std::env::temp_dir().join(format!(
        "nexus-panel-arc-e2e-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let workspace = tmp.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();

    let alloc_port = || -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    };
    let mcp_p = alloc_port();
    let panel_p = alloc_port();
    let token = "arc_e2e_secret_token_9876543210";
    let cfg_path = tmp.join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": workspace.to_string_lossy().replace('\\', "/"),
            "port": mcp_p,
            "panelPort": panel_p,
            "token": token,
            "ingressMode": "any",
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start(HubStartOptions {
        config_path: cfg_path.clone(),
        enable_panel: true,
        open_panel: false,
        enable_lan_discovery: false,
    })
    .await
    .expect("start HubServer");

    let mcp_port = hub.mcp_port();
    let panel_port = hub.panel_port().unwrap();
    let panel_token = hub.panel_token().to_string();
    let panel_origin = format!("{HTTP_LOCAL}{panel_port}");
    let panel_host = format!("127.0.0.1:{panel_port}");
    let mcp_url = format!("{HTTP_LOCAL}{mcp_port}/mcp");
    let mcp_host = format!("127.0.0.1:{mcp_port}");
    let client = reqwest::Client::new();

    // 1. 验证管理端口非 /api/* 路径统一返回 404 JSON，主 MCP 端口仍提供连接器图标 /favicon.svg 与 /icon.png
    for non_api in [
        "/",
        "/history",
        "/history/agents",
        "/history/tools",
        "/history/jobs",
        "/history/sessions/50d99f18",
        "/favicon.svg",
        "/icon.png",
    ] {
        let r = client
            .get(format!("{panel_origin}{non_api}"))
            .header("Host", &panel_host)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 404, "非 API 路径 {non_api} 应返回 404 JSON");
        let body: Value = r.json().await.unwrap();
        assert_eq!(
            body["error"],
            json!("本地管理接口不提供浏览器网页，请使用 Nexus MCP 桌面客户端")
        );
    }
    for (icon, expected_ct) in [
        ("/favicon.svg", "image/svg+xml; charset=utf-8"),
        ("/icon.png", "image/png"),
    ] {
        let r = client
            .get(format!("{HTTP_LOCAL}{mcp_port}{icon}"))
            .header("Host", &mcp_host)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "主 MCP 端口图标 {icon} 应返回 200");
        assert_eq!(
            r.headers().get("content-type").and_then(|v| v.to_str().ok()),
            Some(expected_ct)
        );
    }

    // 2. 建立主控会话 + 子代理会话并执行 target_bind
    let open_mcp_session = |cname: &str| {
        let c = client.clone();
        let u = mcp_url.clone();
        let h = mcp_host.clone();
        let name = cname.to_string();
        async move {
            let resp = c
                .post(&u)
                .header("Host", &h)
                .header("Authorization", format!("Bearer {token}"))
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "initialize",
                    "params": {
                        "protocolVersion": "2025-11-25",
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

    let main_sid = open_mcp_session("Gemini").await;
    let _ = client
        .post(&mcp_url)
        .header("Host", &mcp_host)
        .header("Authorization", format!("Bearer {token}"))
        .header("mcp-session-id", &main_sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "target_bind",
                "arguments": {
                    "web_chat_id": "c_0d6485bb52cf5321",
                    "web_title": "生命周期治理集成测试"
                }
            }
        }))
        .send()
        .await
        .unwrap();

    let sub_sid = open_mcp_session("Gemini").await;
    let _ = client
        .post(&mcp_url)
        .header("Host", &mcp_host)
        .header("Authorization", format!("Bearer {token}"))
        .header("mcp-session-id", &sub_sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "target_bind",
                "arguments": {
                    "is_subagent": true,
                    "agent_role": "后端测试子代理",
                    "parent_session_id": main_sid
                }
            }
        }))
        .send()
        .await
        .unwrap();

    // 3. 置顶 -> 级联归档 -> 验证工作区隐藏 & 历史归档查询
    let pin_res: Value = client
        .post(format!("{panel_origin}/api/sessions/pin"))
        .header("Host", &panel_host)
        .header("Origin", &panel_origin)
        .header("X-Nexus-Panel-Token", &panel_token)
        .json(&json!({ "sessionIds": [&main_sid], "pinned": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pin_res["ok"], json!(true));
    assert!(pin_res["updated"].as_u64().unwrap() >= 1);

    let arc_res: Value = client
        .post(format!("{panel_origin}/api/sessions/archive"))
        .header("Host", &panel_host)
        .header("Origin", &panel_origin)
        .header("X-Nexus-Panel-Token", &panel_token)
        .json(&json!({ "sessionIds": [&main_sid], "cascadeSubagents": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(arc_res["ok"], json!(true));
    assert_eq!(arc_res["count"], json!(2));

    let ws_sessions: Value = client
        .get(format!("{panel_origin}/api/sessions"))
        .header("Host", &panel_host)
        .header("X-Nexus-Panel-Token", &panel_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        ws_sessions["sessions"].as_array().unwrap().is_empty(),
        "归档后左侧工作区应不再显示已归档会话"
    );

    let hist_sessions: Value = client
        .get(format!("{panel_origin}/api/history/sessions?state=archived"))
        .header("Host", &panel_host)
        .header("X-Nexus-Panel-Token", &panel_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hist_sessions["counts"]["archived"], json!(2));
    assert_eq!(hist_sessions["counts"]["subagents"], json!(1));
    assert_eq!(hist_sessions["sessions"].as_array().unwrap().len(), 2);

    // 4. 验证按 sid 直取归档老会话调用 + 全局游标分页与 3 级归属解析
    let sid_calls: Value = client
        .get(format!("{panel_origin}/api/tool-calls?sid={sub_sid}"))
        .header("Host", &panel_host)
        .header("X-Nexus-Panel-Token", &panel_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sid_calls["calls"].as_array().unwrap().len(), 1);

    let paged_calls: Value = client
        .get(format!(
            "{panel_origin}/api/tool-calls?paged=1&includeAttribution=1&limit=1"
        ))
        .header("Host", &panel_host)
        .header("X-Nexus-Panel-Token", &panel_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(paged_calls["hasMore"], json!(true));
    assert!(paged_calls["nextBeforeSeq"].as_i64().is_some());
    let first_call = &paged_calls["calls"][0];
    assert_eq!(first_call["attribution"]["isSubagent"], json!(true));
    assert_eq!(
        first_call["attribution"]["agentRole"],
        json!("后端测试子代理")
    );
    assert_eq!(
        first_call["attribution"]["orchestratorSid"],
        json!(main_sid)
    );
    assert_eq!(
        first_call["attribution"]["orchestratorTitle"],
        json!("生命周期治理集成测试")
    );
    assert_eq!(
        first_call["attribution"]["webUrl"],
        json!(format!("{GEMINI_APP_BASE}0d6485bb52cf5321"))
    );

    // 5. 恢复回工作区 -> 验证 DELETE 默认仅 ended 留库，?permanent=1 才彻底物理删除
    let rest_res: Value = client
        .post(format!("{panel_origin}/api/sessions/restore"))
        .header("Host", &panel_host)
        .header("Origin", &panel_origin)
        .header("X-Nexus-Panel-Token", &panel_token)
        .json(&json!({ "sessionIds": [&main_sid] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rest_res["count"], json!(2));

    let soft_del: Value = client
        .delete(format!("{panel_origin}/api/sessions/{main_sid}"))
        .header("Host", &panel_host)
        .header("Origin", &panel_origin)
        .header("X-Nexus-Panel-Token", &panel_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(soft_del["permanent"], json!(false));

    let hist_after_soft: Value = client
        .get(format!("{panel_origin}/api/history/sessions"))
        .header("Host", &panel_host)
        .header("X-Nexus-Panel-Token", &panel_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        hist_after_soft["counts"]["total"],
        json!(2),
        "非 permanent 删除不得从历史库抹除会话"
    );

    // 6. 验证 settings 新三元组保存 + stats + prune + clear
    let set_res: Value = client
        .post(format!("{panel_origin}/api/settings"))
        .header("Host", &panel_host)
        .header("Origin", &panel_origin)
        .header("X-Nexus-Panel-Token", &panel_token)
        .json(&json!({
            "historyRetentionDays": 30,
            "logRetentionDays": 14,
            "autoArchiveIdleHours": 48
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(set_res["settings"]["historyRetentionDays"], json!(30));
    assert_eq!(set_res["settings"]["logRetentionDays"], json!(14));
    assert_eq!(set_res["settings"]["autoArchiveIdleHours"], json!(48));

    let stats_res: Value = client
        .get(format!("{panel_origin}/api/history/stats"))
        .header("Host", &panel_host)
        .header("X-Nexus-Panel-Token", &panel_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stats_res["stats"]["logRetentionDays"], json!(14));
    assert_eq!(stats_res["stats"]["autoArchiveIdleHours"], json!(48));
    assert!(stats_res["stats"]["diskLogs"].is_object());

    let prune_res: Value = client
        .post(format!("{panel_origin}/api/history/prune"))
        .header("Host", &panel_host)
        .header("Origin", &panel_origin)
        .header("X-Nexus-Panel-Token", &panel_token)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prune_res["ok"], json!(true));

    let perm_del: Value = client
        .delete(format!("{panel_origin}/api/sessions/{main_sid}?permanent=1"))
        .header("Host", &panel_host)
        .header("Origin", &panel_origin)
        .header("X-Nexus-Panel-Token", &panel_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(perm_del["permanent"], json!(true));

    hub.shutdown(false).await;
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn security_hardening_brute_lock_knock_cap_and_uniform_poll() {
    let tmp = std::env::temp_dir().join(format!(
        "nexus-sec-hardening-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let workspace = tmp.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();

    let alloc_port = || -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    };
    let mcp_p = alloc_port();
    let panel_p = alloc_port();
    let token = "sec_test_bearer_token_001";
    let remote_admin_token = "sec_test_remote_admin_token_001";
    let cfg_path = tmp.join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": workspace.to_string_lossy().replace('\\', "/"),
            "port": mcp_p,
            "panelPort": panel_p,
            "token": token,
            "remoteAdminToken": remote_admin_token,
            "ingressMode": "any",
        }))
        .unwrap(),
    )
    .unwrap();

    let mut hub = HubServer::start(HubStartOptions {
        config_path: cfg_path,
        enable_panel: true,
        open_panel: false,
        enable_lan_discovery: false,
    })
    .await
    .expect("start HubServer");
    let mcp_base = format!("{HTTP_LOCAL}{}", hub.mcp_port());
    let panel_base = format!("{HTTP_LOCAL}{}", hub.panel_port().unwrap());
    let panel_token = hub.panel_token().to_string();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. 局域网敲门单 IP 上限（最多 3 条待审批，第 4 条返回 429），且元数据控制字符被清洗并截断至 128 字符
    let mut first_knock_id = String::new();
    for i in 0..4 {
        let resp = client
            .post(format!("{mcp_base}/node/knock"))
            .json(&json!({
                "hostname": format!("host-{i}-\x07{}", "A".repeat(200)),
                "os": "linux",
                "arch": "x86_64",
                "version": "0.7.0",
                "shell": "bash"
            }))
            .send()
            .await
            .unwrap();
        if i < 3 {
            assert_eq!(resp.status().as_u16(), 200);
            let body: Value = resp.json().await.unwrap();
            if i == 0 {
                first_knock_id = body["knockId"].as_str().unwrap_or("").to_string();
            }
        } else {
            assert_eq!(resp.status().as_u16(), 429, "单 IP 第 4 次敲门必须触发 429");
        }
    }
    assert!(!first_knock_id.is_empty());

    // 校验清洗截断生效：通过本地管理端查看待审批列表
    let pending: Value = client
        .get(format!("{panel_base}/api/nodes"))
        .header("X-Nexus-Panel-Token", &panel_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let knocks = pending["knocks"].as_array().unwrap();
    assert_eq!(knocks.len(), 3);
    let sanitized_host = knocks[0]["hostname"].as_str().unwrap();
    assert!(sanitized_host.chars().count() <= 128);
    assert!(!sanitized_host.contains('\x07'));

    // 2. knock/poll 对不存在 knock_id 和错 secret 返回完全一致的 401，连续错 10 次后触发 429
    let poll_missing = client
        .post(format!("{mcp_base}/node/knock/poll"))
        .json(&json!({ "knockId": "knk_nonexistent", "pollSecret": "wrong" }))
        .send()
        .await
        .unwrap();
    assert_eq!(poll_missing.status().as_u16(), 401);
    let missing_body: Value = poll_missing.json().await.unwrap();

    let poll_wrong_secret = client
        .post(format!("{mcp_base}/node/knock/poll"))
        .json(&json!({ "knockId": first_knock_id, "pollSecret": "wrong_secret" }))
        .send()
        .await
        .unwrap();
    assert_eq!(poll_wrong_secret.status().as_u16(), 401);
    let wrong_body: Value = poll_wrong_secret.json().await.unwrap();
    assert_eq!(missing_body, wrong_body, "knock/poll 不得区分 knock_id 不存在与 secret 错误");

    let mut saw_poll_429 = false;
    for _ in 0..12 {
        let resp = client
            .post(format!("{mcp_base}/node/knock/poll"))
            .json(&json!({ "knockId": first_knock_id, "pollSecret": "wrong_secret" }))
            .send()
            .await
            .unwrap();
        if resp.status().as_u16() == 429 {
            saw_poll_429 = true;
            break;
        }
        assert_eq!(resp.status().as_u16(), 401);
    }
    assert!(saw_poll_429, "knock/poll 连续失败必须触发单 IP 限流 429");

    // 3. 远程 /api/status 错误 Token 连续尝试触发 IP 防爆破锁
    let mut saw_429 = false;
    for _ in 0..12 {
        let resp = client
            .get(format!("{mcp_base}/api/status"))
            .header("Authorization", "Bearer invalid_token_guess")
            .send()
            .await
            .unwrap();
        if resp.status().as_u16() == 429 {
            saw_429 = true;
            break;
        }
        assert_eq!(resp.status().as_u16(), 401);
    }
    assert!(saw_429, "远程 /api/* 连续错 Token 必须触发 429 防爆破锁");

    // 4. 锁定状态下即使换正确远程管理令牌访问 /api/status 也会被 429 拦截
    let locked_resp = client
        .get(format!("{mcp_base}/api/status"))
        .header("Authorization", format!("Bearer {remote_admin_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(locked_resp.status().as_u16(), 429);

    hub.shutdown(false).await;
    let _ = std::fs::remove_dir_all(&tmp);
}
