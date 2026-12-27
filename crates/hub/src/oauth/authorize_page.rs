use std::collections::HashMap;

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::log_store::LogStore;

use super::types_store::{AUTH_CODE_TTL_MS, OAuthClient, OAuthProvider, OAuthStore, PendingCode};
use super::{
    header_str, now_ms, protected_resource_metadata_url, random_token_b64url, safe_equal,
    sha256_hex,
};

const APPROVAL_FAILURE_WINDOW_MS: u64 = 60_000;
const APPROVAL_FAILURE_LIMIT: usize = 5;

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
    pub(super) fn handle_authorize_get(&self, query: Option<&str>, base: &str) -> Response {
        let params = parse_query_map(query.unwrap_or(""));
        if !params.contains_key("client_id") && !params.contains_key("redirect_uri") {
            let html = render_page(
                "OAuth 授权端点",
                &format!(
                    "<p>这是 nexus-mcp 的 OAuth 2.1 授权端点，由 MCP 客户端（如 Gemini 网页版的自定义 MCP 服务器）发起跳转后进入。</p>\
<p class=\"muted\">把面板上的 MCP 地址填进客户端后，客户端会带着参数跳转到 <code>{}</code>；批准时需要输入 config.json 里的 <code>token</code>。</p>\
<p class=\"muted\">资源元数据：<code>{}</code></p>",
                    escape_html(&format!("{base}/oauth/authorize")),
                    escape_html(&protected_resource_metadata_url(base))
                ),
            );
            return oauth_html_response(StatusCode::OK, html);
        }

        let now = now_ms();
        let Ok(mut state) = self.inner.lock() else {
            return oauth_html_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                render_page("内部错误", ""),
            );
        };
        match validate_authorize_params(&state.store, &params) {
            Ok(client) => {
                oauth_html_response(StatusCode::OK, render_consent(&params, &client, base, None))
            }
            Err(msg) => {
                if let Some(cid) = params.get("client_id") {
                    self.record_client_error_locked(&mut state, cid, &msg, now);
                }
                oauth_html_response(
                    StatusCode::BAD_REQUEST,
                    render_page("授权请求无效", &format!("<p class=\"err\">{}</p>", escape_html(&msg))),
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
                render_page("内部错误", ""),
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
                    render_page("授权请求无效", &format!("<p class=\"err\">{}</p>", escape_html(&msg))),
                );
            }
        };

        let mut redirect = match url::Url::parse(params.get("redirect_uri").map(String::as_str).unwrap_or("")) {
            Ok(u) => u,
            Err(_) => {
                return oauth_html_response(
                    StatusCode::BAD_REQUEST,
                    render_page("授权请求无效", "<p class=\"err\">redirect_uri 非法</p>"),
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

        // 密码试错频率限制（上限 1024 个活跃 IP，防伪造 IP 撑爆内存）
        state
            .approval_failures
            .retain(|_, (_, win_start)| now.saturating_sub(*win_start) < APPROVAL_FAILURE_WINDOW_MS);
        if state.approval_failures.len() >= 1024 && !state.approval_failures.contains_key(client_ip) {
            return oauth_html_response(
                StatusCode::TOO_MANY_REQUESTS,
                render_consent(&params, &client, base, Some("尝试次数过多，请一分钟后再试。")),
            );
        }
        if let Some((count, win_start)) = state.approval_failures.get(client_ip)
            && now.saturating_sub(*win_start) < APPROVAL_FAILURE_WINDOW_MS
            && *count >= APPROVAL_FAILURE_LIMIT
        {
            self.record_client_error_locked(
                &mut state,
                &client.client_id,
                "本地令牌连续错误（已触发限流）",
                now,
            );
            logs.warn(
                "oauth.authorize.reject",
                &[
                    ("client_id", json!(client.client_id)),
                    ("reason", json!("rate_limited")),
                ],
            );
            return oauth_html_response(
                StatusCode::TOO_MANY_REQUESTS,
                render_consent(&params, &client, base, Some("尝试次数过多，请一分钟后再试。")),
            );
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
            self.record_client_error_locked(
                &mut state,
                &client.client_id,
                "本地令牌校验未通过",
                now,
            );
            logs.warn(
                "oauth.authorize.reject",
                &[
                    ("client_id", json!(client.client_id)),
                    ("reason", json!("invalid_token")),
                ],
            );
            return oauth_html_response(
                StatusCode::UNAUTHORIZED,
                render_consent(&params, &client, base, Some("本地令牌不正确。")),
            );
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
        logs.info("oauth.authorize.approve", &[("client_id", json!(client.client_id))]);
        redirect.query_pairs_mut().append_pair("code", &code);
        redirect_302(redirect.as_str())
    }
}

fn validate_authorize_params(
    store: &OAuthStore,
    params: &HashMap<String, String>,
) -> Result<OAuthClient, String> {
    let cid = params.get("client_id").map(String::as_str).unwrap_or("");
    let Some(client) = store.clients.get(cid) else {
        return Err("client_id 不认识。请在客户端里删掉这个连接器重新添加。".to_string());
    };
    let redirect_uri = params.get("redirect_uri").map(String::as_str).unwrap_or("");
    if !client.redirect_uris.iter().any(|u| u == redirect_uri) {
        return Err("redirect_uri 不在该客户端的注册列表里。".to_string());
    }
    if params.get("response_type").map(String::as_str) != Some("code") {
        return Err("response_type 必须是 code。".to_string());
    }
    let challenge = params.get("code_challenge").map(String::as_str).unwrap_or("");
    let method = params
        .get("code_challenge_method")
        .map(String::as_str)
        .unwrap_or("");
    if !is_valid_pkce_challenge(challenge) || method != "S256" {
        return Err("必须使用 PKCE 且 code_challenge_method=S256。".to_string());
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

fn render_consent(
    params: &HashMap<String, String>,
    client: &OAuthClient,
    base: &str,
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
    let hidden: String = keys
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

    let redirect_display = params
        .get("redirect_uri")
        .and_then(|u| url::Url::parse(u).ok())
        .and_then(|u| {
            let host = u.host_str()?;
            let port_part = u.port().map(|p| format!(":{p}")).unwrap_or_default();
            Some(format!("{}://{}{}{}", u.scheme(), host, port_part, u.path()))
        })
        .unwrap_or_default();

    let name = client.client_name.as_deref().unwrap_or(&client.client_id);
    let err_html = error
        .map(|e| format!("<p class=\"err\">{}</p>", escape_html(e)))
        .unwrap_or_default();

    let form_action = authorize_form_action(base);

    render_page(
        "授权访问本地 nexus-mcp",
        &format!(
            "<p><b>{}</b> 请求通过 MCP 访问你的 nexus-mcp。</p>\
<p class=\"muted\">授权完成后将跳转到：<code>{}</code></p>\
<p class=\"muted\">批准后，该客户端可通过 MCP 调用受沙箱与命令闸门约束的全部工具。</p>\
{err_html}\
<form method=\"POST\" action=\"{}\" autocomplete=\"off\">\
{hidden}\
<label for=\"t\">访问令牌</label>\
<p class=\"muted\">输入当前空间的 MCP <code>token</code>，批准才生效。</p>\
<input id=\"t\" type=\"password\" name=\"approval_token\" placeholder=\"输入 MCP token\" autofocus>\
<div class=\"row\">\
<button type=\"submit\" name=\"action\" value=\"deny\" class=\"secondary\">拒绝</button>\
<button type=\"submit\" name=\"action\" value=\"approve\">批准</button>\
</div>\
</form>",
            escape_html(name),
            escape_html(&redirect_display),
            escape_html(&form_action)
        ),
    )
}

fn render_page(title: &str, body: &str) -> String {
    format!(
        "<!doctype html>\n\
<html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n\
<title>{}</title>\n\
<style>\n\
body{{font-family:system-ui,-apple-system,\"Segoe UI\",sans-serif;background:#f5f5f7;color:#1d1d1f;margin:0;padding:16px}}\n\
@media (prefers-color-scheme:dark){{body{{background:#111;color:#eee}}.card{{background:#1c1c1e!important}}input{{background:#2c2c2e;color:#eee;border-color:#444!important}}}}\n\
.card{{max-width:460px;margin:8vh auto;background:#fff;border-radius:12px;padding:24px;box-shadow:0 2px 12px rgba(0,0,0,.08)}}\n\
h1{{font-size:20px;margin:0 0 16px}}.muted{{color:#888;font-size:13px}}.err{{color:#d93025}}\n\
label{{display:block;font-size:13px;margin:16px 0 6px}}input{{width:100%;box-sizing:border-box;padding:10px;border:1px solid #ccc;border-radius:8px;font-size:14px}}\n\
.row{{display:flex;gap:8px;justify-content:flex-end;margin-top:16px}}\n\
button{{padding:9px 18px;border-radius:8px;border:0;background:#1a73e8;color:#fff;font-size:14px;cursor:pointer}}\n\
button.secondary{{background:transparent;color:inherit;border:1px solid #999}}\n\
code{{font-size:12px;word-break:break-all}}\n\
</style></head><body><div class=\"card\"><h1>{}</h1>{body}</div></body></html>",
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
            "default-src 'none'; style-src 'unsafe-inline'; form-action *; frame-ancestors 'none'",
        ),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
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
