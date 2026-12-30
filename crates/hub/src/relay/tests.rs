//! 云端纯中继 + 本地 `HubServer` 反向 WSS 隧道端到端集成测试。

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::config::LogLevel;
use crate::hub_runtime::{HubServer, HubStartOptions};
use crate::node_hub::detect_lan_ipv4_urls;
use crate::relay::{RelayStartOptions, start_relay_server};

fn unique_temp_dir(prefix: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nonce}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create tempdir");
    dir
}

fn free_local_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    l.local_addr().unwrap().port()
}

fn write_local_hub_config(dir: &std::path::Path, mcp_port: u16, panel_port: u16) -> PathBuf {
    let cfg_path = dir.join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": dir.to_string_lossy().replace('\\', "/"),
            "port": mcp_port,
            "panelPort": panel_port,
            "token": "local_relay_e2e_mcp_token_1234567890",
            "ingressMode": "any",
            "lanDiscovery": false
        }))
        .unwrap(),
    )
    .unwrap();
    cfg_path
}

async fn wait_until_relay_connected(
    client: &reqwest::Client,
    panel_url: &str,
    panel_token: &str,
) -> Value {
    for _ in 0..80 {
        if let Ok(resp) = client
            .get(format!("{panel_url}/api/status"))
            .header("X-Nexus-Panel-Token", panel_token)
            .send()
            .await
            && let Ok(val) = resp.json::<Value>().await
            && val["relay"]["connected"] == json!(true)
        {
            return val;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("等待本机 HubServer 连上云端中继超时");
}

#[tokio::test]
async fn pure_relay_e2e_zero_disk_history_oauth_mcp_and_multi_account() {
    let relay_dir = unique_temp_dir("nexus-relay-e2e-srv");
    let admin_dir = unique_temp_dir("nexus-relay-e2e-admin");
    let alice_dir = unique_temp_dir("nexus-relay-e2e-alice");

    let relay_port = free_local_port();
    let relay_base = format!("http://127.0.0.1:{relay_port}");
    let relay_handle = start_relay_server(RelayStartOptions {
        data_dir: relay_dir.clone(),
        port: relay_port,
        public_url: Some(relay_base.clone()),
        trusted_proxies: Vec::new(),
        admin_username: Some("admin".to_string()),
        admin_password: Some("RootSecret987!".to_string()),
        log_level: LogLevel::Warn,
        min_client_version: None,
    })
    .await
    .expect("start relay server");

    // 1. 启动管理员本机 HubServer
    let (admin_mcp_l, admin_mcp_p, admin_panel_l, admin_panel_p) =
        HubServer::bind_test_port_pair(false).await;
    let admin_cfg = write_local_hub_config(&admin_dir, admin_mcp_p, admin_panel_p);
    let mut admin_hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: admin_cfg,
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        admin_mcp_l,
        Some(admin_panel_l),
    )
    .await
    .expect("start admin local hub");
    let admin_panel_url = admin_hub.panel_url().unwrap().to_string();
    let admin_panel_tok = admin_hub.panel_token().to_string();

    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    // 2. 管理员本机登录云端纯中继
    let login_resp = http
        .post(format!("{admin_panel_url}/api/relay/login"))
        .header("X-Nexus-Panel-Token", &admin_panel_tok)
        .json(&json!({
            "serverUrl": relay_base,
            "username": "admin",
            "password": "RootSecret987!"
        }))
        .send()
        .await
        .expect("admin relay login");
    assert_eq!(login_resp.status().as_u16(), 200);

    let admin_status = wait_until_relay_connected(&http, &admin_panel_url, &admin_panel_tok).await;
    assert_eq!(admin_status["tunnel"]["mode"], json!("relay"));
    assert_eq!(admin_status["tunnel"]["state"], json!("up"));
    assert_eq!(admin_status["tenantsEnabled"], json!(true));
    assert_eq!(admin_status["relay"]["role"], json!("admin"));

    // 3. 中继边缘严格白名单：内部路径一律隐身 404，绝不进入反向隧道；品牌图标由中继直接自托管
    for forbidden_path in ["/api/status", "/node/ws", "/health", "/"] {
        let r = http
            .get(format!("{relay_base}{forbidden_path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status().as_u16(),
            404,
            "中继路径 {forbidden_path} 应直接返回隐身 404"
        );
    }
    for (icon_path, expected_ct) in [
        ("/favicon.svg", "image/svg+xml"),
        ("/icon.png", "image/png"),
        ("/favicon.ico", "image/png"),
    ] {
        let r = http
            .get(format!("{relay_base}{icon_path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 200, "中继应直接返回图标 {icon_path}");
        let ct = r
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(ct.starts_with(expected_ct), "图标 Content-Type 异常: {ct}");
    }
    let bad_tenant_icon = http
        .get(format!("{relay_base}/t/nonexistent-user/icon.png"))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_tenant_icon.status().as_u16(), 404);

    // 4. 通过纯中继完成管理员完整 OAuth 2.1 + MCP initialize 链路
    let prm = http
        .get(format!("{relay_base}/.well-known/oauth-protected-resource"))
        .send()
        .await
        .unwrap();
    assert_eq!(prm.status().as_u16(), 200);
    let prm_json: Value = prm.json().await.unwrap();
    assert_eq!(prm_json["resource"], json!(format!("{relay_base}/mcp")));

    // 开放本机配对窗口并获取一次性 6 位验证码
    let open_pair = http
        .post(format!("{admin_panel_url}/api/pairing/open"))
        .header("X-Nexus-Panel-Token", &admin_panel_tok)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(open_pair.status().as_u16(), 200);
    let open_pair_json: Value = open_pair.json().await.unwrap();
    let pairing_pin = open_pair_json["pairingCode"]
        .as_str()
        .expect("开启配对后应返回 6 位验证码")
        .to_string();
    assert_eq!(pairing_pin.len(), 6);

    // 动态注册客户端
    let reg = http
        .post(format!("{relay_base}/oauth/register"))
        .json(&json!({
            "client_name": "Relay E2E Client",
            "redirect_uris": ["https://gemini.google.com/callback"],
            "token_endpoint_auth_method": "none"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg.status().as_u16(), 201);
    let reg_json: Value = reg.json().await.unwrap();
    let client_id = reg_json["client_id"].as_str().unwrap().to_string();

    // PKCE S256
    let verifier = "relay_e2e_pkce_verifier_0123456789abcdef0123456789";
    let digest = Sha256::digest(verifier.as_bytes());
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);

    let auth_get = http
        .get(format!(
            "{relay_base}/oauth/authorize?response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fgemini.google.com%2Fcallback&state=st1&code_challenge={challenge}&code_challenge_method=S256"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(auth_get.status().as_u16(), 200);
    assert_eq!(
        auth_get
            .headers()
            .get(reqwest::header::REFERRER_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some("same-origin"),
        "授权页应返回 Referrer-Policy: same-origin 避免 Chromium 表单 POST 发 Origin: null"
    );
    let cookie_hdr = auth_get
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|s| s.starts_with("nexus_oauth_consent="))
        .expect("consent cookie set")
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let html = auth_get.text().await.unwrap();
    assert!(
        html.contains("name=\"pairing_code\""),
        "授权页应包含 6 位配对验证码输入框"
    );
    let nonce_marker = "name=\"consent_nonce\" value=\"";
    let start = html.find(nonce_marker).expect("consent_nonce input") + nonce_marker.len();
    let end = html[start..].find('"').unwrap() + start;
    let consent_nonce = html[start..end].to_string();

    // 错误 6 位验证码必须被拒（401），并刷新新 nonce 供重试
    let bad_pin = if pairing_pin == "000000" { "111111" } else { "000000" };
    let bad_post = http
        .post(format!("{relay_base}/oauth/authorize"))
        .header(reqwest::header::COOKIE, &cookie_hdr)
        .header(reqwest::header::ORIGIN, "null")
        .header("Sec-Fetch-Site", "same-origin")
        .form(&[
            ("response_type", "code"),
            ("client_id", client_id.as_str()),
            ("redirect_uri", "https://gemini.google.com/callback"),
            ("state", "st1"),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("consent_nonce", consent_nonce.as_str()),
            ("pairing_code", bad_pin),
            ("action", "approve"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(bad_post.status().as_u16(), 401);
    let cookie_hdr2 = bad_post
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|s| s.starts_with("nexus_oauth_consent="))
        .expect("fresh consent cookie set")
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let html2 = bad_post.text().await.unwrap();
    let start2 = html2.find(nonce_marker).expect("fresh nonce") + nonce_marker.len();
    let end2 = html2[start2..].find('"').unwrap() + start2;
    let consent_nonce2 = html2[start2..end2].to_string();

    // 正确 6 位验证码（兼容空格分隔与 Chromium Origin: null + Sec-Fetch-Site: same-origin）应放行并自动上锁
    let spaced_pin = format!("{} {}", &pairing_pin[..3], &pairing_pin[3..]);
    let auth_post = http
        .post(format!("{relay_base}/oauth/authorize"))
        .header(reqwest::header::COOKIE, &cookie_hdr2)
        .header(reqwest::header::ORIGIN, "null")
        .header("Sec-Fetch-Site", "same-origin")
        .form(&[
            ("response_type", "code"),
            ("client_id", client_id.as_str()),
            ("redirect_uri", "https://gemini.google.com/callback"),
            ("state", "st1"),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("consent_nonce", consent_nonce2.as_str()),
            ("pairing_code", spaced_pin.as_str()),
            ("action", "approve"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(auth_post.status().as_u16(), 302);

    // 验证授权成功后配对窗口已立即自动上锁且验证码已清空
    let after_approve_status: Value = http
        .get(format!("{admin_panel_url}/api/status"))
        .header("X-Nexus-Panel-Token", &admin_panel_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_approve_status["security"]["locked"], json!(true));
    assert!(after_approve_status["security"]["pairingCode"].is_null());
    let location = auth_post
        .headers()
        .get(reqwest::header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap();
    let parsed_loc = url::Url::parse(location).unwrap();
    let code = parsed_loc
        .query_pairs()
        .find(|(k, _)| k == "code")
        .map(|(_, v)| v.into_owned())
        .expect("authorization code");

    let tok_resp = http
        .post(format!("{relay_base}/oauth/token"))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("client_id", client_id.as_str()),
            ("redirect_uri", "https://gemini.google.com/callback"),
            ("code_verifier", verifier),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(tok_resp.status().as_u16(), 200);
    let tok_json: Value = tok_resp.json().await.unwrap();
    let access_token = tok_json["access_token"].as_str().unwrap().to_string();

    // 通过中继向本机 MCP 发公网形态 initialize（含 X-Forwarded-For，验证透传公网 Host 通过校验不报 403 invalid_host）
    let mcp_resp = http
        .post(format!("{relay_base}/mcp"))
        .header("X-Forwarded-For", "66.249.64.1")
        .bearer_auth(&access_token)
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "relay-e2e", "version": "1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(mcp_resp.status().as_u16(), 200);
    let mcp_body = mcp_resp.text().await.unwrap();
    assert!(
        mcp_body.contains("nexus-mcp"),
        "经中继转发的 MCP initialize 响应异常: {mcp_body}"
    );

    // 5. 管理员经本地代理 /api/tenants 创建子账号 alice
    let create_alice = http
        .post(format!("{admin_panel_url}/api/tenants"))
        .header("X-Nexus-Panel-Token", &admin_panel_tok)
        .json(&json!({
            "slug": "alice",
            "password": "Wonderland987!",
            "label": "Alice",
            "ingressMode": "any"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(create_alice.status().as_u16(), 200);
    let create_json: Value = create_alice.json().await.unwrap();
    assert_eq!(
        create_json["credentials"]["mcpUrl"],
        json!(format!("{relay_base}/t/alice/mcp"))
    );

    // 启动 Alice 自己的本地 HubServer 并连上中继
    let (alice_mcp_l, alice_mcp_p, alice_panel_l, alice_panel_p) =
        HubServer::bind_test_port_pair(false).await;
    let alice_cfg = write_local_hub_config(&alice_dir, alice_mcp_p, alice_panel_p);
    let mut alice_hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: alice_cfg,
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        alice_mcp_l,
        Some(alice_panel_l),
    )
    .await
    .expect("start alice local hub");
    let alice_panel_url = alice_hub.panel_url().unwrap().to_string();
    let alice_panel_tok = alice_hub.panel_token().to_string();

    let alice_login = http
        .post(format!("{alice_panel_url}/api/relay/login"))
        .header("X-Nexus-Panel-Token", &alice_panel_tok)
        .json(&json!({
            "serverUrl": relay_base,
            "username": "alice",
            "password": "Wonderland987!"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(alice_login.status().as_u16(), 200);
    let alice_login_json: Value = alice_login.json().await.unwrap();
    assert_eq!(
        alice_login_json["slug"],
        json!("alice"),
        "子账号登录响应应正确返回 slug"
    );

    let alice_status = wait_until_relay_connected(&http, &alice_panel_url, &alice_panel_tok).await;
    assert_eq!(alice_status["tenantsEnabled"], json!(false));
    assert_eq!(
        alice_status["relay"]["slug"],
        json!("alice"),
        "子账号登录后 status.relay.slug 必须正确持久化且非空"
    );
    assert_eq!(alice_status["relay"]["role"], json!("user"));
    assert_eq!(
        alice_status["tunnel"]["publicUrl"],
        json!(format!("{relay_base}/t/alice"))
    );

    // 非管理员子账号禁止查看或修改版本策略（403）
    let alice_policy_post = http
        .post(format!("{alice_panel_url}/api/relay/policy"))
        .header("X-Nexus-Panel-Token", &alice_panel_tok)
        .json(&json!({ "minClientVersion": "2.0.0" }))
        .send()
        .await
        .unwrap();
    assert_eq!(alice_policy_post.status().as_u16(), 403);

    // 验证 RFC 9728 路径插入式 /.well-known/oauth-protected-resource/t/alice/mcp 返回精确 /t/alice 资源地址
    let alice_prm = http
        .get(format!(
            "{relay_base}/.well-known/oauth-protected-resource/t/alice/mcp"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(alice_prm.status().as_u16(), 200);
    let alice_prm_json: Value = alice_prm.json().await.unwrap();
    assert_eq!(
        alice_prm_json["resource"],
        json!(format!("{relay_base}/t/alice/mcp"))
    );

    // 6. 管理员停用 alice -> 立即踢断中继并隐身 404
    let disable_alice = http
        .post(format!("{admin_panel_url}/api/tenants/alice"))
        .header("X-Nexus-Panel-Token", &admin_panel_tok)
        .json(&json!({ "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(disable_alice.status().as_u16(), 200);

    let disabled_prm = http
        .get(format!(
            "{relay_base}/.well-known/oauth-protected-resource/t/alice/mcp"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(disabled_prm.status().as_u16(), 404);

    // 7. 核验云端纯中继目录零历史落盘（无 history.db / oauth-store.json / logs 目录）
    assert!(relay_dir.join("relay-users.json").is_file());
    assert!(
        !relay_dir.join("history.db").exists(),
        "纯中继绝不能生成 history.db"
    );
    assert!(
        !relay_dir.join("oauth-store.json").exists(),
        "纯中继绝不能生成 oauth-store.json"
    );
    assert!(
        !relay_dir.join("logs").exists(),
        "纯中继绝不能落盘用户日志目录"
    );

    alice_hub.shutdown(true).await;
    admin_hub.shutdown(true).await;
    relay_handle.stop().await;
    let _ = std::fs::remove_dir_all(&relay_dir);
    let _ = std::fs::remove_dir_all(&admin_dir);
    let _ = std::fs::remove_dir_all(&alice_dir);
}

#[tokio::test]
async fn relay_min_client_version_enforces_426_on_login_ws_and_hot_policy_kick() {
    let relay_dir = unique_temp_dir("nexus-relay-minver-srv");
    let client_dir = unique_temp_dir("nexus-relay-minver-cli");

    let relay_port = free_local_port();
    let relay_base = format!("http://127.0.0.1:{relay_port}");
    let relay_handle = start_relay_server(RelayStartOptions {
        data_dir: relay_dir.clone(),
        port: relay_port,
        public_url: Some(relay_base.clone()),
        trusted_proxies: Vec::new(),
        admin_username: Some("admin".to_string()),
        admin_password: Some("RootSecret987!".to_string()),
        log_level: LogLevel::Warn,
        min_client_version: Some("9.0.0".to_string()),
    })
    .await
    .expect("start relay with min version");

    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. 错误口令即使携带低版本头也必须返回 401 且绝不泄露 minClientVersion
    let bad_pw_login = http
        .post(format!("{relay_base}/api/auth/login"))
        .header("X-Nexus-Client-Version", "2.1.0")
        .json(&json!({ "username": "admin", "password": "WrongPassword123!" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_pw_login.status().as_u16(), 401);
    let bad_pw_body: Value = bad_pw_login.json().await.unwrap();
    assert!(
        bad_pw_body.get("minClientVersion").is_none(),
        "未认证请求绝不能泄露 minClientVersion"
    );

    // 2. 低版本登录必须返回 426 Upgrade Required 并携带 minClientVersion
    let blocked_login = http
        .post(format!("{relay_base}/api/auth/login"))
        .header("X-Nexus-Client-Version", "2.1.0")
        .json(&json!({ "username": "admin", "password": "RootSecret987!" }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_login.status().as_u16(), 426);
    let blocked_body: Value = blocked_login.json().await.unwrap();
    assert_eq!(blocked_body["code"], json!("CLIENT_UPDATE_REQUIRED"));
    assert_eq!(blocked_body["minClientVersion"], json!("9.0.0"));

    // 3. 达标版本登录成功并拿到管理员 token
    let ok_login = http
        .post(format!("{relay_base}/api/auth/login"))
        .header("X-Nexus-Client-Version", "9.0.0")
        .json(&json!({ "username": "admin", "password": "RootSecret987!" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_login.status().as_u16(), 200);
    let ok_body: Value = ok_login.json().await.unwrap();
    let admin_tok = ok_body["sessionToken"].as_str().unwrap().to_string();
    assert_eq!(ok_body["minClientVersion"], json!("9.0.0"));

    // 3b. S4 回归：已持有合法 sessionToken 时，另一台低版本客户端用正确账密触发 426 绝不能破坏原 token
    let blocked_after_ok = http
        .post(format!("{relay_base}/api/auth/login"))
        .header("X-Nexus-Client-Version", "2.1.0")
        .json(&json!({ "username": "admin", "password": "RootSecret987!" }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_after_ok.status().as_u16(), 426);

    let verify_tok_alive = http
        .get(format!("{relay_base}/relay/policy"))
        .bearer_auth(&admin_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(
        verify_tok_alive.status().as_u16(),
        200,
        "426 拒绝低版本登录必须零副作用，原有合法 sessionToken 必须继续有效"
    );

    // 3c. 安全加固回归：WS 握手缺少 X-Nexus-Client-Version 应被 426 拒绝；/relay/policy 拒绝跨站与非法版本
    let ws_url = format!("ws://127.0.0.1:{relay_port}/relay/ws");
    let mut ws_req = ws_url.as_str().into_client_request().expect("build ws req");
    ws_req.headers_mut().insert(
        axum::http::header::AUTHORIZATION,
        axum::http::HeaderValue::from_str(&format!("Bearer {admin_tok}")).unwrap(),
    );
    let ws_err = tokio_tungstenite::connect_async(ws_req)
        .await
        .expect_err("缺少 X-Nexus-Client-Version 的 WS 握手必须被 426 拒绝");
    match ws_err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status().as_u16(), 426);
        }
        other => panic!("期望 WS 握手返回 HTTP 426，实际得到: {other:?}"),
    }

    let csrf_origin_policy = http
        .post(format!("{relay_base}/relay/policy"))
        .bearer_auth(&admin_tok)
        .header("Origin", "https://evil.example")
        .json(&json!({ "minClientVersion": "2.0.0" }))
        .send()
        .await
        .unwrap();
    assert_eq!(csrf_origin_policy.status().as_u16(), 403);

    let csrf_sfs_policy = http
        .post(format!("{relay_base}/relay/policy"))
        .bearer_auth(&admin_tok)
        .header("Sec-Fetch-Site", "cross-site")
        .json(&json!({ "minClientVersion": "2.0.0" }))
        .send()
        .await
        .unwrap();
    assert_eq!(csrf_sfs_policy.status().as_u16(), 403);

    let bad_semver_policy = http
        .post(format!("{relay_base}/relay/policy"))
        .bearer_auth(&admin_tok)
        .json(&json!({ "minClientVersion": "not-a-semver" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_semver_policy.status().as_u16(), 400);

    let non_string_policy = http
        .post(format!("{relay_base}/relay/policy"))
        .bearer_auth(&admin_tok)
        .json(&json!({ "minClientVersion": 210 }))
        .send()
        .await
        .unwrap();
    assert_eq!(non_string_policy.status().as_u16(), 400);

    // 4. 管理员在线放宽最低版本至 2.0.0，启动本机 HubServer 登录并建立 WSS 隧道
    let relax = http
        .post(format!("{relay_base}/relay/policy"))
        .bearer_auth(&admin_tok)
        .json(&json!({ "minClientVersion": "2.0.0" }))
        .send()
        .await
        .unwrap();
    assert_eq!(relax.status().as_u16(), 200);

    let (cli_mcp_l, cli_mcp_p, cli_panel_l, cli_panel_p) =
        HubServer::bind_test_port_pair(false).await;
    let cli_cfg = write_local_hub_config(&client_dir, cli_mcp_p, cli_panel_p);
    let mut cli_hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cli_cfg,
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        cli_mcp_l,
        Some(cli_panel_l),
    )
    .await
    .expect("start local hub");
    let panel_url = cli_hub.panel_url().unwrap().to_string();
    let panel_tok = cli_hub.panel_token().to_string();

    let login_res = http
        .post(format!("{panel_url}/api/relay/login"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .json(&json!({
            "serverUrl": relay_base,
            "username": "admin",
            "password": "RootSecret987!"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(login_res.status().as_u16(), 200);

    let connected_status = wait_until_relay_connected(&http, &panel_url, &panel_tok).await;
    assert_eq!(connected_status["relay"]["minClientVersion"], json!("2.0.0"));
    assert_eq!(connected_status["relay"]["updateRequired"], json!(false));

    // 4b. S4 在线隧道回归：低版本客户端触发 426 时，在线客户端的 sessionToken 仍然有效且 WSS 隧道未被踢断
    let outdated_login_while_online = http
        .post(format!("{relay_base}/api/auth/login"))
        .header("X-Nexus-Client-Version", "1.0.0")
        .json(&json!({ "username": "admin", "password": "RootSecret987!" }))
        .send()
        .await
        .unwrap();
    assert_eq!(outdated_login_while_online.status().as_u16(), 426);

    let panel_policy_still_ok = http
        .get(format!("{panel_url}/api/relay/policy"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(
        panel_policy_still_ok.status().as_u16(),
        200,
        "另一端 426 拒绝登录后，当前在线面板持有的 sessionToken 必须继续有效"
    );
    let tunnel_still_forwarding = http
        .get(format!("{relay_base}/.well-known/oauth-protected-resource"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        tunnel_still_forwarding.status().as_u16(),
        200,
        "另一端 426 拒绝登录后，在线客户端隧道绝不能被踢断"
    );
    let status_after_426: Value = http
        .get(format!("{panel_url}/api/status"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status_after_426["relay"]["connected"], json!(true));

    // 5. 管理员在线把最低版本提高到 9.5.0 -> 立即踢断旧客户端，重连收到 426 并停止重试，面板与 /api/update/status 亮出强更新态
    let raise = http
        .post(format!("{panel_url}/api/relay/policy"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .json(&json!({ "minClientVersion": "9.5.0" }))
        .send()
        .await
        .unwrap();
    assert_eq!(raise.status().as_u16(), 200);
    let raise_body: Value = raise.json().await.unwrap();
    assert_eq!(raise_body["kickedCount"], json!(1));
    assert_eq!(raise_body["minClientVersion"], json!("9.5.0"));

    let mut saw_required = false;
    for _ in 0..80 {
        let st: Value = http
            .get(format!("{panel_url}/api/update/status"))
            .header("X-Nexus-Panel-Token", &panel_tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if st["required"] == json!(true) && st["minClientVersion"] == json!("9.5.0") {
            saw_required = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_required,
        "客户端重连被 426 拒绝后，/api/update/status 必须立即标记 required=true 与 minClientVersion=9.5.0"
    );
    let halted_status: Value = http
        .get(format!("{panel_url}/api/status"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(halted_status["relay"]["connected"], json!(false));
    assert_eq!(halted_status["relay"]["updateRequired"], json!(true));

    // 6. M4 回归：管理员经 POST /api/relay/policy 将 minClientVersion 调回 2.0.0，
    //    此前因 426 停机的隧道必须自动重连恢复 connected=true 且 updateRequired=false
    let recover = http
        .post(format!("{panel_url}/api/relay/policy"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .json(&json!({ "minClientVersion": "2.0.0" }))
        .send()
        .await
        .unwrap();
    assert_eq!(recover.status().as_u16(), 200);
    let recover_body: Value = recover.json().await.unwrap();
    assert_eq!(recover_body["minClientVersion"], json!("2.0.0"));

    let recovered_status = wait_until_relay_connected(&http, &panel_url, &panel_tok).await;
    assert_eq!(recovered_status["relay"]["connected"], json!(true));
    assert_eq!(recovered_status["relay"]["updateRequired"], json!(false));
    assert_eq!(recovered_status["relay"]["minClientVersion"], json!("2.0.0"));

    let recovered_update: Value = http
        .get(format!("{panel_url}/api/update/status"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recovered_update["required"], json!(false));
    assert_eq!(recovered_update["minClientVersion"], json!("2.0.0"));

    // 6b. 管理员在线清空 minClientVersion 后，已连隧道应实时收到新策略并清除 minClientVersion
    let clear_policy = http
        .post(format!("{panel_url}/api/relay/policy"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .json(&json!({ "minClientVersion": "" }))
        .send()
        .await
        .unwrap();
    assert_eq!(clear_policy.status().as_u16(), 200);
    let mut cleared_reflected = false;
    for _ in 0..40 {
        let st: Value = http
            .get(format!("{panel_url}/api/status"))
            .header("X-Nexus-Panel-Token", &panel_tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if st["relay"]["connected"] == json!(true)
            && st["relay"]["updateRequired"] == json!(false)
            && st["relay"]["minClientVersion"].is_null()
        {
            cleared_reflected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        cleared_reflected,
        "清空 minClientVersion 后在线隧道应实时同步 minClientVersion=null 且保持在线"
    );

    // 7. 本机 /api/relay/logout 跨站 Origin 必须被 403 拦截
    let csrf_logout = http
        .post(format!("{panel_url}/api/relay/logout"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .header("Origin", "https://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(csrf_logout.status().as_u16(), 403);

    cli_hub.shutdown(true).await;
    relay_handle.stop().await;
    let _ = std::fs::remove_dir_all(&relay_dir);
    let _ = std::fs::remove_dir_all(&client_dir);
}

#[tokio::test]
async fn pure_relay_pair_code_uses_local_lan_or_loopback_hub_url() {
    let relay_dir = unique_temp_dir("nexus-relay-l1-srv");
    let client_dir = unique_temp_dir("nexus-relay-l1-cli");

    let relay_port = free_local_port();
    let relay_base = format!("http://127.0.0.1:{relay_port}");
    let cloud_domain = "https://relay.example.invalid";
    let relay_handle = start_relay_server(RelayStartOptions {
        data_dir: relay_dir.clone(),
        port: relay_port,
        public_url: Some(cloud_domain.to_string()),
        trusted_proxies: Vec::new(),
        admin_username: Some("admin".to_string()),
        admin_password: Some("RootSecret987!".to_string()),
        log_level: LogLevel::Warn,
        min_client_version: None,
    })
    .await
    .expect("start relay server with cloud domain");

    let (cli_mcp_l, cli_mcp_p, cli_panel_l, cli_panel_p) =
        HubServer::bind_test_port_pair(false).await;
    let cli_cfg = write_local_hub_config(&client_dir, cli_mcp_p, cli_panel_p);
    let mut cli_hub = HubServer::start_with_listeners(
        HubStartOptions {
            config_path: cli_cfg,
            enable_panel: true,
            open_panel: false,
            enable_lan_discovery: false,
        },
        cli_mcp_l,
        Some(cli_panel_l),
    )
    .await
    .expect("start local hub");
    let panel_url = cli_hub.panel_url().unwrap().to_string();
    let panel_tok = cli_hub.panel_token().to_string();

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let login_res = http
        .post(format!("{panel_url}/api/relay/login"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .json(&json!({
            "serverUrl": relay_base,
            "username": "admin",
            "password": "RootSecret987!"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(login_res.status().as_u16(), 200);

    let status = wait_until_relay_connected(&http, &panel_url, &panel_tok).await;
    assert_eq!(status["tunnel"]["mode"], json!("relay"));
    assert_eq!(status["tunnel"]["publicUrl"], json!(cloud_domain));

    let expected_local_hub = detect_lan_ipv4_urls(cli_mcp_p)
        .into_iter()
        .next()
        .unwrap_or_else(|| format!("http://127.0.0.1:{cli_mcp_p}"));

    // L1 回归：云端纯中继模式下未显式传 hubUrl 时，pair-code 与 GET /api/nodes 必须返回本机局域网/回环地址而非云端中继域名
    let pair_resp = http
        .post(format!("{panel_url}/api/nodes/pair-code"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .json(&json!({ "label": "Office-PC" }))
        .send()
        .await
        .unwrap();
    assert_eq!(pair_resp.status().as_u16(), 200);
    let pair_json: Value = pair_resp.json().await.unwrap();
    let pair_hub_url = pair_json["hubUrl"].as_str().expect("pair hubUrl");
    assert_eq!(pair_hub_url, expected_local_hub);
    assert!(
        !pair_hub_url.contains("relay.example.invalid"),
        "云端纯中继模式下配对地址绝不能返回云端中继域名: {pair_hub_url}"
    );
    let parsed_hub = url::Url::parse(pair_hub_url).expect("parse pair hubUrl");
    assert_eq!(parsed_hub.scheme(), "http");
    assert_eq!(parsed_hub.port(), Some(cli_mcp_p));
    assert!(
        parsed_hub
            .host_str()
            .and_then(|h| h.parse::<std::net::Ipv4Addr>().ok())
            .is_some(),
        "配对 hubUrl 主机应为局域网或回环 IPv4 地址: {pair_hub_url}"
    );

    let nodes_snap: Value = http
        .get(format!("{panel_url}/api/nodes"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(nodes_snap["hubUrl"], json!(expected_local_hub));

    // 安全加固回归：显式传入含引号/命令注入特征的 hubUrl 必须被 400 拦截
    let bad_hub_pair = http
        .post(format!("{panel_url}/api/nodes/pair-code"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .json(&json!({ "hubUrl": "http://127.0.0.1:8787\"; whoami #" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_hub_pair.status().as_u16(), 400);

    cli_hub.shutdown(true).await;
    relay_handle.stop().await;
    let _ = std::fs::remove_dir_all(&relay_dir);
    let _ = std::fs::remove_dir_all(&client_dir);
}

#[test]
fn d1_c2_and_d1_h2_relay_path_whitelist_and_tenant_response_header_isolation() {
    use axum::http::{HeaderMap, header};
    use crate::relay::is_relay_forwardable_path;
    use crate::relay::server::apply_sanitized_relay_res_headers;

    // 1. D1-C2 路径白名单：拒绝遍历、编码点段、多余 well-known 后缀与控制字符
    for blocked in [
        "/.well-known/oauth-protected-resource/../../api/status",
        "/.well-known/oauth-protected-resource/%2e%2e/%2e%2e/api/status",
        "/.well-known/oauth-protected-resource/extra",
        "/.well-known/oauth-authorization-server/mcp",
        "/.well-known/openid-configuration/sub",
        "/media/..",
        "/media/%2e%2e",
        "/media/abc/def",
        "/mcp/.",
        "/mcp/./",
        "//mcp",
        "/mcp\\..\\api",
        "/mcp?foo=bar",
        "/mcp#frag",
    ] {
        assert!(
            !is_relay_forwardable_path(blocked),
            "中继路径白名单必须拒绝: {blocked}"
        );
    }

    // 2. D1-H2 服务端响应头白名单与租户隔离（Cookie Path 覆写 + Domain 剥离 + 严禁脚本 CSP）
    let raw_headers = vec![
        ("content-type".to_string(), "text/html; charset=utf-8".to_string()),
        ("service-worker-allowed".to_string(), "/".to_string()),
        ("access-control-allow-origin".to_string(), "*".to_string()),
        ("access-control-allow-credentials".to_string(), "true".to_string()),
        ("content-length".to_string(), "9999".to_string()),
        ("transfer-encoding".to_string(), "chunked".to_string()),
        ("connection".to_string(), "keep-alive, x-dynamic-hop".to_string()),
        ("x-dynamic-hop".to_string(), "must-strip".to_string()),
        ("x-frame-options".to_string(), "ALLOWALL".to_string()),
        (
            "content-security-policy".to_string(),
            "default-src * 'unsafe-inline' 'unsafe-eval'".to_string(),
        ),
        (
            "set-cookie".to_string(),
            "evil_session=hijack; Path=/; Domain=relay.example.com".to_string(),
        ),
        (
            "set-cookie".to_string(),
            "nexus_oauth_consent=nxk_secret123; Path=/; Domain=.relay.example.com; Max-Age=300; Secure".to_string(),
        ),
        ("location".to_string(), "javascript:alert(1)".to_string()),
        ("referrer-policy".to_string(), "same-origin".to_string()),
        ("mcp-session-id".to_string(), "sid-tenant-1".to_string()),
    ];

    let mut out = HeaderMap::new();
    apply_sanitized_relay_res_headers(&mut out, &raw_headers, "alice");

    assert!(out.get("service-worker-allowed").is_none());
    assert!(out.get("access-control-allow-origin").is_none());
    assert!(out.get("access-control-allow-credentials").is_none());
    assert!(out.get(header::CONTENT_LENGTH).is_none());
    assert!(out.get(header::TRANSFER_ENCODING).is_none());
    assert!(out.get(header::CONNECTION).is_none());
    assert!(out.get("x-dynamic-hop").is_none());
    assert!(out.get(header::LOCATION).is_none());

    assert_eq!(
        out.get(header::X_CONTENT_TYPE_OPTIONS).and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        out.get(header::X_FRAME_OPTIONS).and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    let csp = out
        .get(header::CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .expect("tenant response must enforce strict CSP");
    assert!(csp.contains("default-src 'none'"));
    assert!(csp.contains("frame-ancestors 'none'"));
    assert!(!csp.contains("unsafe-eval"));

    assert_eq!(
        out.get("mcp-session-id").and_then(|v| v.to_str().ok()),
        Some("sid-tenant-1")
    );
    assert_eq!(
        out.get(header::REFERRER_POLICY).and_then(|v| v.to_str().ok()),
        Some("same-origin")
    );

    let cookies: Vec<&str> = out
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    assert_eq!(cookies.len(), 1, "租户仅允许下发 nexus_oauth_consent Cookie");
    assert!(cookies[0].starts_with("nexus_oauth_consent=nxk_secret123;"));
    assert!(cookies[0].contains("HttpOnly"));
    assert!(cookies[0].contains("Path=/t/alice/oauth/authorize"));
    assert!(cookies[0].contains("Max-Age=300"));
    assert!(cookies[0].contains("Secure"));
    assert!(!cookies[0].contains("Domain="));
    assert!(!cookies[0].contains("Path=/;"));
}

#[tokio::test]
async fn d1_c2_relay_blocks_encoded_traversal_and_never_downgrades_to_loopback() {
    let relay_dir = unique_temp_dir("nexus-relay-d1c2-srv");
    let client_dir = unique_temp_dir("nexus-relay-d1c2-cli");

    let relay_port = free_local_port();
    let relay_base = format!("http://127.0.0.1:{relay_port}");
    let relay_handle = start_relay_server(RelayStartOptions {
        data_dir: relay_dir.clone(),
        port: relay_port,
        public_url: Some(relay_base.clone()),
        trusted_proxies: Vec::new(),
        admin_username: Some("admin".to_string()),
        admin_password: Some("RootSecret987!".to_string()),
        log_level: LogLevel::Warn,
        min_client_version: None,
    })
    .await
    .expect("start relay server");

    // 桌面端开启严格 google 入口门禁，校验经云端中继到达的流量绝不降级为本机回环直连
    let (mcp_l, mcp_p, panel_l, panel_p) = HubServer::bind_test_port_pair(false).await;
    let cfg_path = client_dir.join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "root": client_dir.to_string_lossy().replace('\\', "/"),
            "port": mcp_p,
            "panelPort": panel_p,
            "token": "local_relay_d1c2_google_token_123456",
            "ingressMode": "google",
            "lanDiscovery": false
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
        mcp_l,
        Some(panel_l),
    )
    .await
    .expect("start local hub");
    let panel_url = hub.panel_url().unwrap().to_string();
    let panel_tok = hub.panel_token().to_string();

    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    let login_res = http
        .post(format!("{panel_url}/api/relay/login"))
        .header("X-Nexus-Panel-Token", &panel_tok)
        .json(&json!({
            "serverUrl": relay_base,
            "username": "admin",
            "password": "RootSecret987!"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(login_res.status().as_u16(), 200);
    let _ = wait_until_relay_connected(&http, &panel_url, &panel_tok).await;

    // 1. 路径归一化穿透与编码点段全部在边缘返回 404
    for bad in [
        "/.well-known/oauth-protected-resource/extra",
        "/.well-known/oauth-protected-resource/%2e%2e/%2e%2e/api/status",
        "/media/%2e%2e",
    ] {
        let r = http.get(format!("{relay_base}{bad}")).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 404, "路径 {bad} 必须被拒");
    }

    // 2. 即使请求在纯中继侧来自回环（is_public=false, client_ip=127.0.0.1），
    //    桌面端转发必须无条件注入公网代理头与不可路由占位 IP，严守 google 门禁与配对锁（返回 404，绝不放行 200）
    let non_google_prm = http
        .get(format!("{relay_base}/.well-known/oauth-protected-resource"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        non_google_prm.status().as_u16(),
        404,
        "经云端中继到达桌面端的流量绝不能降级为本机回环直连绕过 google 入口门禁"
    );

    let locked_auth = http
        .get(format!(
            "{relay_base}/oauth/authorize?client_id=test&redirect_uri=https://gemini.google.com/cb"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(
        locked_auth.status().as_u16(),
        404,
        "配对锁开启时经云端中继访问 /oauth/authorize 必须返回隐身 404"
    );

    hub.shutdown(true).await;
    relay_handle.stop().await;
    let _ = std::fs::remove_dir_all(&relay_dir);
    let _ = std::fs::remove_dir_all(&client_dir);
}
