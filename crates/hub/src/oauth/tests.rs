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
