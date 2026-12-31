    use std::collections::HashMap;
use std::fs;
use axum::http::{HeaderMap, HeaderValue, header};
use serde_json::json;
use crate::oauth::{AuthorizedClientSummary, OAuthProvider, authenticate_client, now_ms, sha256_hex};
use crate::oauth::types_store::OAuthStore;

#[test]
fn oauth_store_schema_matches_legacy_node_format() {
    let dir = std::env::temp_dir().join(format!("nexus-oauth-compat-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let store_path = dir.join("oauth-store.json");

    let raw_tok = "nexus_at_legacy_token_123";
    let tok_hash = sha256_hex(raw_tok);
    let future_exp = now_ms() + 3_600_000;
    let legacy_json = json!({
        "clients": {
            "nexus_client_1": {
                "client_id": "nexus_client_1",
                "token_endpoint_auth_method": "none",
                "redirect_uris": ["https://gemini.google.com/callback"],
                "client_name": "Gemini",
                "created_at": 1700000000000u64
            }
        },
        "accessTokens": {
            (tok_hash): {
                "client_id": "nexus_client_1",
                "exp": future_exp
            }
        },
        "refreshTokens": {}
    });
    fs::write(&store_path, serde_json::to_string(&legacy_json).unwrap()).unwrap();

    let provider = OAuthProvider::new(store_path);
    assert!(provider.validate_access_token("local_secret", raw_tok));
    assert_eq!(provider.pairing_status().authorized_clients, 1);
    assert!(provider.pairing_status().locked);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn basic_auth_multibyte_utf8_never_panics_and_requires_colon() {
    let store = OAuthStore::default();
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_str("中文令牌测试").unwrap_or_else(|_| HeaderValue::from_static("Basic e30=")),
    );
    assert!(authenticate_client(&store, &headers, &json!({})).is_none());

    // Malformed UTF-8 boundary test via valid HeaderValue with no colon in base64 ("abc" -> "YWJj")
    let mut bad_basic = HeaderMap::new();
    bad_basic.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic YWJj"));
    assert!(authenticate_client(&store, &bad_basic, &json!({})).is_none());
}

#[test]
fn oauth_client_usage_states_and_prune_classify_all_cases() {
    let dir = std::env::temp_dir().join(format!(
        "nexus-oauth-states-{}-{}",
        std::process::id(),
        now_ms()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let store_path = dir.join("oauth-store.json");

    let now = now_ms();
    let store_json = json!({
        "clients": {
            "c_active": {
                "client_id": "c_active",
                "token_endpoint_auth_method": "none",
                "redirect_uris": ["https://gemini.google.com/cb"],
                "client_name": "Google",
                "created_at": now - 3_600_000,
                "authorized_at": now - 3_500_000,
                "last_used_at": now - 30_000
            },
            "c_idle": {
                "client_id": "c_idle",
                "token_endpoint_auth_method": "none",
                "redirect_uris": ["https://claude.ai/cb"],
                "client_name": "Claude",
                "created_at": now - 86_400_000,
                "authorized_at": now - 86_300_000,
                "last_used_at": now - 7_200_000
            },
            "c_never": {
                "client_id": "c_never",
                "token_endpoint_auth_method": "none",
                "redirect_uris": ["https://chatgpt.com/cb"],
                "client_name": "ChatGPT",
                "created_at": now - 1_800_000,
                "authorized_at": now - 1_790_000
            },
            "c_failed_timeout": {
                "client_id": "c_failed_timeout",
                "token_endpoint_auth_method": "none",
                "redirect_uris": ["https://gemini.google.com/cb"],
                "client_name": "Google",
                "created_at": now - 900_000
            },
            "c_failed_pkce": {
                "client_id": "c_failed_pkce",
                "token_endpoint_auth_method": "none",
                "redirect_uris": ["https://gemini.google.com/cb"],
                "client_name": "Google",
                "created_at": now - 60_000,
                "last_error": "PKCE 校验失败",
                "last_error_at": now - 50_000
            },
            "c_expired": {
                "client_id": "c_expired",
                "token_endpoint_auth_method": "none",
                "redirect_uris": ["https://claude.ai/cb"],
                "client_name": "Claude",
                "created_at": now - 172_800_000,
                "authorized_at": now - 172_700_000,
                "last_used_at": now - 86_400_000
            }
        },
        "accessTokens": {
            (sha256_hex("tok_active")): { "client_id": "c_active", "exp": now + 3_600_000 }
        },
        "refreshTokens": {
            (sha256_hex("rt_idle")): { "client_id": "c_idle", "exp": now + 86_400_000 },
            (sha256_hex("rt_never")): { "client_id": "c_never", "exp": now + 86_400_000 }
        }
    });
    fs::write(&store_path, serde_json::to_string(&store_json).unwrap()).unwrap();

    let provider = OAuthProvider::new(store_path);
    let list = provider.list_authorized_clients();
    let by_id: HashMap<&str, &AuthorizedClientSummary> =
        list.iter().map(|c| (c.client_id.as_str(), c)).collect();

    assert_eq!(by_id["c_active"].usage_state, "in_use");
    assert_eq!(by_id["c_idle"].usage_state, "idle");
    assert_eq!(by_id["c_never"].usage_state, "never_used");
    assert_eq!(by_id["c_failed_timeout"].usage_state, "failed");
    assert_eq!(by_id["c_failed_pkce"].usage_state, "failed");
    assert_eq!(by_id["c_failed_pkce"].state_detail, "PKCE 校验失败");
    assert_eq!(by_id["c_expired"].usage_state, "expired");

    // 一键清理仅清理 failed 与 expired，保留 in_use / idle / never_used
    let pruned = provider.prune_inactive_clients();
    assert_eq!(pruned, 3);
    let remaining: Vec<String> = provider
        .list_authorized_clients()
        .into_iter()
        .map(|c| c.client_id)
        .collect();
    assert_eq!(remaining, vec!["c_active", "c_idle", "c_never"]);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn lock_pairing_locks_gate_even_with_zero_authorized_clients() {
    let dir = std::env::temp_dir().join(format!(
        "nexus-oauth-lock-test-{}-{}",
        std::process::id(),
        now_ms()
    ));
    fs::create_dir_all(&dir).unwrap();
    let provider = OAuthProvider::new(dir.join("oauth-store.json"));

    // 初始 0 客户端时默认也应锁定，防止未开启配对前被陌生人访问授权页
    assert!(provider.pairing_status().locked);
    assert!(provider.pairing_status().pairing_code.is_none());
    assert!(!provider.is_pairing_open());

    // 显式调用 lock_pairing 后保持锁定态
    let locked = provider.lock_pairing();
    assert!(locked.locked, "显式调用 lock_pairing 后应立即进入 locked=true");
    assert!(!provider.is_pairing_open(), "锁定后 is_pairing_open 应返回 false");

    // 开启临时窗口后应生成 6 位一次性配对验证码，手动锁定后立即清除
    let opened = provider.open_pairing_window(Some(60_000));
    assert!(!opened.locked);
    assert!(opened.open_until.is_some());
    let pin = opened
        .pairing_code
        .as_deref()
        .expect("开启配对窗口应生成 6 位数字验证码");
    assert_eq!(pin.len(), 6);
    assert!(pin.chars().all(|c| c.is_ascii_digit()));
    assert!(provider.is_pairing_open());

    let relocked = provider.lock_pairing();
    assert!(relocked.locked);
    assert!(relocked.open_until.is_none());
    assert!(relocked.pairing_code.is_none());
    assert!(!provider.is_pairing_open());

    // 重启重载后锁定态必须持久化保留，不静默回退为开放
    let reloaded = OAuthProvider::new(dir.join("oauth-store.json"));
    assert!(reloaded.pairing_status().locked, "重启后应保持锁定态");
    assert!(!reloaded.is_pairing_open());

    // 吊销全部后仍保持锁定态，不得反转为开放
    let _ = reloaded.open_pairing_window(Some(60_000));
    let _ = reloaded.revoke_all();
    assert!(reloaded.pairing_status().locked, "revoke_all 后应保持锁定态");
    assert!(!reloaded.is_pairing_open());

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn refresh_token_grace_survives_75s_multi_worker_skew_and_hotswap_reload_until_revoked_or_expired() {
    use axum::body::to_bytes;
    use axum::http::{Method, StatusCode};
    use crate::config::LogLevel;
    use crate::ingress::{GoogleCidrMatcher, IngressGuard};
    use crate::log_store::LogStore;

    let dir = std::env::temp_dir().join(format!(
        "nexus-oauth-grace-test-{}-{}",
        std::process::id(),
        now_ms()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let store_path = dir.join("oauth-store.json");

    let now = now_ms();
    let initial_rt = "nexus_rt_initial_worker_snapshot_token";
    let seed = json!({
        "clients": {
            "c_gemini": {
                "client_id": "c_gemini",
                "token_endpoint_auth_method": "none",
                "redirect_uris": ["https://gemini.google.com/callback"],
                "client_name": "Gemini",
                "created_at": now - 3_600_000,
                "authorized_at": now - 3_500_000
            },
            "c_other": {
                "client_id": "c_other",
                "token_endpoint_auth_method": "none",
                "redirect_uris": ["https://chatgpt.com/callback"],
                "client_name": "Other",
                "created_at": now - 3_600_000,
                "authorized_at": now - 3_500_000
            }
        },
        "accessTokens": {},
        "refreshTokens": {
            (sha256_hex(initial_rt)): {
                "client_id": "c_gemini",
                "exp": now + 86_400_000
            }
        }
    });
    fs::write(&store_path, serde_json::to_string(&seed).unwrap()).unwrap();

    let cidr = GoogleCidrMatcher::new(dir.join("google-cidr.json"), None);
    let ingress = IngressGuard::new(cidr);
    let logs = LogStore::new(LogLevel::Info, None, vec![]);

    let post_refresh = |provider: &OAuthProvider, cid: &str, rt: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        let body = serde_json::to_vec(&json!({
            "grant_type": "refresh_token",
            "client_id": cid,
            "refresh_token": rt,
        }))
        .unwrap();
        provider.handle_request(
            &Method::POST,
            "/oauth/token",
            None,
            &headers,
            &body,
            "127.0.0.1",
            "local_mcp_secret",
            "https://nexus.example.test",
            &ingress,
            &logs,
        )
    };

    let provider1 = OAuthProvider::new(store_path.clone());

    // 1. 节点 A 首次刷新轮换旧 refresh_token -> 200 OK
    let resp_a = post_refresh(&provider1, "c_gemini", initial_rt);
    assert_eq!(resp_a.status(), StatusCode::OK);
    let json_a: serde_json::Value =
        serde_json::from_slice(&to_bytes(resp_a.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let at_a = json_a["access_token"].as_str().unwrap().to_string();
    let rt_a = json_a["refresh_token"].as_str().unwrap().to_string();
    assert!(provider1.validate_access_token("local_mcp_secret", &at_a));

    // 同进程内节点 B 重放旧 refresh_token -> 复用内存缓存的同一对令牌
    let resp_b_mem = post_refresh(&provider1, "c_gemini", initial_rt);
    assert_eq!(resp_b_mem.status(), StatusCode::OK);
    let json_b_mem: serde_json::Value =
        serde_json::from_slice(&to_bytes(resp_b_mem.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(json_b_mem["access_token"].as_str().unwrap(), at_a);
    assert_eq!(json_b_mem["refresh_token"].as_str().unwrap(), rt_a);

    // 2. 磁盘 oauth-store.json 严禁落盘任何明文令牌，且宽限窗口须覆盖 >= 10 分钟（远大于 71.1s 跨节点偏斜）
    let disk_raw = fs::read_to_string(&store_path).unwrap();
    assert!(!disk_raw.contains(initial_rt), "严禁落盘旧明文 refresh_token");
    assert!(!disk_raw.contains(&at_a), "严禁落盘新明文 access_token");
    assert!(!disk_raw.contains(&rt_a), "严禁落盘新明文 refresh_token");

    // 3. 模拟经过 75 秒后且发生进程热切换重载：全部时间戳整体回拨 75_000 ms（原 30s 宽限期与纯内存宽限表在此处必红）
    let mut disk_val: serde_json::Value = serde_json::from_str(&disk_raw).unwrap();
    let grace_map = disk_val
        .get_mut("refreshGrace")
        .and_then(|v| v.as_object_mut())
        .expect("oauth-store.json 须持久化哈希化 refreshGrace 宽限表");
    for entry in grace_map.values_mut() {
        let exp = entry["exp"].as_u64().unwrap();
        assert!(
            exp >= now + 595_000,
            "持久化宽限期应覆盖 10 分钟窗口，实际 exp={exp}, now={now}"
        );
        entry["exp"] = json!(exp.saturating_sub(75_000));
    }
    fs::write(&store_path, serde_json::to_string(&disk_val).unwrap()).unwrap();

    let provider2 = OAuthProvider::new(store_path.clone());

    // 跨客户端冒用旧 refresh_token 必须拒绝
    let resp_wrong_client = post_refresh(&provider2, "c_other", initial_rt);
    assert_eq!(resp_wrong_client.status(), StatusCode::BAD_REQUEST);

    // 75s 后节点 B 在热切换后的新实例重放旧 refresh_token -> 200 OK，且不破坏节点 A 已持有的令牌
    let resp_b_reloaded = post_refresh(&provider2, "c_gemini", initial_rt);
    assert_eq!(
        resp_b_reloaded.status(),
        StatusCode::OK,
        "75s 跨节点刷新 + 热切换重载后旧 refresh_token 仍应在宽限期内放行"
    );
    let json_b_reloaded: serde_json::Value =
        serde_json::from_slice(&to_bytes(resp_b_reloaded.into_body(), 64 * 1024).await.unwrap())
            .unwrap();
    let at_b = json_b_reloaded["access_token"].as_str().unwrap().to_string();
    let rt_b = json_b_reloaded["refresh_token"].as_str().unwrap().to_string();
    assert!(provider2.validate_access_token("local_mcp_secret", &at_a), "节点 A 的 access_token 仍须有效");
    assert!(provider2.validate_access_token("local_mcp_secret", &at_b), "节点 B 新领的 access_token 须有效");

    // 新实例内节点 C 再次重放 -> 复用刚补建的内存缓存，不再重复签发第 3 对令牌
    let resp_c_reloaded = post_refresh(&provider2, "c_gemini", initial_rt);
    assert_eq!(resp_c_reloaded.status(), StatusCode::OK);
    let json_c_reloaded: serde_json::Value =
        serde_json::from_slice(&to_bytes(resp_c_reloaded.into_body(), 64 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(json_c_reloaded["access_token"].as_str().unwrap(), at_b);
    assert_eq!(json_c_reloaded["refresh_token"].as_str().unwrap(), rt_b);

    // 4. 模拟超出 10 分钟宽限上限（回拨 601_000 ms）-> 必须按 invalid_grant 拒绝
    let mut disk_expired: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
    if let Some(grace_map) = disk_expired
        .get_mut("refreshGrace")
        .and_then(|v| v.as_object_mut())
    {
        for entry in grace_map.values_mut() {
            let exp = entry["exp"].as_u64().unwrap();
            entry["exp"] = json!(exp.saturating_sub(601_000));
        }
    }
    fs::write(&store_path, serde_json::to_string(&disk_expired).unwrap()).unwrap();
    let provider_exp = OAuthProvider::new(store_path.clone());
    assert_eq!(
        post_refresh(&provider_exp, "c_gemini", initial_rt).status(),
        StatusCode::BAD_REQUEST,
        "超过 10 分钟宽限窗口后必须拒绝旧 refresh_token"
    );

    // 5. 吊销客户端后（含重载后），即使尚在宽限期内也必须立即失效，且磁盘 refreshGrace 同步清净
    let resp_rot2 = post_refresh(&provider2, "c_gemini", &rt_b);
    assert_eq!(resp_rot2.status(), StatusCode::OK);
    assert!(provider2.revoke_client("c_gemini"));
    let disk_after_revoke: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
    assert!(
        disk_after_revoke.get("refreshGrace").is_none(),
        "吊销客户端后磁盘不应残留该客户端的 refreshGrace 条目"
    );
    assert_eq!(
        post_refresh(&provider2, "c_gemini", &rt_b).status(),
        StatusCode::UNAUTHORIZED
    );
    let provider3 = OAuthProvider::new(store_path);
    assert_eq!(
        post_refresh(&provider3, "c_gemini", &rt_b).status(),
        StatusCode::UNAUTHORIZED
    );

    let _ = fs::remove_dir_all(&dir);
}

fn extract_form_nonce(html: &str) -> Option<String> {
    let marker = "name=\"consent_nonce\" value=\"";
    let start = html.find(marker)? + marker.len();
    let end = html[start..].find('"')? + start;
    Some(html[start..end].to_string())
}

fn extract_set_cookie_pair(resp: &axum::response::Response) -> Option<(String, String)> {
    resp.headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|raw| {
            let pair = raw.split(';').next()?.trim();
            pair.starts_with("nexus_oauth_consent=")
                .then(|| (pair.to_string(), raw.to_string()))
        })
}

fn encode_form_pairs(pairs: &[(&str, &str)]) -> Vec<u8> {
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        ser.append_pair(k, v);
    }
    ser.finish().into_bytes()
}

#[tokio::test]
async fn d1_c1_pairing_lock_window_expiry_and_deny_csrf_never_bypassed() {
    use axum::body::to_bytes;
    use axum::http::{Method, StatusCode};
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    use crate::config::LogLevel;
    use crate::ingress::{GoogleCidrMatcher, IngressGuard};
    use crate::log_store::LogStore;

    let dir = std::env::temp_dir().join(format!(
        "nexus-oauth-d1c1-{}-{}",
        std::process::id(),
        now_ms()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let provider = OAuthProvider::new(dir.join("oauth-store.json"));
    let cidr = GoogleCidrMatcher::new(dir.join("google-cidr.json"), Some("off".into()));
    let ingress = IngressGuard::new(cidr);
    let logs = LogStore::new(LogLevel::Warn, None, vec![]);
    let base = "https://hub.example.test/t/alice";
    let secret = "mcp_approval_secret_d1c1_123456";

    // 注册测试客户端
    let mut reg_hdrs = HeaderMap::new();
    reg_hdrs.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    let reg_body = serde_json::to_vec(&json!({
        "client_name": "D1-C1 Client",
        "redirect_uris": ["https://gemini.google.com/callback"],
        "token_endpoint_auth_method": "none"
    }))
    .unwrap();
    let reg_resp = provider.handle_request(
        &Method::POST,
        "/oauth/register",
        None,
        &reg_hdrs,
        &reg_body,
        "198.51.100.1",
        secret,
        base,
        &ingress,
        &logs,
    );
    assert_eq!(reg_resp.status(), StatusCode::CREATED);
    let reg_json: serde_json::Value =
        serde_json::from_slice(&to_bytes(reg_resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let client_id = reg_json["client_id"].as_str().unwrap().to_string();

    let verifier = "d1_c1_pkce_verifier_0123456789abcdefghijklmnopqrstuvwxyz";
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(verifier.as_bytes()));
    let qs = String::from_utf8(encode_form_pairs(&[
        ("response_type", "code"),
        ("client_id", &client_id),
        ("redirect_uri", "https://gemini.google.com/callback"),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
        ("state", "st_d1c1"),
    ]))
    .unwrap();

    // 1. 配对锁锁定态下 GET /oauth/authorize 必须返回 403 且不签发 Cookie
    let locked_get = provider.handle_authorize_get_for_ip(Some(&qs), "198.51.100.1", base);
    assert_eq!(locked_get.status(), StatusCode::FORBIDDEN);
    assert!(extract_set_cookie_pair(&locked_get).is_none());

    // 2. 配对锁锁定态下 POST /oauth/authorize（无 approval_token）绝不放行（不可退化为 expected_pin == None => true）
    let mut form_hdrs = HeaderMap::new();
    form_hdrs.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-www-form-urlencoded"),
    );
    let locked_post = provider.handle_request(
        &Method::POST,
        "/oauth/authorize",
        None,
        &form_hdrs,
        &encode_form_pairs(&[
            ("response_type", "code"),
            ("client_id", &client_id),
            ("redirect_uri", "https://gemini.google.com/callback"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", "st_d1c1"),
            ("action", "approve"),
        ]),
        "198.51.100.1",
        secret,
        base,
        &ingress,
        &logs,
    );
    assert_eq!(locked_post.status(), StatusCode::UNAUTHORIZED);

    // 3. 开窗 GET 拿到 nonce 与限定路径 Cookie -> lock_pairing 清空 consent_nonces -> 旧 nonce 提交被拒
    let opened = provider.open_pairing_window(Some(60_000));
    let pin = opened.pairing_code.expect("open window generates 6-digit PIN");
    let get_ok = provider.handle_authorize_get_for_ip(Some(&qs), "198.51.100.1", base);
    assert_eq!(get_ok.status(), StatusCode::OK);
    let (cookie_pair, full_cookie) =
        extract_set_cookie_pair(&get_ok).expect("consent cookie issued");
    assert!(
        full_cookie.contains("Path=/t/alice/oauth/authorize"),
        "授权 Cookie 必须收窄至租户授权路径: {full_cookie}"
    );
    assert!(full_cookie.contains("Secure"));
    let html = String::from_utf8(to_bytes(get_ok.into_body(), 64 * 1024).await.unwrap().to_vec())
        .unwrap();
    let nonce = extract_form_nonce(&html).expect("consent_nonce present");

    let _ = provider.lock_pairing();
    assert!(
        provider.inner.lock().unwrap().consent_nonces.is_empty(),
        "lock_pairing 必须清空全部 consent_nonces"
    );

    let mut post_hdrs = form_hdrs.clone();
    post_hdrs.insert(header::COOKIE, HeaderValue::from_str(&cookie_pair).unwrap());
    post_hdrs.insert(
        header::ORIGIN,
        HeaderValue::from_static("https://hub.example.test"),
    );
    post_hdrs.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
    let after_lock_post = provider.handle_request(
        &Method::POST,
        "/oauth/authorize",
        None,
        &post_hdrs,
        &encode_form_pairs(&[
            ("response_type", "code"),
            ("client_id", &client_id),
            ("redirect_uri", "https://gemini.google.com/callback"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", "st_d1c1"),
            ("consent_nonce", &nonce),
            ("pairing_code", &pin),
            ("action", "approve"),
        ]),
        "198.51.100.1",
        secret,
        base,
        &ingress,
        &logs,
    );
    assert_eq!(after_lock_post.status(), StatusCode::UNAUTHORIZED);

    // 4. 窗口自然过期：expire_window_locked 必须清空 consent_nonces 且拒绝旧 nonce（绝不 None => true）
    let opened2 = provider.open_pairing_window(Some(60_000));
    let pin2 = opened2.pairing_code.expect("pin2");
    let get2 = provider.handle_authorize_get_for_ip(Some(&qs), "198.51.100.2", base);
    assert_eq!(get2.status(), StatusCode::OK);
    let (cookie_pair2, _) = extract_set_cookie_pair(&get2).unwrap();
    let html2 = String::from_utf8(to_bytes(get2.into_body(), 64 * 1024).await.unwrap().to_vec())
        .unwrap();
    let nonce2 = extract_form_nonce(&html2).unwrap();

    {
        let mut st = provider.inner.lock().unwrap();
        st.pairing_open_until = Some(now_ms().saturating_sub(1));
    }

    let mut post_hdrs2 = form_hdrs.clone();
    post_hdrs2.insert(header::COOKIE, HeaderValue::from_str(&cookie_pair2).unwrap());
    post_hdrs2.insert(
        header::ORIGIN,
        HeaderValue::from_static("https://hub.example.test"),
    );
    post_hdrs2.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
    let expired_post = provider.handle_request(
        &Method::POST,
        "/oauth/authorize",
        None,
        &post_hdrs2,
        &encode_form_pairs(&[
            ("response_type", "code"),
            ("client_id", &client_id),
            ("redirect_uri", "https://gemini.google.com/callback"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", "st_d1c1"),
            ("consent_nonce", &nonce2),
            ("pairing_code", &pin2),
            ("action", "approve"),
        ]),
        "198.51.100.2",
        secret,
        base,
        &ingress,
        &logs,
    );
    assert_eq!(expired_post.status(), StatusCode::UNAUTHORIZED);
    assert!(
        provider.inner.lock().unwrap().consent_nonces.is_empty(),
        "窗口过期后应清空 consent_nonces"
    );

    // 5. 跨站 action=deny POST 必须被 CSRF 拦截返回 403
    let _ = provider.open_pairing_window(Some(60_000));
    let mut csrf_deny_hdrs = form_hdrs;
    csrf_deny_hdrs.insert(
        header::ORIGIN,
        HeaderValue::from_static("https://evil.example"),
    );
    csrf_deny_hdrs.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
    let csrf_deny = provider.handle_request(
        &Method::POST,
        "/oauth/authorize",
        None,
        &csrf_deny_hdrs,
        &encode_form_pairs(&[
            ("response_type", "code"),
            ("client_id", &client_id),
            ("redirect_uri", "https://gemini.google.com/callback"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", "st_d1c1"),
            ("action", "deny"),
        ]),
        "198.51.100.3",
        secret,
        base,
        &ingress,
        &logs,
    );
    assert_eq!(csrf_deny.status(), StatusCode::FORBIDDEN);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn d1_c1_active_pin_global_failure_lockout_blocks_multi_ip_bruteforce() {
    use axum::body::to_bytes;
    use axum::http::{Method, StatusCode};
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    use crate::config::LogLevel;
    use crate::ingress::{GoogleCidrMatcher, IngressGuard};
    use crate::log_store::LogStore;

    let dir = std::env::temp_dir().join(format!(
        "nexus-oauth-pin-lockout-{}-{}",
        std::process::id(),
        now_ms()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let provider = OAuthProvider::new(dir.join("oauth-store.json"));
    let cidr = GoogleCidrMatcher::new(dir.join("google-cidr.json"), Some("off".into()));
    let ingress = IngressGuard::new(cidr);
    let logs = LogStore::new(LogLevel::Warn, None, vec![]);
    let base = "https://hub.example.test";
    let secret = "mcp_approval_secret_lockout_123456";

    let mut reg_hdrs = HeaderMap::new();
    reg_hdrs.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    let reg_resp = provider.handle_request(
        &Method::POST,
        "/oauth/register",
        None,
        &reg_hdrs,
        &serde_json::to_vec(&json!({
            "client_name": "Brute Client",
            "redirect_uris": ["https://gemini.google.com/callback"],
            "token_endpoint_auth_method": "none"
        }))
        .unwrap(),
        "198.51.100.1",
        secret,
        base,
        &ingress,
        &logs,
    );
    let reg_json: serde_json::Value =
        serde_json::from_slice(&to_bytes(reg_resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let client_id = reg_json["client_id"].as_str().unwrap().to_string();

    let verifier = "d1_c1_lockout_pkce_verifier_0123456789abcdef0123456789";
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(verifier.as_bytes()));
    let qs = String::from_utf8(encode_form_pairs(&[
        ("response_type", "code"),
        ("client_id", &client_id),
        ("redirect_uri", "https://gemini.google.com/callback"),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
    ]))
    .unwrap();

    let opened = provider.open_pairing_window(Some(60_000));
    let real_pin = opened.pairing_code.expect("active pin");
    let bad_pin = if real_pin == "000000" { "111111" } else { "000000" };

    // 10 个不同源 IP 各提交 1 次错误 6 位 PIN -> 第 10 次立即销毁 PIN、关闭窗口并清空 consent_nonces
    for i in 1..=10 {
        let ip = format!("203.0.113.{i}");
        let get_resp = provider.handle_authorize_get_for_ip(Some(&qs), &ip, base);
        assert_eq!(get_resp.status(), StatusCode::OK);
        let (cookie_pair, _) = extract_set_cookie_pair(&get_resp).unwrap();
        let html =
            String::from_utf8(to_bytes(get_resp.into_body(), 64 * 1024).await.unwrap().to_vec())
                .unwrap();
        let nonce = extract_form_nonce(&html).unwrap();

        let mut hdrs = HeaderMap::new();
        hdrs.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        hdrs.insert(header::COOKIE, HeaderValue::from_str(&cookie_pair).unwrap());
        hdrs.insert(header::ORIGIN, HeaderValue::from_static("https://hub.example.test"));
        hdrs.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));

        let post_resp = provider.handle_request(
            &Method::POST,
            "/oauth/authorize",
            None,
            &hdrs,
            &encode_form_pairs(&[
                ("response_type", "code"),
                ("client_id", &client_id),
                ("redirect_uri", "https://gemini.google.com/callback"),
                ("code_challenge", &challenge),
                ("code_challenge_method", "S256"),
                ("consent_nonce", &nonce),
                ("pairing_code", bad_pin),
                ("action", "approve"),
            ]),
            &ip,
            secret,
            base,
            &ingress,
            &logs,
        );
        if i < 10 {
            assert_eq!(post_resp.status(), StatusCode::UNAUTHORIZED);
        } else {
            assert_eq!(post_resp.status(), StatusCode::FORBIDDEN);
        }
    }

    let status = provider.pairing_status();
    assert!(status.locked);
    assert!(status.pairing_code.is_none());
    assert!(provider.inner.lock().unwrap().consent_nonces.is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn d1_m1_authorize_get_per_ip_limit_protects_legitimate_consent_nonce() {
    use axum::body::to_bytes;
    use axum::http::{Method, StatusCode};
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    use crate::config::LogLevel;
    use crate::ingress::{GoogleCidrMatcher, IngressGuard};
    use crate::log_store::LogStore;

    let dir = std::env::temp_dir().join(format!(
        "nexus-oauth-d1m1-{}-{}",
        std::process::id(),
        now_ms()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let provider = OAuthProvider::new(dir.join("oauth-store.json"));
    let cidr = GoogleCidrMatcher::new(dir.join("google-cidr.json"), Some("off".into()));
    let ingress = IngressGuard::new(cidr);
    let logs = LogStore::new(LogLevel::Warn, None, vec![]);
    let base = "https://hub.example.test";
    let secret = "mcp_approval_secret_d1m1_123456";

    let mut reg_hdrs = HeaderMap::new();
    reg_hdrs.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    let reg_resp = provider.handle_request(
        &Method::POST,
        "/oauth/register",
        None,
        &reg_hdrs,
        &serde_json::to_vec(&json!({
            "client_name": "Flood Test Client",
            "redirect_uris": ["https://gemini.google.com/callback"],
            "token_endpoint_auth_method": "none"
        }))
        .unwrap(),
        "203.0.113.10",
        secret,
        base,
        &ingress,
        &logs,
    );
    let reg_json: serde_json::Value =
        serde_json::from_slice(&to_bytes(reg_resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let client_id = reg_json["client_id"].as_str().unwrap().to_string();

    let verifier = "d1_m1_pkce_verifier_0123456789abcdefghijklmnopqrstuvwxyz";
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(verifier.as_bytes()));
    let qs = String::from_utf8(encode_form_pairs(&[
        ("response_type", "code"),
        ("client_id", &client_id),
        ("redirect_uri", "https://gemini.google.com/callback"),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
    ]))
    .unwrap();

    let opened = provider.open_pairing_window(Some(60_000));
    let pin = opened.pairing_code.expect("pin");

    // 合法用户打开授权页，校验 Cookie Path 收窄为 /oauth/authorize
    let victim_get = provider.handle_authorize_get_for_ip(Some(&qs), "203.0.113.10", base);
    assert_eq!(victim_get.status(), StatusCode::OK);
    let (victim_cookie, victim_full_cookie) = extract_set_cookie_pair(&victim_get).unwrap();
    assert!(
        victim_full_cookie.contains("Path=/oauth/authorize"),
        "根空间授权 Cookie Path 应收窄为 /oauth/authorize: {victim_full_cookie}"
    );
    let victim_html =
        String::from_utf8(to_bytes(victim_get.into_body(), 64 * 1024).await.unwrap().to_vec())
            .unwrap();
    let victim_nonce = extract_form_nonce(&victim_html).unwrap();

    // 攻击者高频 GET 触发单 IP 限流（第 21 次起 429），且单 IP 槽位上限防止驱逐合法用户的 nonce
    let mut saw_429 = false;
    for _ in 0..25 {
        let r = provider.handle_authorize_get_for_ip(Some(&qs), "198.51.100.99", base);
        if r.status() == StatusCode::TOO_MANY_REQUESTS {
            saw_429 = true;
        }
    }
    assert!(saw_429, "高频 GET /oauth/authorize 应触发单 IP 429 限流");

    // 合法用户此前获取的 nonce 仍未受影响，可正常完成 302 授权
    let mut post_hdrs = HeaderMap::new();
    post_hdrs.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-www-form-urlencoded"),
    );
    post_hdrs.insert(header::COOKIE, HeaderValue::from_str(&victim_cookie).unwrap());
    post_hdrs.insert(header::ORIGIN, HeaderValue::from_static("https://hub.example.test"));
    post_hdrs.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
    let approve_resp = provider.handle_request(
        &Method::POST,
        "/oauth/authorize",
        None,
        &post_hdrs,
        &encode_form_pairs(&[
            ("response_type", "code"),
            ("client_id", &client_id),
            ("redirect_uri", "https://gemini.google.com/callback"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("consent_nonce", &victim_nonce),
            ("pairing_code", &pin),
            ("action", "approve"),
        ]),
        "203.0.113.10",
        secret,
        base,
        &ingress,
        &logs,
    );
    assert_eq!(approve_resp.status(), StatusCode::FOUND);

    let _ = fs::remove_dir_all(&dir);
}
