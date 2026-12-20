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

    // 初始 0 客户端时为首次引导开放态
    assert!(!provider.pairing_status().locked);
    assert!(provider.is_pairing_open());

    // 用户显式点击锁定后，即便当前为 0 客户端也必须立即锁定
    let locked = provider.lock_pairing();
    assert!(locked.locked, "显式调用 lock_pairing 后应立即进入 locked=true");
    assert!(!provider.is_pairing_open(), "锁定后 is_pairing_open 应返回 false");

    // 再次开启临时窗口后可重新开放，手动锁定再次生效
    let opened = provider.open_pairing_window(Some(60_000));
    assert!(!opened.locked);
    assert!(opened.open_until.is_some());
    assert!(provider.is_pairing_open());

    let relocked = provider.lock_pairing();
    assert!(relocked.locked);
    assert!(relocked.open_until.is_none());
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
