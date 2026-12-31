use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::Response;
use base64::Engine as _;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::ingress::IngressGuard;
use crate::log_store::LogStore;

use super::types_store::{OAuthClient, OAuthProvider, RefreshGraceEntry, StoredToken};
use super::{
    authenticate_client, extract_candidate_client_id, header_str, is_allowed_redirect_uri, now_ms,
    oauth_error_response, oauth_json_response, parse_form_or_json, random_hex_16,
    random_token_b64url, safe_equal, sha256_hex, stealth_404_response,
};

const REFRESH_GRACE_WINDOW_MS: u64 = 10 * 60 * 1000;
const REGISTER_RATE_WINDOW_MS: u64 = 60_000;
const REGISTER_RATE_LIMIT: usize = 10;
const MAX_REDIRECT_URIS: usize = 10;

impl OAuthProvider {
    #[allow(clippy::too_many_arguments)]
    pub fn handle_request(
        &self,
        method: &Method,
        pathname: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body_bytes: &[u8],
        client_ip: &str,
        approval_secret: &str,
        public_base_url: &str,
        ingress: &IngressGuard,
        logs: &LogStore,
    ) -> Response {
        let base = public_base_url.trim_end_matches('/');
        if approval_secret.is_empty() {
            return oauth_error_response(
                StatusCode::FORBIDDEN,
                "access_denied",
                "当前未配置本地 token，OAuth 2.1 端点已关闭。",
            );
        }

        if *method == Method::GET
            && (pathname == "/.well-known/oauth-protected-resource"
                || pathname.starts_with("/.well-known/oauth-protected-resource/"))
        {
            return oauth_json_response(
                StatusCode::OK,
                &json!({
                    "resource": format!("{base}/mcp"),
                    "authorization_servers": [base],
                    "bearer_methods_supported": ["header"],
                    "scopes_supported": ["mcp"],
                    "resource_name": "Nexus MCP",
                }),
                &[],
            );
        }

        if *method == Method::GET
            && (pathname == "/.well-known/oauth-authorization-server"
                || pathname.starts_with("/.well-known/oauth-authorization-server/")
                || pathname == "/.well-known/openid-configuration"
                || pathname.starts_with("/.well-known/openid-configuration/"))
        {
            return oauth_json_response(
                StatusCode::OK,
                &json!({
                    "issuer": base,
                    "authorization_endpoint": format!("{base}/oauth/authorize"),
                    "token_endpoint": format!("{base}/oauth/token"),
                    "registration_endpoint": format!("{base}/oauth/register"),
                    "response_types_supported": ["code"],
                    "response_modes_supported": ["query"],
                    "grant_types_supported": ["authorization_code", "refresh_token"],
                    "code_challenge_methods_supported": ["S256"],
                    "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post", "none"],
                    "scopes_supported": ["mcp"],
                }),
                &[],
            );
        }

        if pathname == "/oauth/register" && *method == Method::POST {
            return self.handle_register(headers, body_bytes, client_ip, logs);
        }

        if pathname == "/oauth/authorize" && *method == Method::GET {
            return self.handle_authorize_get_for_ip(query, client_ip, base);
        }

        if pathname == "/oauth/authorize" && *method == Method::POST {
            return self.handle_authorize_post(
                headers,
                body_bytes,
                client_ip,
                approval_secret,
                base,
                logs,
            );
        }

        if pathname == "/oauth/token" && *method == Method::POST {
            return self.handle_token(headers, body_bytes, client_ip, ingress, logs);
        }

        stealth_404_response()
    }

    fn handle_register(
        &self,
        headers: &HeaderMap,
        body_bytes: &[u8],
        client_ip: &str,
        logs: &LogStore,
    ) -> Response {
        let now = now_ms();
        let Ok(mut state) = self.inner.lock() else {
            return oauth_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "内部锁异常",
            );
        };

        // 频率限制：每 IP 每分钟 10 次（上限 1024 个活跃 IP，防伪造 IP 撑爆内存）
        let cutoff = now.saturating_sub(REGISTER_RATE_WINDOW_MS);
        state.register_hits.retain(|_, v| {
            v.retain(|&ts| ts > cutoff);
            !v.is_empty()
        });
        if state.register_hits.len() >= 1024 && !state.register_hits.contains_key(client_ip) {
            return oauth_error_response(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_requests",
                "注册请求过于频繁，请稍后再试。",
            );
        }
        let hits = state.register_hits.entry(client_ip.to_string()).or_default();
        if hits.len() >= REGISTER_RATE_LIMIT {
            logs.warn("oauth.register.rate_limited", &[("ip", json!(client_ip))]);
            return oauth_error_response(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_requests",
                "注册请求过于频繁，请稍后再试。",
            );
        }
        hits.push(now);

        let body = parse_form_or_json(body_bytes, header_str(headers, header::CONTENT_TYPE));
        let Some(uris_val) = body.get("redirect_uris").and_then(Value::as_array) else {
            return oauth_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_redirect_uri",
                "redirect_uris 必须是 1 到 10 个的数组",
            );
        };
        if uris_val.is_empty() || uris_val.len() > MAX_REDIRECT_URIS {
            return oauth_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_redirect_uri",
                "redirect_uris 必须是 1 到 10 个的数组",
            );
        }

        let mut redirect_uris = Vec::with_capacity(uris_val.len());
        for u in uris_val {
            let Some(s) = u.as_str() else {
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_redirect_uri",
                    "redirect_uri 必须是字符串",
                );
            };
            if !is_allowed_redirect_uri(s) {
                let preview: String = s.chars().take(160).collect();
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_redirect_uri",
                    &format!("不支持的重定向地址: {preview}"),
                );
            }
            redirect_uris.push(s.to_string());
        }

        let auth_method = body
            .get("token_endpoint_auth_method")
            .and_then(Value::as_str)
            .unwrap_or("client_secret_basic");
        if !matches!(
            auth_method,
            "none" | "client_secret_basic" | "client_secret_post"
        ) {
            return oauth_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_client_metadata",
                "不支持的 token_endpoint_auth_method",
            );
        }

        if let Some(grants) = body.get("grant_types").and_then(Value::as_array) {
            let has_code = grants.iter().any(|g| g.as_str() == Some("authorization_code"));
            if !has_code {
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_client_metadata",
                    "grant_types 必须包含 authorization_code",
                );
            }
        }

        // 淘汰无活跃令牌的僵尸记录
        if state.store.clients.len() >= self.max_clients {
            let active = Self::active_client_ids_locked(&state, now);
            let mut zombies: Vec<(u64, String)> = state
                .store
                .clients
                .values()
                .filter(|c| !active.contains(&c.client_id))
                .map(|c| (c.created_at, c.client_id.clone()))
                .collect();
            zombies.sort_by_key(|(ts, _)| *ts);
            let need_evict = state.store.clients.len() - self.max_clients + 1;
            if zombies.len() < need_evict {
                return oauth_error_response(
                    StatusCode::TOO_MANY_REQUESTS,
                    "too_many_requests",
                    "已授权连接器数量已达上限，无法继续注册。",
                );
            }
            for (_, zid) in zombies.into_iter().take(need_evict) {
                state.store.clients.remove(&zid);
            }
        }

        let client_id = format!("nexus_client_{}", random_hex_16());
        let client_secret = if auth_method == "none" {
            None
        } else {
            Some(random_token_b64url("nexus_secret_"))
        };
        let client_name = body
            .get("client_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(120).collect::<String>());

        state.store.clients.insert(
            client_id.clone(),
            OAuthClient {
                client_id: client_id.clone(),
                client_secret_hash: client_secret.as_deref().map(sha256_hex),
                token_endpoint_auth_method: auth_method.to_string(),
                redirect_uris: redirect_uris.clone(),
                client_name: client_name.clone(),
                created_at: now,
                authorized_at: None,
                last_used_at: None,
                last_error: None,
                last_error_at: None,
            },
        );
        self.persist_locked(&mut state, now);

        logs.info(
            "oauth.register",
            &[
                ("client_id", json!(client_id)),
                ("auth_method", json!(auth_method)),
                ("name", json!(client_name)),
            ],
        );

        let mut resp_obj = json!({
            "client_id": client_id,
            "client_id_issued_at": now / 1000,
            "redirect_uris": redirect_uris,
            "token_endpoint_auth_method": auth_method,
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "scope": "mcp",
        });
        if let Some(obj) = resp_obj.as_object_mut() {
            if let Some(sec) = client_secret {
                obj.insert("client_secret".into(), json!(sec));
                obj.insert("client_secret_expires_at".into(), json!(0));
            }
            if let Some(name) = client_name {
                obj.insert("client_name".into(), json!(name));
            }
        }
        oauth_json_response(StatusCode::CREATED, &resp_obj, &[])
    }

    fn handle_token(
        &self,
        headers: &HeaderMap,
        body_bytes: &[u8],
        client_ip: &str,
        ingress: &IngressGuard,
        logs: &LogStore,
    ) -> Response {
        let now = now_ms();
        if ingress.is_ip_locked(client_ip, now) {
            logs.warn("oauth.token.brute_lock", &[("ip", json!(client_ip))]);
            return oauth_error_response(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_requests",
                "令牌请求错误尝试过于频繁，请稍后再试。",
            );
        }

        let body = parse_form_or_json(body_bytes, header_str(headers, header::CONTENT_TYPE));
        let Ok(mut state) = self.inner.lock() else {
            return oauth_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "内部锁异常",
            );
        };

        let Some(client_id) = authenticate_client(&state.store, headers, &body) else {
            if let Some(hint_cid) = extract_candidate_client_id(headers, &body) {
                self.record_client_error_locked(
                    &mut state,
                    &hint_cid,
                    "客户端密钥认证失败",
                    now,
                );
            }
            if ingress.record_invalid_token(client_ip, now) {
                logs.warn("oauth.token.brute_lock", &[("ip", json!(client_ip))]);
                return oauth_error_response(
                    StatusCode::TOO_MANY_REQUESTS,
                    "too_many_requests",
                    "令牌请求错误尝试过于频繁，请稍后再试。",
                );
            }
            logs.warn("oauth.token.fail", &[("reason", json!("invalid_client"))]);
            return oauth_json_response(
                StatusCode::UNAUTHORIZED,
                &json!({ "error": "invalid_client", "error_description": "客户端认证失败" }),
                &[(
                    header::WWW_AUTHENTICATE,
                    "Basic realm=\"nexus-mcp OAuth\"".to_string(),
                )],
            );
        };

        let grant_type = body.get("grant_type").and_then(Value::as_str).unwrap_or("");
        if grant_type == "authorization_code" {
            let code_raw = body.get("code").and_then(Value::as_str).unwrap_or("");
            let code_key = sha256_hex(code_raw);
            let pending = state.codes.remove(&code_key);
            let Some(pending) = pending.filter(|p| p.exp > now && p.client_id == client_id) else {
                self.record_client_error_locked(&mut state, &client_id, "授权码无效或已过期", now);
                if ingress.record_invalid_token(client_ip, now) {
                    logs.warn("oauth.token.brute_lock", &[("ip", json!(client_ip))]);
                    return oauth_error_response(
                        StatusCode::TOO_MANY_REQUESTS,
                        "too_many_requests",
                        "令牌请求错误尝试过于频繁，请稍后再试。",
                    );
                }
                logs.warn(
                    "oauth.token.fail",
                    &[
                        ("client_id", json!(client_id)),
                        ("grant", json!("code")),
                        ("reason", json!("invalid_code")),
                    ],
                );
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "授权码无效或已过期",
                );
            };

            let redirect_uri = body.get("redirect_uri").and_then(Value::as_str).unwrap_or("");
            if redirect_uri != pending.redirect_uri {
                self.record_client_error_locked(
                    &mut state,
                    &client_id,
                    "回调地址与授权请求不一致",
                    now,
                );
                if ingress.record_invalid_token(client_ip, now) {
                    logs.warn("oauth.token.brute_lock", &[("ip", json!(client_ip))]);
                    return oauth_error_response(
                        StatusCode::TOO_MANY_REQUESTS,
                        "too_many_requests",
                        "令牌请求错误尝试过于频繁，请稍后再试。",
                    );
                }
                logs.warn(
                    "oauth.token.fail",
                    &[
                        ("client_id", json!(client_id)),
                        ("grant", json!("code")),
                        ("reason", json!("redirect_mismatch")),
                    ],
                );
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "redirect_uri 与授权请求不一致",
                );
            }

            let verifier = body.get("code_verifier").and_then(Value::as_str).unwrap_or("");
            let mut hasher = Sha256::new();
            hasher.update(verifier.as_bytes());
            let computed =
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hasher.finalize());
            if verifier.is_empty() || !safe_equal(&computed, &pending.code_challenge) {
                self.record_client_error_locked(&mut state, &client_id, "PKCE 校验失败", now);
                if ingress.record_invalid_token(client_ip, now) {
                    logs.warn("oauth.token.brute_lock", &[("ip", json!(client_ip))]);
                    return oauth_error_response(
                        StatusCode::TOO_MANY_REQUESTS,
                        "too_many_requests",
                        "令牌请求错误尝试过于频繁，请稍后再试。",
                    );
                }
                logs.warn(
                    "oauth.token.fail",
                    &[
                        ("client_id", json!(client_id)),
                        ("grant", json!("code")),
                        ("reason", json!("pkce_failed")),
                    ],
                );
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "PKCE 校验失败",
                );
            }

            let tokens = self.issue_tokens_locked(&mut state, &client_id, now);
            state.pairing_open_until = None;
            self.persist_locked(&mut state, now);
            logs.info(
                "oauth.token.issue",
                &[("client_id", json!(client_id)), ("grant", json!("code"))],
            );
            return oauth_json_response(StatusCode::OK, &tokens, &[]);
        }

        if grant_type == "refresh_token" {
            state.refresh_grace.retain(|_, v| v.expires_at > now);
            state.store.refresh_grace.retain(|_, v| v.exp > now);
            let rt_raw = body.get("refresh_token").and_then(Value::as_str).unwrap_or("");
            let key = sha256_hex(rt_raw);

            let valid_entry = state
                .store
                .refresh_tokens
                .get(&key)
                .filter(|e| e.exp > now && e.client_id == client_id)
                .cloned();

            if valid_entry.is_none() {
                if let Some(grace_resp) = state
                    .refresh_grace
                    .get(&key)
                    .filter(|g| g.expires_at > now && g.client_id == client_id)
                    .map(|g| g.response.clone())
                {
                    logs.info(
                        "oauth.token.issue",
                        &[
                            ("client_id", json!(client_id)),
                            ("grant", json!("refresh_token")),
                            ("grace", json!(true)),
                        ],
                    );
                    return oauth_json_response(StatusCode::OK, &grace_resp, &[]);
                }
                if let Some(persisted_exp) = state
                    .store
                    .refresh_grace
                    .get(&key)
                    .filter(|g| g.exp > now && g.client_id == client_id)
                    .map(|g| g.exp)
                {
                    let tokens = self.issue_tokens_locked(&mut state, &client_id, now);
                    state.refresh_grace.insert(
                        key,
                        RefreshGraceEntry {
                            client_id: client_id.clone(),
                            expires_at: persisted_exp,
                            response: tokens.clone(),
                        },
                    );
                    self.persist_locked(&mut state, now);
                    logs.info(
                        "oauth.token.issue",
                        &[
                            ("client_id", json!(client_id)),
                            ("grant", json!("refresh_token")),
                            ("grace", json!(true)),
                            ("rehydrated", json!(true)),
                        ],
                    );
                    return oauth_json_response(StatusCode::OK, &tokens, &[]);
                }
                self.record_client_error_locked(
                    &mut state,
                    &client_id,
                    "刷新令牌无效或已过期",
                    now,
                );
                if ingress.record_invalid_token(client_ip, now) {
                    logs.warn("oauth.token.brute_lock", &[("ip", json!(client_ip))]);
                    return oauth_error_response(
                        StatusCode::TOO_MANY_REQUESTS,
                        "too_many_requests",
                        "令牌请求错误尝试过于频繁，请稍后再试。",
                    );
                }
                logs.warn(
                    "oauth.token.fail",
                    &[
                        ("client_id", json!(client_id)),
                        ("grant", json!("refresh_token")),
                        ("reason", json!("invalid_refresh_token")),
                    ],
                );
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "刷新令牌无效或已过期",
                );
            }

            state.store.refresh_tokens.remove(&key);
            let tokens = self.issue_tokens_locked(&mut state, &client_id, now);
            let grace_exp = now + REFRESH_GRACE_WINDOW_MS;
            state.store.refresh_grace.insert(
                key.clone(),
                StoredToken {
                    client_id: client_id.clone(),
                    exp: grace_exp,
                },
            );
            state.refresh_grace.insert(
                key,
                RefreshGraceEntry {
                    client_id: client_id.clone(),
                    expires_at: grace_exp,
                    response: tokens.clone(),
                },
            );
            self.persist_locked(&mut state, now);
            logs.info(
                "oauth.token.issue",
                &[
                    ("client_id", json!(client_id)),
                    ("grant", json!("refresh_token")),
                ],
            );
            return oauth_json_response(StatusCode::OK, &tokens, &[]);
        }

        self.record_client_error_locked(&mut state, &client_id, "不支持的授权模式", now);
        oauth_error_response(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "只支持 authorization_code 与 refresh_token",
        )
    }
}
