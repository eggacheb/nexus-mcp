//! 硬禁用本机执行器（`disableLocalExecutor`）与单域名多租户隔离端到端集成测试。

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::router::FileTransferSpec;
use crate::{HubServer, HubStartOptions};

fn make_temp_dir(tag: &str) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "nexus-mt-test-{tag}-{}-{ts}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn encode_form_pairs(pairs: &[(&str, &str)]) -> String {
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        ser.append_pair(k, v);
    }
    ser.finish()
}

fn test_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

#[tokio::test]
async fn disable_local_executor_blocks_all_host_fs_and_shell_operations() {
    let tmp = make_temp_dir("disable-local");
    let workspace = tmp.join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    fs::write(workspace.join("secret.txt"), "host_secret_content").unwrap();

    let (mcp_listener, mcp_port, panel_listener, panel_port) =
        HubServer::bind_test_port_pair(true).await;

    let root_token = "root_mcp_token_disable_local_123456";
    let root_remote_token = "root_remote_admin_token_disable_local_987654";
    let cfg_path = tmp.join("config.json");
    fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": workspace.to_string_lossy().replace('\\', "/"),
            "port": mcp_port,
            "panelPort": panel_port,
            "token": root_token,
            "remoteAdminToken": root_remote_token,
            "ingressMode": "any",
            "disableLocalExecutor": true
        }))
        .unwrap(),
    )
    .unwrap();

    let mut server = HubServer::start_with_listeners(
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
    .unwrap();

    let client = test_http_client();
    let mcp_base = format!("http://127.0.0.1:{mcp_port}");
    let panel_base = format!("http://127.0.0.1:{panel_port}");
    let panel_tok = server.panel_token().to_string();

    // 1. /health 与 /api/status 明确汇报本机执行器已禁用
    let health: Value = client
        .get(format!("{mcp_base}/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["localExecutorDisabled"], json!(true));
    assert_eq!(health["onlineNodes"], json!(0));

    let status: Value = client
        .get(format!("{panel_base}/api/status"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["localExecutorDisabled"], json!(true));
    assert_eq!(status["executor"]["state"], json!("disabled"));
    assert_eq!(status["root"], json!(""));
    assert_eq!(status["nodeCount"], json!(0));

    // 2. 禁止浏览宿主机目录、修改沙箱根、关闭强制目标绑定、创建 local 工作目标
    let browse_resp = client
        .post(format!("{panel_base}/api/browse"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(browse_resp.status(), 403);

    let root_resp = client
        .post(format!("{panel_base}/api/root"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .json(&json!({ "root": workspace.to_string_lossy() }))
        .send()
        .await
        .unwrap();
    assert_eq!(root_resp.status(), 403);

    let policy_resp = client
        .post(format!("{panel_base}/api/targets/policy"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .json(&json!({ "requireTargetBinding": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(policy_resp.status(), 403);

    let local_target_resp = client
        .post(format!("{panel_base}/api/targets"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .json(&json!({
            "id": "host_proj",
            "nodeId": "local",
            "path": workspace.to_string_lossy()
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(local_target_resp.status(), 403);

    // 3. 通过 MCP 协议尝试读取宿主机文件、执行 bash、绑定 default 均须被拒绝
    let init_resp = client
        .post(format!("{mcp_base}/mcp"))
        .header("Host", format!("127.0.0.1:{mcp_port}"))
        .header("Authorization", format!("Bearer {root_token}"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(init_resp.status(), 200);
    let sid = init_resp
        .headers()
        .get("mcp-session-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    for (id, name, args) in [
        (2, "read", json!({ "path": "secret.txt" })),
        (3, "bash", json!({ "command": "echo should_not_run" })),
        (4, "target_bind", json!({ "target_id": "default" })),
    ] {
        let resp: Value = client
            .post(format!("{mcp_base}/mcp"))
            .header("Host", format!("127.0.0.1:{mcp_port}"))
            .header("Authorization", format!("Bearer {root_token}"))
            .header("Mcp-Session-Id", &sid)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": { "name": name, "arguments": args }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            resp["result"]["isError"],
            json!(true),
            "禁用本机执行器后工具 {name} 不应成功执行: {resp}"
        );
        let text = resp["result"]["content"][0]["text"].as_str().unwrap_or("");
        assert!(
            !text.contains("host_secret_content") && !text.contains("should_not_run"),
            "禁用本机执行器后不得泄露宿主内容或输出: {text}"
        );
    }

    // 4. 校验 ExecutorRouter::transfer_file 拒绝任何涉及 local 的传输
    let dummy_cfg = std::sync::Arc::new(tokio::sync::RwLock::new(
        crate::config::load_config_from_path(&tmp.join("config.json")).unwrap(),
    ));
    let dummy_logs = std::sync::Arc::new(crate::log_store::LogStore::new(
        crate::config::LogLevel::Error,
        None,
        Vec::new(),
    ));
    let nh = crate::node_hub::NodeHub::new(
        dummy_cfg,
        tmp.join("config.json"),
        std::sync::Arc::new(tokio::sync::Mutex::new(())),
        dummy_logs,
    );
    let disabled_router = crate::router::ExecutorRouter::new_with_local_enabled(nh, false);
    assert!(!disabled_router.is_local_enabled());
    assert!(disabled_router.ping_local().await.is_err());
    assert!(
        disabled_router
            .transfer_file(FileTransferSpec {
                src_node_id: "local".into(),
                src_root: workspace.to_string_lossy().into_owned(),
                src_path: "secret.txt".into(),
                dst_node_id: "node_remote".into(),
                dst_root: "/tmp".into(),
                dst_path: "out.txt".into(),
                overwrite: true,
                delete_source: false,
            })
            .await
            .is_err()
    );

    server.shutdown(false).await;
    let _ = fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn multi_tenant_single_domain_oauth_and_strict_isolation() {
    let tmp = make_temp_dir("single-domain");
    let workspace = tmp.join("workspace");
    fs::create_dir_all(&workspace).unwrap();

    let (mcp_listener, mcp_port, _panel_listener, panel_port) =
        HubServer::bind_test_port_pair(true).await;

    let root_token = "root_mcp_token_mt_1234567890";
    let root_remote_token = "root_remote_admin_token_mt_9876543210";
    let public_domain = "https://relay.example.com";
    let cfg_path = tmp.join("config.json");
    fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": workspace.to_string_lossy().replace('\\', "/"),
            "port": mcp_port,
            "panelPort": panel_port,
            "token": root_token,
            "remoteAdminToken": root_remote_token,
            "publicUrl": public_domain,
            "tunnelMode": "external",
            "ingressMode": "any",
            "disableLocalExecutor": true
        }))
        .unwrap(),
    )
    .unwrap();

    let mut server = HubServer::start_with_listeners(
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

    let client = test_http_client();
    let base = format!("http://127.0.0.1:{mcp_port}");

    // 1. 根管理员通过远程管理 API 一键创建同伴空间 alice 与 bob
    let create_alice_resp = client
        .post(format!("{base}/api/tenants"))
        .header("Authorization", format!("Bearer {root_remote_token}"))
        .json(&json!({
            "slug": "alice",
            "label": "Alice 空间",
            "ingressMode": "any",
            "openPairingMinutes": 15,
            "issuePairCode": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(create_alice_resp.status(), 201);
    let alice_created: Value = create_alice_resp.json().await.unwrap();
    let alice_mcp_tok = alice_created["credentials"]["mcpToken"]
        .as_str()
        .unwrap()
        .to_string();
    let alice_remote_tok = alice_created["credentials"]["remoteAdminToken"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        alice_created["credentials"]["mcpUrl"],
        json!("https://relay.example.com/t/alice/mcp")
    );
    assert_eq!(
        alice_created["credentials"]["remoteUrl"],
        json!("https://relay.example.com/t/alice")
    );
    let alice_pair_code = alice_created["pairCode"]["code"].as_str().unwrap();
    let decoded_pair = nexus_executor::wire::decode_pair_code(alice_pair_code).unwrap();
    assert_eq!(decoded_pair.u, "https://relay.example.com/t/alice");

    let bob_created: Value = client
        .post(format!("{base}/api/tenants"))
        .header("Authorization", format!("Bearer {root_remote_token}"))
        .json(&json!({
            "slug": "bob",
            "label": "Bob 空间",
            "ingressMode": "any",
            "openPairingMinutes": 15,
            "issuePairCode": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob_mcp_tok = bob_created["credentials"]["mcpToken"]
        .as_str()
        .unwrap()
        .to_string();
    let bob_remote_tok = bob_created["credentials"]["remoteAdminToken"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(alice_mcp_tok, bob_mcp_tok);
    assert_ne!(alice_remote_tok, bob_remote_tok);

    // 2. 验证 GET /api/tenants 列表不泄露任何明文密钥
    let list_text = client
        .get(format!("{base}/api/tenants"))
        .header("Authorization", format!("Bearer {root_remote_token}"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!list_text.contains(&alice_mcp_tok));
    assert!(!list_text.contains(&alice_remote_tok));
    assert!(!list_text.contains(&bob_mcp_tok));

    // 3. 验证 RFC 9728 / RFC 8414 单域名路径插入式 OAuth 2.1 完整握手（针对 alice）
    let unauth_mcp = client
        .post(format!("{base}/t/alice/mcp"))
        .header("Host", "relay.example.com")
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_mcp.status(), 401);
    let www_auth = unauth_mcp
        .headers()
        .get("www-authenticate")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        www_auth.contains("https://relay.example.com/.well-known/oauth-protected-resource/t/alice/mcp"),
        "WWW-Authenticate 应按 RFC 9728 指向路径插入式资源元数据: {www_auth}"
    );

    let prm: Value = client
        .get(format!("{base}/.well-known/oauth-protected-resource/t/alice/mcp"))
        .header("Host", "relay.example.com")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prm["resource"], json!("https://relay.example.com/t/alice/mcp"));
    assert_eq!(
        prm["authorization_servers"],
        json!(["https://relay.example.com/t/alice"])
    );

    let as_meta: Value = client
        .get(format!("{base}/.well-known/oauth-authorization-server/t/alice"))
        .header("Host", "relay.example.com")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(as_meta["issuer"], json!("https://relay.example.com/t/alice"));
    assert_eq!(
        as_meta["authorization_endpoint"],
        json!("https://relay.example.com/t/alice/oauth/authorize")
    );
    assert_eq!(
        as_meta["token_endpoint"],
        json!("https://relay.example.com/t/alice/oauth/token")
    );
    assert_eq!(
        as_meta["registration_endpoint"],
        json!("https://relay.example.com/t/alice/oauth/register")
    );

    // 动态客户端注册 + PKCE S256 授权页 action 路径校验 + 令牌换取
    let reg: Value = client
        .post(format!("{base}/t/alice/oauth/register"))
        .header("Host", "relay.example.com")
        .json(&json!({
            "client_name": "Gemini Alice",
            "redirect_uris": ["https://gemini.google.com/callback"],
            "token_endpoint_auth_method": "none"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let client_id = reg["client_id"].as_str().unwrap().to_string();

    let verifier = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut hasher = Sha256::new();
    hasher.update(verifier.as_bytes());
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hasher.finalize());

    let auth_qs = encode_form_pairs(&[
        ("client_id", client_id.as_str()),
        ("redirect_uri", "https://gemini.google.com/callback"),
        ("response_type", "code"),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("state", "st_alice_1"),
    ]);
    let auth_get_html = client
        .get(format!("{base}/t/alice/oauth/authorize?{auth_qs}"))
        .header("Host", "relay.example.com")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        auth_get_html.contains("action=\"/t/alice/oauth/authorize\""),
        "租户授权页表单 action 必须包含 /t/alice 前缀"
    );

    // 使用 bob 的令牌尝试批准 alice 授权应被拒绝（401）
    let wrong_form = encode_form_pairs(&[
        ("client_id", client_id.as_str()),
        ("redirect_uri", "https://gemini.google.com/callback"),
        ("response_type", "code"),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("state", "st_alice_1"),
        ("action", "approve"),
        ("approval_token", bob_mcp_tok.as_str()),
    ]);
    let wrong_approve = client
        .post(format!("{base}/t/alice/oauth/authorize"))
        .header("Host", "relay.example.com")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(wrong_form)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_approve.status(), 401);

    // 使用 alice 自己的令牌批准并拿到 302 授权码
    let ok_form = encode_form_pairs(&[
        ("client_id", client_id.as_str()),
        ("redirect_uri", "https://gemini.google.com/callback"),
        ("response_type", "code"),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("state", "st_alice_1"),
        ("action", "approve"),
        ("approval_token", alice_mcp_tok.as_str()),
    ]);
    let ok_approve = client
        .post(format!("{base}/t/alice/oauth/authorize"))
        .header("Host", "relay.example.com")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(ok_form)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_approve.status(), 302);
    let loc = ok_approve
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap();
    let parsed_loc = url::Url::parse(loc).unwrap();
    let code = parsed_loc
        .query_pairs()
        .find(|(k, _)| k == "code")
        .map(|(_, v)| v.into_owned())
        .unwrap();

    let token_form = encode_form_pairs(&[
        ("grant_type", "authorization_code"),
        ("client_id", client_id.as_str()),
        ("redirect_uri", "https://gemini.google.com/callback"),
        ("code", code.as_str()),
        ("code_verifier", verifier),
    ]);
    let token_resp: Value = client
        .post(format!("{base}/t/alice/oauth/token"))
        .header("Host", "relay.example.com")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(token_form)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_access_token = token_resp["access_token"].as_str().unwrap().to_string();

    // 4. 验证跨租户与根主控令牌严格隔离
    let alice_ok = client
        .post(format!("{base}/t/alice/mcp"))
        .header("Host", "relay.example.com")
        .header("Authorization", format!("Bearer {alice_access_token}"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "Gemini Alice", "version": "1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(alice_ok.status(), 200);

    // alice 的 OAuth token 与静态 token 均不得访问 bob 或根主控
    for target_url in [format!("{base}/t/bob/mcp"), format!("{base}/mcp")] {
        for tok in [&alice_access_token, &alice_mcp_tok] {
            let denied = client
                .post(&target_url)
                .header("Host", "relay.example.com")
                .header("Authorization", format!("Bearer {tok}"))
                .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
                .send()
                .await
                .unwrap();
            assert_eq!(
                denied.status(),
                401,
                "alice 令牌不应访问 {target_url}"
            );
        }
    }

    // 5. 验证租户远程管理 API 权限边界
    let alice_status: Value = client
        .get(format!("{base}/t/alice/api/status"))
        .header("Authorization", format!("Bearer {alice_remote_tok}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(alice_status["tenantSlug"], json!("alice"));
    assert_eq!(alice_status["tenantsEnabled"], json!(false));
    assert_eq!(alice_status["localExecutorDisabled"], json!(true));
    assert_eq!(alice_status["publicUrl"], json!("https://relay.example.com/t/alice"));

    // alice 不能查看或管理多租户、不能关机、不能启停共享服务、不能修改公网入口、不能用自己令牌进 bob
    assert_eq!(
        client
            .get(format!("{base}/t/alice/api/tenants"))
            .header("Authorization", format!("Bearer {alice_remote_tok}"))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        client
            .post(format!("{base}/t/alice/api/shutdown"))
            .header("Authorization", format!("Bearer {alice_remote_tok}"))
            .json(&json!({ "includeTunnel": false }))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        client
            .post(format!("{base}/t/alice/api/service"))
            .header("Authorization", format!("Bearer {alice_remote_tok}"))
            .json(&json!({ "action": "stop" }))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        client
            .post(format!("{base}/t/alice/api/public-url"))
            .header("Authorization", format!("Bearer {alice_remote_tok}"))
            .json(&json!({ "publicUrl": "https://evil.example.com" }))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    // 防 SSRF：租户不得新增指向回环或任意内网的上游 MCP，且不得篡改 tunnelUrl
    assert_eq!(
        client
            .post(format!("{base}/t/alice/api/upstreams/create"))
            .header("Authorization", format!("Bearer {alice_remote_tok}"))
            .json(&json!({ "id": "ssrf", "url": format!("{base}/api/tenants") }))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        client
            .post(format!("{base}/t/alice/api/settings"))
            .header("Authorization", format!("Bearer {alice_remote_tok}"))
            .json(&json!({ "tunnelUrl": "https://evil.example.com" }))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        client
            .get(format!("{base}/t/bob/api/status"))
            .header("Authorization", format!("Bearer {alice_remote_tok}"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        client
            .get(format!("{base}/api/tenants"))
            .header("Authorization", format!("Bearer {alice_remote_tok}"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );

    // 6. 停用与彻底删除 bob 空间
    let disable_bob = client
        .post(format!("{base}/api/tenants/bob"))
        .header("Authorization", format!("Bearer {root_remote_token}"))
        .json(&json!({ "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(disable_bob.status(), 200);
    assert_eq!(
        client
            .post(format!("{base}/t/bob/mcp"))
            .header("Host", "relay.example.com")
            .header("Authorization", format!("Bearer {bob_mcp_tok}"))
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    let del_bob = client
        .delete(format!("{base}/api/tenants/bob"))
        .header("Authorization", format!("Bearer {root_remote_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(del_bob.status(), 200);
    assert!(!tmp.join("tenants").join("bob").exists());

    server.shutdown(false).await;
    let _ = fs::remove_dir_all(&tmp);
}

fn extract_hidden_input(html: &str, name: &str) -> Option<String> {
    let needle = format!("name=\"{name}\"");
    let pos = html.find(&needle)?;
    let tail = &html[pos + needle.len()..];
    let val_marker = "value=\"";
    let vpos = tail.find(val_marker)?;
    let after = &tail[vpos + val_marker.len()..];
    let end = after.find('"')?;
    Some(after[..end].to_string())
}

#[tokio::test]
async fn unified_password_auth_zero_login_oauth_and_auto_grant() {
    let tmp = make_temp_dir("auth-oauth-autogrant");
    let (mcp_listener, mcp_port, _, _) = HubServer::bind_test_port_pair(false).await;

    let admin_pw = "AdminPass!2026#Strong";
    let admin_hash = crate::auth::hash_password(admin_pw);
    let cfg_path = tmp.join("config.json");
    fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "port": mcp_port,
            "publicUrl": "https://relay.example.com",
            "adminUsername": "boss",
            "adminPasswordHash": admin_hash,
            "ingressMode": "any",
            "disableLocalExecutor": true,
            "disableNodeDist": true,
            "trustedProxies": ["127.0.0.1/32"]
        }))
        .unwrap(),
    )
    .unwrap();

    let mut server = HubServer::start_with_listeners(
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

    let client = test_http_client();
    let base = format!("http://127.0.0.1:{mcp_port}");

    // 1. 管理员用错误密码登录应被拒绝，跨站 Origin 登录请求应返回 403
    let cross_origin_login = client
        .post(format!("{base}/api/auth/login"))
        .header("Host", "relay.example.com")
        .header("Origin", "https://evil.example.net")
        .header("X-Forwarded-For", "203.0.113.9")
        .json(&json!({ "username": "boss", "password": admin_pw }))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_origin_login.status(), 403);

    let bad_login = client
        .post(format!("{base}/api/auth/login"))
        .header("Host", "relay.example.com")
        .header("X-Forwarded-For", "203.0.113.10")
        .json(&json!({ "username": "boss", "password": "wrong-password-123" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_login.status(), 401);

    // 2. 管理员用正确账号密码登录，自动定位根空间
    let admin_login: Value = client
        .post(format!("{base}/api/auth/login"))
        .header("Host", "relay.example.com")
        .header("X-Forwarded-For", "203.0.113.11")
        .json(&json!({ "username": "boss", "password": admin_pw }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(admin_login["ok"], json!(true));
    assert_eq!(admin_login["role"], json!("admin"));
    assert_eq!(admin_login["username"], json!("boss"));
    assert_eq!(admin_login["spaceUrl"], json!("https://relay.example.com"));
    assert_eq!(admin_login["mcpUrl"], json!("https://relay.example.com/mcp"));
    let admin_token = admin_login["sessionToken"].as_str().unwrap().to_string();
    assert!(!admin_token.is_empty());

    // 根状态上报账号身份与密码认证已启用
    let root_status: Value = client
        .get(format!("{base}/api/status"))
        .header("Authorization", format!("Bearer {admin_token}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(root_status["accountUsername"], json!("boss"));
    assert_eq!(root_status["accountRole"], json!("admin"));
    assert_eq!(root_status["passwordAuthEnabled"], json!(true));
    assert_eq!(root_status["localExecutorDisabled"], json!(true));

    // 3. 安全校验：拒绝弱口令、含账号名密码及与管理员同名的账号
    assert_eq!(
        client
            .post(format!("{base}/api/tenants"))
            .header("Authorization", format!("Bearer {admin_token}"))
            .json(&json!({ "slug": "boss", "password": "K9m!P2xQ7v#2026" }))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        client
            .post(format!("{base}/api/tenants"))
            .header("Authorization", format!("Bearer {admin_token}"))
            .json(&json!({ "slug": "alice", "password": "12345678" }))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        client
            .post(format!("{base}/api/tenants"))
            .header("Authorization", format!("Bearer {admin_token}"))
            .json(&json!({ "slug": "alice", "password": "AliceInit!2026" }))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );

    // 管理员创建带强密码的租户 alice，租户凭统一入口登录自动路由至 /t/alice
    let alice_pw = "K9m!P2xQ7v#2026";
    let created: Value = client
        .post(format!("{base}/api/tenants"))
        .header("Authorization", format!("Bearer {admin_token}"))
        .json(&json!({
            "slug": "alice",
            "label": "Alice",
            "password": alice_pw,
            "ingressMode": "any",
            "openPairingMinutes": 15,
            "issuePairCode": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created["ok"], json!(true));
    assert_eq!(created["credentials"]["username"], json!("alice"));
    assert_eq!(created["credentials"]["password"], json!(alice_pw));
    assert_eq!(created["credentials"]["serverUrl"], json!("https://relay.example.com"));

    let alice_login: Value = client
        .post(format!("{base}/api/auth/login"))
        .header("Host", "relay.example.com")
        .header("X-Forwarded-For", "203.0.113.12")
        .json(&json!({ "username": "alice", "password": alice_pw }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(alice_login["ok"], json!(true));
    assert_eq!(alice_login["role"], json!("user"));
    assert_eq!(alice_login["tenantSlug"], json!("alice"));
    assert_eq!(alice_login["spaceUrl"], json!("https://relay.example.com/t/alice"));
    assert_eq!(alice_login["mcpUrl"], json!("https://relay.example.com/t/alice/mcp"));
    let alice_token = alice_login["sessionToken"].as_str().unwrap().to_string();

    // 4. 租户自行修改密码：禁止新旧相同，修改成功后旧会话令牌立即失效、新令牌可用
    assert_eq!(
        client
            .post(format!("{base}/t/alice/api/auth/change-password"))
            .header("Authorization", format!("Bearer {alice_token}"))
            .json(&json!({ "currentPassword": alice_pw, "newPassword": alice_pw }))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let alice_new_pw = "W4r@T8zN3c$2026";
    let chpw: Value = client
        .post(format!("{base}/t/alice/api/auth/change-password"))
        .header("Authorization", format!("Bearer {alice_token}"))
        .json(&json!({ "currentPassword": alice_pw, "newPassword": alice_new_pw }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(chpw["ok"], json!(true));
    let alice_token_2 = chpw["sessionToken"].as_str().unwrap().to_string();
    assert_ne!(alice_token_2, alice_token);

    assert_eq!(
        client
            .get(format!("{base}/t/alice/api/status"))
            .header("Authorization", format!("Bearer {alice_token}"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        client
            .get(format!("{base}/t/alice/api/status"))
            .header("Authorization", format!("Bearer {alice_token_2}"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // 5. 管理员重置 alice 密码后，旧会话失效且新密码可登录
    let reset: Value = client
        .post(format!("{base}/api/tenants/alice/reset-password"))
        .header("Authorization", format!("Bearer {admin_token}"))
        .json(&json!({ "revokeOAuth": false }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reset["ok"], json!(true));
    let alice_reset_pw = reset["credentials"]["password"].as_str().unwrap().to_string();
    assert!(alice_reset_pw.len() >= 12);

    assert_eq!(
        client
            .get(format!("{base}/t/alice/api/status"))
            .header("Authorization", format!("Bearer {alice_token_2}"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let alice_relogin = client
        .post(format!("{base}/api/auth/login"))
        .header("Host", "relay.example.com")
        .header("X-Forwarded-For", "203.0.113.13")
        .json(&json!({ "username": "alice", "password": alice_reset_pw }))
        .send()
        .await
        .unwrap();
    assert_eq!(alice_relogin.status(), 200);
    let alice_relogin_json: Value = alice_relogin.json().await.unwrap();
    let alice_token_3 = alice_relogin_json["sessionToken"].as_str().unwrap().to_string();

    // 6. OAuth 2.1 授权页：需输入配对窗口下发的一次性 6 位验证码 + 同源 Cookie/consent_nonce，批准后自动上锁
    let alice_open_status: Value = client
        .post(format!("{base}/t/alice/api/pairing/open"))
        .header("Authorization", format!("Bearer {alice_token_3}"))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_pairing_pin = alice_open_status["security"]["pairingCode"]
        .as_str()
        .expect("开启配对窗口后应生成 6 位配对验证码")
        .to_string();
    assert_eq!(alice_pairing_pin.len(), 6);

    let reg: Value = client
        .post(format!("{base}/t/alice/oauth/register"))
        .header("Host", "relay.example.com")
        .json(&json!({
            "client_name": "Gemini Zero-Login",
            "redirect_uris": ["https://gemini.google.com/callback"],
            "token_endpoint_auth_method": "none"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let client_id = reg["client_id"].as_str().unwrap().to_string();
    let verifier = "zero_login_pkce_verifier_string_with_sufficient_entropy_1234567890";
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(verifier.as_bytes()));

    let auth_get_resp = client
        .get(format!("{base}/t/alice/oauth/authorize"))
        .header("Host", "relay.example.com")
        .query(&[
            ("response_type", "code"),
            ("client_id", client_id.as_str()),
            ("redirect_uri", "https://gemini.google.com/callback"),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("state", "st_zero_1"),
            ("resource", "https://relay.example.com/t/alice/mcp"),
        ])
        .send()
        .await
        .unwrap();
    let consent_cookie = auth_get_resp
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|raw| {
            let first = raw.split(';').next()?.trim();
            first.starts_with("nexus_oauth_consent=").then(|| first.to_string())
        })
        .expect("OAuth 授权页应下发 HttpOnly nexus_oauth_consent Cookie");
    let auth_html = auth_get_resp.text().await.unwrap();
    let nonce = extract_hidden_input(&auth_html, "consent_nonce")
        .expect("OAuth 授权页应包含隐藏的 consent_nonce");
    assert!(
        !auth_html.contains("name=\"approval_token\""),
        "免登录 OAuth 授权页不应再出现令牌输入框"
    );

    // 跨站 Origin / Sec-Fetch-Site 提交必须被 403 拦截（且不消耗有效 nonce）
    let cross_site_oauth = client
        .post(format!("{base}/t/alice/oauth/authorize"))
        .header("Host", "relay.example.com")
        .header("Origin", "https://evil.example.net")
        .header("Sec-Fetch-Site", "cross-site")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(encode_form_pairs(&[
            ("action", "approve"),
            ("response_type", "code"),
            ("consent_nonce", &nonce),
            ("client_id", &client_id),
            ("redirect_uri", "https://gemini.google.com/callback"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", "st_zero_1"),
            ("resource", "https://relay.example.com/t/alice/mcp"),
        ]))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_site_oauth.status(), 403);

    // 无 consent_nonce 且无 approval_token 时应被拒绝（返回 401，不 302 签发 code）
    let missing_nonce = client
        .post(format!("{base}/t/alice/oauth/authorize"))
        .header("Host", "relay.example.com")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(encode_form_pairs(&[
            ("action", "approve"),
            ("response_type", "code"),
            ("client_id", &client_id),
            ("redirect_uri", "https://gemini.google.com/callback"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", "st_zero_1"),
            ("resource", "https://relay.example.com/t/alice/mcp"),
        ]))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_nonce.status(), 401);

    // 携带有效同源浏览器头 + 匹配的 HttpOnly Cookie + consent_nonce + 6 位配对验证码确认授权
    let approved = client
        .post(format!("{base}/t/alice/oauth/authorize"))
        .header("Host", "relay.example.com")
        .header("Origin", "https://relay.example.com")
        .header("Sec-Fetch-Site", "same-origin")
        .header("Cookie", &consent_cookie)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(encode_form_pairs(&[
            ("action", "approve"),
            ("response_type", "code"),
            ("consent_nonce", &nonce),
            ("pairing_code", &alice_pairing_pin),
            ("client_id", &client_id),
            ("redirect_uri", "https://gemini.google.com/callback"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", "st_zero_1"),
            ("resource", "https://relay.example.com/t/alice/mcp"),
        ]))
        .send()
        .await
        .unwrap();
    assert_eq!(approved.status(), 302);
    let loc = approved
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        loc.starts_with("https://gemini.google.com/callback?") && loc.contains("code="),
        "302 回调应携带授权码: {loc}"
    );

    // 重放同一个 consent_nonce 必须失败（401）
    let replayed = client
        .post(format!("{base}/t/alice/oauth/authorize"))
        .header("Host", "relay.example.com")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(encode_form_pairs(&[
            ("action", "approve"),
            ("response_type", "code"),
            ("consent_nonce", &nonce),
            ("client_id", &client_id),
            ("redirect_uri", "https://gemini.google.com/callback"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", "st_zero_1"),
            ("resource", "https://relay.example.com/t/alice/mcp"),
        ]))
        .send()
        .await
        .unwrap();
    assert_eq!(replayed.status(), 401);

    // 7. 根主控在纯服务端模式下为受限节点添加工作区时，autoGrant=true 自动补齐目录白名单
    // 通过配对码注册一个测试节点并将其切至白名单模式，验证纯服务端根空间的节点管理与自动授权
    let pair_resp: Value = client
        .post(format!("{base}/api/nodes/pair-code"))
        .header("Authorization", format!("Bearer {admin_token}"))
        .json(&json!({ "label": "admin-pc" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let code = pair_resp["code"].as_str().unwrap().to_string();
    let decoded = nexus_executor::wire::decode_pair_code(&code).unwrap();
    let paired: Value = client
        .post(format!("{base}/node/pair"))
        .json(&json!({
            "secret": decoded.c,
            "hostname": "admin-pc",
            "os": "windows",
            "arch": "x86_64",
            "version": "2.0.0",
            "shell": "powershell"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let node_id = paired["nodeId"].as_str().unwrap().to_string();

    let restrict_resp = client
        .post(format!("{base}/api/nodes/{node_id}/update"))
        .header("Authorization", format!("Bearer {admin_token}"))
        .json(&json!({ "restricted": true, "grants": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(restrict_resp.status(), 200);

    let created_target: Value = client
        .post(format!("{base}/api/targets"))
        .header("Authorization", format!("Bearer {admin_token}"))
        .json(&json!({
            "id": "demo-app",
            "label": "demo-app",
            "nodeId": node_id,
            "path": "D:/Github/demo-app",
            "autoGrant": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created_target["target"]["id"], json!("demo-app"));
    assert_eq!(created_target["autoGranted"], json!(true));

    let nodes_after: Value = client
        .get(format!("{base}/api/nodes"))
        .header("Authorization", format!("Bearer {admin_token}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let target_node = nodes_after["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == json!(node_id))
        .unwrap();
    let grants = target_node["grants"].as_array().unwrap();
    assert!(
        grants.iter().any(|g| g["path"] == json!("D:/Github/demo-app") && g["readonly"] == json!(false)),
        "autoGrant 应自动向节点写入读写白名单: {grants:?}"
    );

    server.shutdown(false).await;
    let _ = fs::remove_dir_all(&tmp);
}
