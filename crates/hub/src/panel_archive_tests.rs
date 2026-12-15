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
    })
    .await
    .expect("start HubServer");

    let mcp_port = hub.mcp_port();
    let panel_port = hub.panel_port().unwrap();
    let panel_origin = format!("{HTTP_LOCAL}{panel_port}");
    let panel_host = format!("127.0.0.1:{panel_port}");
    let mcp_url = format!("{HTTP_LOCAL}{mcp_port}/mcp");
    let mcp_host = format!("127.0.0.1:{mcp_port}");
    let client = reqwest::Client::new();

    // 1. 验证新增 /history* SPA 前端路由刷新直回 200 HTML + 禁缓存头，以及 /favicon.svg 与 /icon.png 返回 200
    for spa in [
        "/",
        "/history",
        "/history/agents",
        "/history/tools",
        "/history/jobs",
        "/history/sessions/50d99f18",
    ] {
        let r = client
            .get(format!("{panel_origin}{spa}"))
            .header("Host", &panel_host)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "SPA 路由 {spa} 应返回 200");
        assert_eq!(
            r.headers().get("cache-control").and_then(|v| v.to_str().ok()),
            Some("no-store, no-cache, must-revalidate")
        );
        assert_eq!(
            r.headers().get("pragma").and_then(|v| v.to_str().ok()),
            Some("no-cache")
        );
    }
    for (icon, expected_ct) in [
        ("/favicon.svg", "image/svg+xml; charset=utf-8"),
        ("/icon.png", "image/png"),
    ] {
        let r = client
            .get(format!("{panel_origin}{icon}"))
            .header("Host", &panel_host)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "面板图标 {icon} 应返回 200");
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
