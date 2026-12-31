use std::collections::HashMap;

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::log_store::LogStore;

use super::types_store::{
    AUTH_CODE_TTL_MS, ConsentNonce, OAuthClient, OAuthProvider, OAuthStore, PendingCode,
};
use super::{
    header_str, now_ms, protected_resource_metadata_url, random_token_b64url, safe_equal,
    sha256_hex,
};

const APPROVAL_FAILURE_WINDOW_MS: u64 = 60_000;
const APPROVAL_FAILURE_LIMIT: usize = 5;
const PAIRING_PIN_FAILURE_LIMIT: usize = 10;
const CONSENT_GET_RATE_WINDOW_MS: u64 = 60_000;
const CONSENT_GET_RATE_LIMIT: usize = 20;
const MAX_CONSENT_NONCES_PER_IP: usize = 8;
const MAX_CONSENT_NONCES_TOTAL: usize = 512;
const CONSENT_COOKIE_NAME: &str = "nexus_oauth_consent";

fn extract_cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    for val in headers.get_all(header::COOKIE) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        for pair in raw.split(';') {
            let trimmed = pair.trim();
            if let Some((k, v)) = trimmed.split_once('=')
                && k.trim() == name
            {
                let v_trim = v.trim();
                if !v_trim.is_empty() {
                    return Some(v_trim);
                }
            }
        }
    }
    None
}

fn format_consent_cookie(secret: &str, base: &str, max_age_secs: u32) -> String {
    let secure_part = if base.trim().to_ascii_lowercase().starts_with("https://") {
        "; Secure"
    } else {
        ""
    };
    let raw_path = authorize_form_action(base);
    let cookie_path = if raw_path.starts_with('/')
        && !raw_path
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == ';')
    {
        raw_path
    } else {
        "/oauth/authorize".to_string()
    };
    format!(
        "{CONSENT_COOKIE_NAME}={secret}; HttpOnly; SameSite=Lax; Path={cookie_path}; Max-Age={max_age_secs}{secure_part}"
    )
}

fn is_cross_site_consent_post(headers: &HeaderMap, base: &str) -> bool {
    let mut saw_same_origin_sfs = false;
    for val in headers.get_all("sec-fetch-site") {
        let Ok(raw) = val.to_str() else {
            return true;
        };
        let v = raw.trim().to_ascii_lowercase();
        if !v.is_empty() {
            if v != "same-origin" {
                return true;
            }
            saw_same_origin_sfs = true;
        }
    }
    let Ok(base_url) = url::Url::parse(base) else {
        return false;
    };
    let expected_origin = base_url.origin();
    let mut saw_origin = false;
    for val in headers.get_all(header::ORIGIN) {
        saw_origin = true;
        let Ok(orig) = val.to_str() else {
            return true;
        };
        let raw = orig.trim();
        if raw.is_empty() {
            return true;
        }
        if raw.eq_ignore_ascii_case("null") {
            // 部分浏览器隐私扩展或旧版策略会在同源表单 POST 上发 Origin: null，
            // 仅在浏览器不可伪造头 Sec-Fetch-Site: same-origin 明确到场时放行
            if !saw_same_origin_sfs {
                return true;
            }
            continue;
        }
        let Ok(parsed) = url::Url::parse(raw) else {
            return true;
        };
        if parsed.origin() != expected_origin {
            return true;
        }
    }
    if saw_origin {
        return false;
    }
    for val in headers.get_all(header::REFERER) {
        let Ok(referer) = val.to_str() else {
            return true;
        };
        let raw = referer.trim();
        if !raw.is_empty() {
            let Ok(parsed) = url::Url::parse(raw) else {
                return true;
            };
            if parsed.origin() != expected_origin {
                return true;
            }
        }
    }
    false
}

fn normalize_pairing_pin_input(raw: &str) -> String {
    raw.chars().filter(|c| c.is_ascii_digit()).collect()
}

/// Inline monochrome trefoil brand mark (matches `ingress::ICON_SVG` under strict `default-src 'none'` CSP).
const BRAND_LOGO_SVG: &str = "<svg class=\"brand-svg\" viewBox=\"0 0 100 100\" width=\"20\" height=\"20\" fill=\"none\" aria-hidden=\"true\">\
<g stroke=\"currentColor\" stroke-width=\"9.4\" stroke-linecap=\"butt\" stroke-linejoin=\"round\">\
<path d=\"M31.53 54.97 C32.15 56.43 33.80 60.93 35.28 63.75 C36.76 66.56 38.51 69.32 40.41 71.85 C42.31 74.38 44.45 76.78 46.69 78.91 C48.92 81.04 51.35 82.98 53.80 84.62 C56.25 86.27 58.84 87.67 61.38 88.76 C63.92 89.85 66.54 90.66 69.04 91.16 C71.53 91.67 74.04 91.88 76.35 91.80 C78.67 91.72 80.92 91.33 82.93 90.70 C84.93 90.07 86.81 89.14 88.39 88.02 C89.97 86.90 91.35 85.50 92.42 83.97 C93.48 82.44 94.29 80.67 94.76 78.84 C95.23 77.01 95.40 74.99 95.24 72.98 C95.08 70.96 94.60 68.83 93.80 66.76 C92.99 64.70 91.86 62.58 90.44 60.59 C89.02 58.61 87.27 56.64 85.29 54.85 C83.31 53.06 79.68 50.71 78.56 49.88\"/>\
<path d=\"M61.83 43.47 C60.25 43.28 55.53 42.46 52.36 42.33 C49.18 42.21 45.91 42.34 42.77 42.72 C39.63 43.11 36.48 43.76 33.52 44.63 C30.56 45.50 27.66 46.63 25.02 47.93 C22.37 49.23 19.86 50.78 17.65 52.43 C15.43 54.09 13.42 55.95 11.73 57.86 C10.05 59.77 8.62 61.83 7.53 63.88 C6.44 65.92 5.64 68.07 5.19 70.12 C4.73 72.17 4.60 74.26 4.78 76.19 C4.96 78.12 5.48 80.02 6.28 81.70 C7.07 83.39 8.20 84.97 9.55 86.30 C10.90 87.62 12.56 88.78 14.38 89.65 C16.21 90.51 18.30 91.16 20.49 91.50 C22.67 91.84 25.08 91.91 27.51 91.68 C29.94 91.44 32.52 90.91 35.06 90.09 C37.59 89.27 41.45 87.30 42.72 86.75\"/>\
<path d=\"M56.64 75.47 C57.59 74.19 60.67 70.52 62.37 67.83 C64.06 65.14 65.58 62.25 66.82 59.34 C68.06 56.42 69.07 53.37 69.79 50.37 C70.52 47.37 70.99 44.30 71.19 41.35 C71.38 38.41 71.30 35.47 70.97 32.72 C70.65 29.98 70.04 27.30 69.23 24.89 C68.42 22.47 67.34 20.20 66.12 18.23 C64.90 16.27 63.43 14.51 61.88 13.09 C60.34 11.66 58.59 10.51 56.83 9.70 C55.07 8.89 53.16 8.39 51.31 8.24 C49.45 8.08 47.52 8.27 45.69 8.78 C43.87 9.28 42.04 10.14 40.38 11.29 C38.71 12.43 37.11 13.92 35.72 15.64 C34.33 17.37 33.07 19.42 32.05 21.64 C31.04 23.86 30.21 26.36 29.65 28.97 C29.10 31.58 28.87 35.90 28.72 37.28\"/>\
</g></svg>";

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn is_valid_pkce_challenge(ch: &str) -> bool {
    let len = ch.len();
    (43..=128).contains(&len)
        && ch
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

impl OAuthProvider {

    pub fn handle_authorize_get_for_ip(
        &self,
        query: Option<&str>,
        client_ip: &str,
        base: &str,
    ) -> Response {
        let base = base.trim_end_matches('/');
        let params = parse_query_map(query.unwrap_or(""));
        if !params.contains_key("client_id") && !params.contains_key("redirect_uri") {
            let auth_url = format!("{base}/oauth/authorize");
            let meta_url = protected_resource_metadata_url(base);
            let html = render_page(
                "OAuth 2.1 授权端点",
                "is-cyan",
                Some("由 MCP 连接器自动发起跳转进入，在配对窗口开放期间输入 6 位验证码即可完成授权"),
                &format!(
                    "<div class=\"island\">\
<div class=\"kv-row\"><span class=\"kv-k\">授权端点</span><span class=\"kv-v mono\">{}</span></div>\
<div class=\"kv-row kv-row--sep\"><span class=\"kv-k\">资源元数据</span><span class=\"kv-v mono\">{}</span></div>\
</div>",
                    escape_html(&auth_url),
                    escape_html(&meta_url)
                ),
            );
            return oauth_html_response(StatusCode::OK, html);
        }

        let now = now_ms();
        let Ok(mut state) = self.inner.lock() else {
            return oauth_html_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                render_page(
                    "服务暂时不可用",
                    "is-danger",
                    Some("认证服务内部状态异常，请稍后重试"),
                    "",
                ),
            );
        };
        Self::expire_window_locked(&mut state, now);
        let window_active = state.pairing_open_until.is_some_and(|u| now < u)
            && state.pairing_code.is_some();
        if !window_active {
            return oauth_html_response(
                StatusCode::FORBIDDEN,
                render_page(
                    "配对窗口未开启",
                    "is-danger",
                    Some("当前处于配对锁保护状态，请先在桌面端面板开启限时配对窗口后再授权新连接器"),
                    "",
                ),
            );
        }

        // 单 IP 授权页打开频率限制（60s 内最多 20 次，上限 1024 个活跃 IP）
        let cutoff = now.saturating_sub(CONSENT_GET_RATE_WINDOW_MS);
        state.authorize_get_hits.retain(|_, v| {
            v.retain(|&ts| ts > cutoff);
            !v.is_empty()
        });
        if state.authorize_get_hits.len() >= 1024
            && !state.authorize_get_hits.contains_key(client_ip)
        {
            return oauth_html_response(
                StatusCode::TOO_MANY_REQUESTS,
                render_page(
                    "请求过于频繁",
                    "is-danger",
                    Some("打开授权页过于频繁，请稍后再试"),
                    "",
                ),
            );
        }
        let get_hits = state
            .authorize_get_hits
            .entry(client_ip.to_string())
            .or_default();
        if get_hits.len() >= CONSENT_GET_RATE_LIMIT {
            return oauth_html_response(
                StatusCode::TOO_MANY_REQUESTS,
                render_page(
                    "请求过于频繁",
                    "is-danger",
                    Some("打开授权页过于频繁，请一分钟后再试"),
                    "",
                ),
            );
        }
        get_hits.push(now);

        match validate_authorize_params(&state.store, &params) {
            Ok(client) => {
                let Some((nonce, cookie_secret)) =
                    issue_consent_nonce_locked(&mut state, &params, &client, client_ip, now)
                else {
                    return oauth_html_response(
                        StatusCode::TOO_MANY_REQUESTS,
                        render_page(
                            "请求过于频繁",
                            "is-danger",
                            Some("当前待确认授权会话已达上限，请稍后再试"),
                            "",
                        ),
                    );
                };
                let mut resp = oauth_html_response(
                    StatusCode::OK,
                    render_consent(&params, &client, base, Some(&nonce), true, None),
                );
                if let Ok(hv) =
                    HeaderValue::from_str(&format_consent_cookie(&cookie_secret, base, 300))
                {
                    resp.headers_mut().append(header::SET_COOKIE, hv);
                }
                resp
            }
            Err(msg) => {
                if let Some(cid) = params.get("client_id") {
                    self.record_client_error_locked(&mut state, cid, &msg, now);
                }
                oauth_html_response(
                    StatusCode::BAD_REQUEST,
                    render_page(
                        "授权请求无效",
                        "is-danger",
                        Some("连接器携带的 OAuth 参数未通过校验"),
                        &format!("<div class=\"alert\">{}</div>", escape_html(&msg)),
                    ),
                )
            }
        }
    }

    pub(super) fn handle_authorize_post(
        &self,
        headers: &HeaderMap,
        body_bytes: &[u8],
        client_ip: &str,
        approval_secret: &str,
        base: &str,
        logs: &LogStore,
    ) -> Response {
        let params = parse_form_string_map(body_bytes, header_str(headers, header::CONTENT_TYPE));
        let now = now_ms();
        let Ok(mut state) = self.inner.lock() else {
            return oauth_html_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                render_page(
                    "服务暂时不可用",
                    "is-danger",
                    Some("认证服务内部状态异常，请稍后重试"),
                    "",
                ),
            );
        };

        let client = match validate_authorize_params(&state.store, &params) {
            Ok(c) => c,
            Err(msg) => {
                if let Some(cid) = params.get("client_id") {
                    self.record_client_error_locked(&mut state, cid, &msg, now);
                }
                return oauth_html_response(
                    StatusCode::BAD_REQUEST,
                    render_page(
                        "授权请求无效",
                        "is-danger",
                        Some("连接器携带的 OAuth 参数未通过校验"),
                        &format!("<div class=\"alert\">{}</div>", escape_html(&msg)),
                    ),
                );
            }
        };

        // 1) 浏览器跨站 CSRF 拦截（前置在 approve 与 deny 之前）：若携带 Origin / Referer / Sec-Fetch-Site，必须严格同源
        if is_cross_site_consent_post(headers, base) {
            logs.warn(
                "oauth.authorize.cross_site_reject",
                &[("client_id", json!(client.client_id))],
            );
            return oauth_html_response(
                StatusCode::FORBIDDEN,
                render_page(
                    "跨站请求已被拦截",
                    "is-danger",
                    Some("OAuth 授权确认仅允许从当前服务同源页面提交"),
                    "",
                ),
            );
        }

        let mut redirect = match url::Url::parse(params.get("redirect_uri").map(String::as_str).unwrap_or("")) {
            Ok(u) => u,
            Err(_) => {
                return oauth_html_response(
                    StatusCode::BAD_REQUEST,
                    render_page(
                        "授权请求无效",
                        "is-danger",
                        Some("连接器携带的 OAuth 参数未通过校验"),
                        "<div class=\"alert\">redirect_uri 非法</div>",
                    ),
                );
            }
        };
        if let Some(st) = params.get("state").filter(|s| !s.is_empty()) {
            redirect.query_pairs_mut().append_pair("state", st);
        }
        redirect.query_pairs_mut().append_pair("iss", base);

        if params.get("action").map(String::as_str) != Some("approve") {
            self.record_client_error_locked(
                &mut state,
                &client.client_id,
                "用户拒绝了授权请求",
                now,
            );
            logs.info("oauth.authorize.deny", &[("client_id", json!(client.client_id))]);
            redirect.query_pairs_mut().append_pair("error", "access_denied");
            return redirect_302(redirect.as_str());
        }

        // 2) 强制校验活跃配对窗口 + 一次性 CSRF 确认票据 + 浏览器 HttpOnly Cookie 绑定 + 一次性 6 位配对验证码
        // 3) 向后兼容旧版脚本/单测直接 POST approval_token == approval_secret
        Self::expire_window_locked(&mut state, now);
        state.consent_nonces.retain(|_, v| v.exp > now);
        let window_active = state.pairing_open_until.is_some_and(|u| now < u)
            && state.pairing_code.is_some();
        let expected_pin = if window_active {
            state.pairing_code.clone()
        } else {
            None
        };
        let req_redirect = params.get("redirect_uri").map(String::as_str).unwrap_or("");
        let req_challenge = params.get("code_challenge").map(String::as_str).unwrap_or("");
        let is_browser_submission = headers.contains_key(header::ORIGIN)
            || headers.contains_key("sec-fetch-site")
            || headers.contains_key(header::COOKIE);
        let cookie_val = extract_cookie_value(headers, CONSENT_COOKIE_NAME);
        let nonce_ok = window_active
            && params
                .get("consent_nonce")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .is_some_and(|raw_nonce| {
                    let h = sha256_hex(raw_nonce);
                    match state.consent_nonces.remove(&h) {
                        Some(entry) => {
                            let cookie_matches = if is_browser_submission {
                                cookie_val.is_some_and(|cv| {
                                    safe_equal(&sha256_hex(cv), &entry.cookie_hash)
                                })
                            } else {
                                true
                            };
                            entry.exp > now
                                && cookie_matches
                                && entry.client_id == client.client_id
                                && entry.redirect_uri == req_redirect
                                && entry.code_challenge == req_challenge
                        }
                        None => false,
                    }
                });

        // 绝不允许 expected_pin == None 时放行（防止配对窗口过期或锁定态绕过 6 位 PIN）
        let pin_ok = match expected_pin.as_deref() {
            Some(expected) => {
                let typed_pin = normalize_pairing_pin_input(
                    params.get("pairing_code").map(String::as_str).unwrap_or(""),
                );
                !typed_pin.is_empty() && safe_equal(&typed_pin, expected)
            }
            None => false,
        };

        let consent_passed = window_active && nonce_ok && pin_ok;

        if !consent_passed {
            // 试错频率限制（上限 1024 个活跃 IP，防伪造 IP 撑爆内存）
            state
                .approval_failures
                .retain(|_, (_, win_start)| now.saturating_sub(*win_start) < APPROVAL_FAILURE_WINDOW_MS);
            let ip_saturated = state.approval_failures.len() >= 1024
                && !state.approval_failures.contains_key(client_ip);
            let ip_limited = state
                .approval_failures
                .get(client_ip)
                .is_some_and(|(count, win_start)| {
                    now.saturating_sub(*win_start) < APPROVAL_FAILURE_WINDOW_MS
                        && *count >= APPROVAL_FAILURE_LIMIT
                });
            if ip_saturated || ip_limited {
                if ip_limited {
                    self.record_client_error_locked(
                        &mut state,
                        &client.client_id,
                        "授权确认连续失败（已触发限流）",
                        now,
                    );
                    logs.warn(
                        "oauth.authorize.reject",
                        &[
                            ("client_id", json!(client.client_id)),
                            ("reason", json!("rate_limited")),
                        ],
                    );
                }
                if window_active
                    && let Some((fresh, fresh_cookie)) =
                        issue_consent_nonce_locked(&mut state, &params, &client, client_ip, now)
                {
                    let mut resp = oauth_html_response(
                        StatusCode::TOO_MANY_REQUESTS,
                        render_consent(
                            &params,
                            &client,
                            base,
                            Some(&fresh),
                            true,
                            Some("尝试次数过多，请一分钟后再试"),
                        ),
                    );
                    if let Ok(hv) =
                        HeaderValue::from_str(&format_consent_cookie(&fresh_cookie, base, 300))
                    {
                        resp.headers_mut().append(header::SET_COOKIE, hv);
                    }
                    return resp;
                }
                let mut resp = oauth_html_response(
                    StatusCode::TOO_MANY_REQUESTS,
                    render_page(
                        "尝试次数过多",
                        "is-danger",
                        Some("尝试次数过多，请一分钟后再试"),
                        "",
                    ),
                );
                if !window_active
                    && let Ok(hv) = HeaderValue::from_str(&format_consent_cookie("", base, 0))
                {
                    resp.headers_mut().append(header::SET_COOKIE, hv);
                }
                return resp;
            }

            let typed = params.get("approval_token").map(|s| s.trim()).unwrap_or("");
            if typed.is_empty() || !safe_equal(typed, approval_secret) {
                let entry = state
                    .approval_failures
                    .entry(client_ip.to_string())
                    .or_insert((0, now));
                if now.saturating_sub(entry.1) >= APPROVAL_FAILURE_WINDOW_MS {
                    *entry = (1, now);
                } else {
                    entry.0 += 1;
                }

                // 未提供有效 MCP 令牌且配对窗口已关闭或过期：直接拒绝，绝不续签新票据
                if !window_active {
                    self.record_client_error_locked(
                        &mut state,
                        &client.client_id,
                        "配对窗口已锁定或已过期",
                        now,
                    );
                    logs.warn(
                        "oauth.authorize.reject",
                        &[
                            ("client_id", json!(client.client_id)),
                            ("reason", json!("pairing_window_closed")),
                        ],
                    );
                    let mut resp = oauth_html_response(
                        StatusCode::UNAUTHORIZED,
                        render_page(
                            "配对窗口已关闭",
                            "is-danger",
                            Some("配对窗口已锁定或已过期，请在桌面端面板重新开启限时配对窗口后重试"),
                            "",
                        ),
                    );
                    if let Ok(hv) = HeaderValue::from_str(&format_consent_cookie("", base, 0)) {
                        resp.headers_mut().append(header::SET_COOKIE, hv);
                    }
                    return resp;
                }

                // 当前活跃 6 位验证码的全局连续失败上限（防分布式多 IP 爆破）
                state.pairing_pin_failures = state.pairing_pin_failures.saturating_add(1);
                if state.pairing_pin_failures >= PAIRING_PIN_FAILURE_LIMIT {
                    state.pairing_open_until = None;
                    state.pairing_code = None;
                    state.pairing_pin_failures = 0;
                    state.consent_nonces.clear();
                    state.forced_pairing_lock = true;
                    state.store.pairing_locked = true;
                    self.persist_locked(&mut state, now);
                    self.record_client_error_locked(
                        &mut state,
                        &client.client_id,
                        "配对验证码连续错误次数过多，配对窗口已自动锁定",
                        now,
                    );
                    logs.warn(
                        "oauth.authorize.reject",
                        &[
                            ("client_id", json!(client.client_id)),
                            ("reason", json!("pairing_pin_lockout")),
                        ],
                    );
                    let mut resp = oauth_html_response(
                        StatusCode::FORBIDDEN,
                        render_page(
                            "配对窗口已自动锁定",
                            "is-danger",
                            Some("6 位配对验证码连续错误次数过多，本次验证码已失效，请在桌面端面板重新开启配对窗口"),
                            "",
                        ),
                    );
                    if let Ok(hv) = HeaderValue::from_str(&format_consent_cookie("", base, 0)) {
                        resp.headers_mut().append(header::SET_COOKIE, hv);
                    }
                    return resp;
                }

                let (reason_tag, client_err, ui_err) = if nonce_ok && !pin_ok {
                    (
                        "invalid_pairing_code",
                        "配对验证码错误",
                        "配对验证码不正确，请核对桌面端显示的 6 位数字",
                    )
                } else {
                    (
                        "invalid_consent_or_token",
                        "授权确认票据已过期或校验未通过",
                        "授权确认已过期，请核对验证码后再次点击「批准授权」",
                    )
                };
                self.record_client_error_locked(&mut state, &client.client_id, client_err, now);
                logs.warn(
                    "oauth.authorize.reject",
                    &[
                        ("client_id", json!(client.client_id)),
                        ("reason", json!(reason_tag)),
                    ],
                );
                let Some((fresh, fresh_cookie)) =
                    issue_consent_nonce_locked(&mut state, &params, &client, client_ip, now)
                else {
                    return oauth_html_response(
                        StatusCode::TOO_MANY_REQUESTS,
                        render_page(
                            "请求过于频繁",
                            "is-danger",
                            Some("当前待确认授权会话已达上限，请稍后再试"),
                            "",
                        ),
                    );
                };
                let mut resp = oauth_html_response(
                    StatusCode::UNAUTHORIZED,
                    render_consent(
                        &params,
                        &client,
                        base,
                        Some(&fresh),
                        true,
                        Some(ui_err),
                    ),
                );
                if let Ok(hv) =
                    HeaderValue::from_str(&format_consent_cookie(&fresh_cookie, base, 300))
                {
                    resp.headers_mut().append(header::SET_COOKIE, hv);
                }
                return resp;
            }
        }

        let code = random_token_b64url("nexus_code_");
        state.codes.insert(
            sha256_hex(&code),
            PendingCode {
                client_id: client.client_id.clone(),
                redirect_uri: params.get("redirect_uri").cloned().unwrap_or_default(),
                code_challenge: params.get("code_challenge").cloned().unwrap_or_default(),
                exp: now + AUTH_CODE_TTL_MS,
            },
        );
        if let Some(c) = state.store.clients.get_mut(&client.client_id) {
            c.last_error = None;
            c.last_error_at = None;
        }
        // 配对批准后立即自动锁定配对窗口、清空全部待确认票据并销毁一次性 6 位验证码，防止同窗口被二次蹭连
        state.pairing_open_until = None;
        state.pairing_code = None;
        state.pairing_pin_failures = 0;
        state.consent_nonces.clear();
        state.forced_pairing_lock = true;
        state.store.pairing_locked = true;
        self.persist_locked(&mut state, now);

        logs.info("oauth.authorize.approve", &[("client_id", json!(client.client_id))]);
        redirect.query_pairs_mut().append_pair("code", &code);
        let mut resp = redirect_302(redirect.as_str());
        if let Ok(hv) = HeaderValue::from_str(&format_consent_cookie("", base, 0)) {
            resp.headers_mut().append(header::SET_COOKIE, hv);
        }
        resp
    }
}

fn validate_authorize_params(
    store: &OAuthStore,
    params: &HashMap<String, String>,
) -> Result<OAuthClient, String> {
    let cid = params.get("client_id").map(String::as_str).unwrap_or("");
    let Some(client) = store.clients.get(cid) else {
        return Err("client_id 未注册，请在客户端删除该连接器后重新添加".to_string());
    };
    let redirect_uri = params.get("redirect_uri").map(String::as_str).unwrap_or("");
    if !client.redirect_uris.iter().any(|u| u == redirect_uri) {
        return Err("redirect_uri 不在该客户端的注册列表中".to_string());
    }
    if params.get("response_type").map(String::as_str) != Some("code") {
        return Err("response_type 必须是 code".to_string());
    }
    let challenge = params.get("code_challenge").map(String::as_str).unwrap_or("");
    let method = params
        .get("code_challenge_method")
        .map(String::as_str)
        .unwrap_or("");
    if !is_valid_pkce_challenge(challenge) || method != "S256" {
        return Err("必须使用 PKCE 且 code_challenge_method=S256".to_string());
    }
    Ok(client.clone())
}

fn parse_query_map(query: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(query.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn parse_form_string_map(body: &[u8], content_type: Option<&str>) -> HashMap<String, String> {
    if content_type.is_some_and(|ct| ct.to_ascii_lowercase().contains("application/json"))
        && let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(body)
    {
        return map
            .into_iter()
            .filter_map(|(k, v)| match v {
                Value::String(s) => Some((k, s)),
                Value::Number(n) => Some((k, n.to_string())),
                Value::Bool(b) => Some((k, b.to_string())),
                _ => None,
            })
            .collect();
    }
    url::form_urlencoded::parse(body)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn authorize_form_action(base: &str) -> String {
    if let Ok(parsed) = url::Url::parse(base) {
        let p = parsed.path().trim_end_matches('/');
        if !p.is_empty() {
            return format!("{p}/oauth/authorize");
        }
    }
    "/oauth/authorize".to_string()
}

fn extract_space_label(base: &str) -> String {
    if let Ok(parsed) = url::Url::parse(base) {
        let p = parsed.path().trim_end_matches('/');
        if let Some(slug) = p.strip_prefix("/t/").filter(|s| !s.is_empty()) {
            return format!("/t/{slug}");
        }
    }
    "主控空间".to_string()
}

fn issue_consent_nonce_locked(
    state: &mut super::types_store::OAuthInner,
    params: &HashMap<String, String>,
    client: &OAuthClient,
    client_ip: &str,
    now: u64,
) -> Option<(String, String)> {
    state.consent_nonces.retain(|_, v| v.exp > now);
    // 单 IP 槽位隔离上限：超出时仅淘汰同一 IP 最早签发的票据，绝不驱逐其他合法 IP 正在填写验证码的票据
    let same_ip_count = state
        .consent_nonces
        .values()
        .filter(|v| v.client_ip == client_ip)
        .count();
    if same_ip_count >= MAX_CONSENT_NONCES_PER_IP
        && let Some(oldest_same_ip) = state
            .consent_nonces
            .iter()
            .filter(|(_, v)| v.client_ip == client_ip)
            .min_by_key(|(_, v)| v.exp)
            .map(|(k, _)| k.clone())
    {
        state.consent_nonces.remove(&oldest_same_ip);
    }
    if state.consent_nonces.len() >= MAX_CONSENT_NONCES_TOTAL {
        return None;
    }
    let raw = random_token_b64url("nxc_");
    let cookie_secret = random_token_b64url("nxk_");
    state.consent_nonces.insert(
        sha256_hex(&raw),
        ConsentNonce {
            client_id: client.client_id.clone(),
            redirect_uri: params.get("redirect_uri").cloned().unwrap_or_default(),
            code_challenge: params.get("code_challenge").cloned().unwrap_or_default(),
            cookie_hash: sha256_hex(&cookie_secret),
            client_ip: client_ip.to_string(),
            exp: now + AUTH_CODE_TTL_MS,
        },
    );
    Some((raw, cookie_secret))
}

fn render_consent(
    params: &HashMap<String, String>,
    client: &OAuthClient,
    base: &str,
    consent_nonce: Option<&str>,
    require_pin: bool,
    error: Option<&str>,
) -> String {
    let keys = [
        "client_id",
        "redirect_uri",
        "response_type",
        "state",
        "code_challenge",
        "code_challenge_method",
        "scope",
        "resource",
    ];
    let mut hidden: String = keys
        .iter()
        .filter_map(|&k| {
            params.get(k).map(|v| {
                format!(
                    "<input type=\"hidden\" name=\"{k}\" value=\"{}\">",
                    escape_html(v)
                )
            })
        })
        .collect::<Vec<_>>()
        .join("\n");
    if let Some(nonce) = consent_nonce {
        hidden.push_str(&format!(
            "\n<input type=\"hidden\" name=\"consent_nonce\" value=\"{}\">",
            escape_html(nonce)
        ));
    }

    let (redirect_host, redirect_path) = params
        .get("redirect_uri")
        .and_then(|u| url::Url::parse(u).ok())
        .and_then(|u| {
            let host = u.host_str()?;
            let port_part = u.port().map(|p| format!(":{p}")).unwrap_or_default();
            Some((format!("{}://{}{}", u.scheme(), host, port_part), u.path().to_string()))
        })
        .unwrap_or_default();

    let name = client.client_name.as_deref().unwrap_or(&client.client_id);
    let space_label = extract_space_label(base);
    let err_html = error
        .map(|e| format!("<div class=\"alert\" role=\"alert\">{}</div>", escape_html(e)))
        .unwrap_or_default();

    let form_action = authorize_form_action(base);
    let pin_field_html = if require_pin {
        "<div class=\"field\">\
<label class=\"field-label\" for=\"pairing-code\">配对验证码</label>\
<input id=\"pairing-code\" name=\"pairing_code\" type=\"text\" inputmode=\"numeric\" pattern=\"[0-9\\s-]{6,10}\" maxlength=\"10\" autocomplete=\"one-time-code\" placeholder=\"请输入桌面端显示的 6 位验证码\" class=\"input input--pin\" required autofocus>\
</div>"
    } else {
        ""
    };
    let subtitle = if require_pin {
        "请输入桌面端显示的 6 位一次性验证码，批准后配对窗口将自动锁定"
    } else {
        "配对窗口已开放，点击确认即可完成 OAuth 2.1 连接，可随时在客户端撤销"
    };
    let allow_autofocus = if require_pin { "" } else { " autofocus" };

    render_page(
        "授权连接工作台",
        "is-cyan",
        Some(subtitle),
        &format!(
            "<div class=\"island\">\
<div class=\"meta-grid\">\
<div class=\"meta-col meta-col--grow\"><span class=\"meta-k\">请求客户端</span><span class=\"meta-v meta-v--strong\">{}</span></div>\
<div class=\"meta-col\"><span class=\"meta-k\">目标空间</span><span class=\"meta-v mono\">{}</span></div>\
</div>\
<div class=\"kv-row kv-row--sep\">\
<span class=\"kv-k\">回调地址</span>\
<span class=\"kv-v mono\"><span class=\"uri-host\">{}</span><span class=\"uri-path\">{}</span></span>\
</div>\
</div>\
{err_html}\
<form method=\"POST\" action=\"{}\" autocomplete=\"off\" class=\"form\">\
{hidden}\
{pin_field_html}\
<div class=\"foot\">\
<span class=\"stamp\">PKCE S256</span>\
<div class=\"actions\">\
<button type=\"submit\" name=\"action\" value=\"approve\" class=\"btn btn--allow\"{allow_autofocus}>批准授权</button>\
<button type=\"submit\" name=\"action\" value=\"deny\" class=\"btn btn--deny\" formnovalidate>拒绝</button>\
</div>\
</div>\
</form>",
            escape_html(name),
            escape_html(&space_label),
            escape_html(&redirect_host),
            escape_html(&redirect_path),
            escape_html(&form_action)
        ),
    )
}

fn render_page(title: &str, dot_cls: &str, subtitle: Option<&str>, body: &str) -> String {
    let sub_html = subtitle
        .map(|s| format!("<p class=\"subline\">{}</p>", escape_html(s)))
        .unwrap_or_default();

    format!(
        "<!doctype html>\n\
<html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n\
<link rel=\"icon\" type=\"image/svg+xml\" href=\"/favicon.svg\">\n\
<title>{} · Nexus MCP</title>\n\
<style>\n\
:root{{\
--bg:#f4f4f6;--card:#ffffff;--island:#f7f7f8;--surface2:#ededf0;\
--text:#17151a;--text2:#52525b;--text3:#8a8a94;\
--border:rgba(23,21,26,.085);--border-hover:rgba(23,21,26,.24);\
--ink:#17151a;--ink-hover:#2c2932;--inverse:#ffffff;\
--cyan:#0891b2;--cyan-bright:#06b6d4;--cyan-soft:rgba(8,145,178,.10);\
--danger:#dc2626;--danger-soft:rgba(220,38,38,.09);\
--shadow:0 20px 50px rgba(15,15,20,.08),0 2px 10px rgba(15,15,20,.04);\
--font-sans:\"Inter\",\"PingFang SC\",\"Microsoft YaHei UI\",-apple-system,BlinkMacSystemFont,system-ui,sans-serif;\
--font-mono:\"JetBrains Mono\",\"Cascadia Mono\",ui-monospace,SFMono-Regular,Consolas,monospace\
}}\n\
@media(prefers-color-scheme:dark){{:root{{\
--bg:#0b0b0d;--card:#141518;--island:#1b1c21;--surface2:#25272e;\
--text:#f5f5f7;--text2:#a1a1aa;--text3:#71717a;\
--border:rgba(255,255,255,.09);--border-hover:rgba(255,255,255,.22);\
--ink:#f5f5f7;--ink-hover:#e4e4e7;--inverse:#0b0b0d;\
--cyan:#22d3ee;--cyan-bright:#22d3ee;--cyan-soft:rgba(34,211,238,.13);\
--danger:#f87171;--danger-soft:rgba(248,113,113,.13);\
--shadow:0 24px 60px rgba(0,0,0,.55),0 2px 12px rgba(0,0,0,.3)\
}}}}\n\
*{{box-sizing:border-box}}\n\
html,body{{height:100%;margin:0}}\n\
body{{\
font-family:var(--font-sans);background:var(--bg);color:var(--text);\
display:flex;align-items:center;justify-content:center;padding:24px 16px;\
-webkit-font-smoothing:antialiased;text-rendering:optimizeLegibility\
}}\n\
.sheet{{\
width:100%;max-width:500px;background:var(--card);\
border:1px solid var(--border);border-radius:24px;\
padding:22px 26px 24px;box-shadow:var(--shadow);\
display:flex;flex-direction:column;gap:18px\
}}\n\
.top-brand{{display:flex;align-items:center;justify-content:space-between;gap:12px}}\n\
.brand{{display:inline-flex;align-items:center;gap:8px;font-size:13.5px;font-weight:600;letter-spacing:-.015em;color:var(--text)}}\n\
.brand-svg{{display:block;flex-shrink:0}}\n\
.proto-pill{{\
height:24px;padding:0 10px;border-radius:999px;background:var(--cyan-soft);color:var(--cyan);\
font-family:var(--font-mono);font-size:11.5px;font-weight:500;\
display:inline-flex;align-items:center\
}}\n\
.head{{display:flex;flex-direction:column;gap:6px}}\n\
.title-row{{display:flex;align-items:center;gap:10px}}\n\
.dot{{width:7px;height:7px;border-radius:999px;flex-shrink:0;background:var(--text3)}}\n\
.dot.is-cyan{{background:var(--cyan-bright)}}\n\
.dot.is-danger{{background:var(--danger)}}\n\
h1{{margin:0;font-size:19px;font-weight:600;letter-spacing:-.025em;line-height:1.3}}\n\
.subline{{margin:0;font-size:13px;line-height:1.5;color:var(--text3)}}\n\
.island{{border-radius:16px;background:var(--island);overflow:hidden}}\n\
.meta-grid{{display:flex;align-items:flex-start;gap:20px;padding:14px 18px}}\n\
.meta-col{{display:flex;flex-direction:column;gap:3px;min-width:0;flex-shrink:0}}\n\
.meta-col--grow{{flex:1 1 0;flex-shrink:1}}\n\
.meta-k,.kv-k{{font-size:11px;color:var(--text3);line-height:1.25}}\n\
.meta-v{{font-size:13px;color:var(--text2);line-height:1.4;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}}\n\
.meta-v--strong{{color:var(--text);font-weight:500}}\n\
.kv-row{{position:relative;display:flex;flex-direction:column;gap:4px;padding:13px 18px}}\n\
.kv-row--sep::before{{content:\"\";position:absolute;top:0;left:18px;right:18px;height:1px;background:var(--border)}}\n\
.kv-v{{font-size:12.5px;color:var(--text2);line-height:1.5;word-break:break-all}}\n\
.mono{{font-family:var(--font-mono)}}\n\
.uri-host{{color:var(--text);font-weight:500}}\n\
.uri-path{{color:var(--text3)}}\n\
.alert{{\
padding:11px 14px;border-radius:12px;background:var(--danger-soft);color:var(--danger);\
font-size:12.5px;font-weight:500;line-height:1.5\
}}\n\
.form{{display:flex;flex-direction:column;gap:16px}}\n\
.field{{display:flex;flex-direction:column;gap:7px}}\n\
.field-label{{font-size:12.5px;font-weight:500;color:var(--text2)}}\n\
.input{{\
width:100%;height:42px;padding:0 14px;border-radius:12px;\
border:1px solid transparent;background:var(--island);color:var(--text);\
font-family:var(--font-mono);font-size:13.5px;outline:none;caret-color:var(--text);\
transition:border-color 150ms ease,background 150ms ease\
}}\n\
.input:hover:not(:focus){{background:var(--surface2)}}\n\
.input::placeholder{{font-family:var(--font-sans);color:var(--text3);font-size:13px}}\n\
.input:focus{{border-color:var(--border-hover);background:var(--card)}}\n\
.input--pin{{letter-spacing:.26em;font-size:16px;font-weight:600;text-align:center}}\n\
.input--pin::placeholder{{letter-spacing:0;font-weight:400;font-size:13px}}\n\
.foot{{display:flex;align-items:center;justify-content:space-between;gap:12px;padding-top:2px}}\n\
.stamp{{font-family:var(--font-mono);font-size:11.5px;color:var(--text3)}}\n\
.actions{{display:inline-flex;flex-direction:row-reverse;align-items:center;gap:10px}}\n\
.btn{{\
height:38px;min-width:82px;padding:0 20px;border-radius:999px;border:0;\
font-family:var(--font-sans);font-size:13.5px;font-weight:500;letter-spacing:-.01em;\
cursor:pointer;transition:background 150ms ease,color 150ms ease,transform 100ms ease\
}}\n\
.btn:active{{transform:scale(.97)}}\n\
.btn--allow{{min-width:104px;background:var(--ink);color:var(--inverse)}}\n\
.btn--allow:hover{{background:var(--ink-hover)}}\n\
.btn--deny{{background:var(--surface2);color:var(--text)}}\n\
.btn--deny:hover{{background:var(--danger-soft);color:var(--danger)}}\n\
@media(max-width:460px){{\
.sheet{{padding:18px 18px 20px;border-radius:20px}}\n\
.meta-grid{{flex-direction:column;gap:12px}}\n\
.foot{{flex-direction:column-reverse;align-items:stretch}}\n\
.actions{{justify-content:flex-end}}\n\
.stamp{{text-align:center}}\n\
}}\n\
</style></head>\n\
<body>\n\
<main class=\"sheet\">\n\
<header class=\"top-brand\">\n\
<span class=\"brand\">{BRAND_LOGO_SVG}<span>Nexus MCP</span></span>\n\
<span class=\"proto-pill\">OAuth 2.1</span>\n\
</header>\n\
<div class=\"head\">\n\
<div class=\"title-row\"><span class=\"dot {dot_cls}\" aria-hidden=\"true\"></span><h1>{}</h1></div>\n\
{sub_html}\n\
</div>\n\
{body}\n\
</main>\n\
</body></html>",
        escape_html(title),
        escape_html(title)
    )
}

fn oauth_html_response(status: StatusCode, html: String) -> Response {
    let mut resp = (status, html).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; img-src 'self' data:; style-src 'unsafe-inline'; form-action *; frame-ancestors 'none'",
        ),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    resp
}

fn redirect_302(location: &str) -> Response {
    let mut resp = StatusCode::FOUND.into_response();
    let h = resp.headers_mut();
    if let Ok(hv) = HeaderValue::from_str(location) {
        h.insert(header::LOCATION, hv);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}
