//! OAuth 2.1 授权服务器（RFC 9728 / RFC 8414 / RFC 7591 / RFC 7636 PKCE S256 + 10m 持久化并发续期宽限期）。
//! 100% 兼容既有 `oauth-store.json` 磁盘结构，热切换至纯 Rust 后既有 Gemini / ChatGPT / Claude 连接器免重连无缝续跑。

mod authorize_page;
mod http_handlers;
mod lifecycle;
mod types_store;
#[cfg(test)]
mod tests;

use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use rand::RngCore;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use self::types_store::OAuthStore;

pub use types_store::{
    AuthorizedClientSummary, OAuthClient, OAuthProvider, PairingStatus, RevokeAllResult,
    StoredToken,
};

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn sha256_hex(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// 常量时间字符串比较（先对双端做 SHA-256 摘要，避免长度差异泄露时序信息）。
pub fn safe_equal(a: &str, b: &str) -> bool {
    let ha = sha256_hex(a);
    let hb = sha256_hex(b);
    let ab = ha.as_bytes();
    let bb = hb.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn random_token_b64url(prefix: &str) -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    format!(
        "{prefix}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    )
}

pub(super) fn random_hex_16() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) fn is_allowed_redirect_uri(uri: &str) -> bool {
    let Ok(parsed) = url::Url::parse(uri) else {
        return false;
    };
    if parsed.fragment().is_some() {
        return false;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    if parsed.scheme() == "https" {
        return true;
    }
    if parsed.scheme() == "http" {
        return matches!(
            parsed.host_str(),
            Some("127.0.0.1") | Some("localhost") | Some("[::1]") | Some("::1")
        );
    }
    false
}

/// 构造 RFC 9728 受保护资源元数据地址：
/// - 根域入口（如 `https://hub.example.com`）：保持既有 `{base}/.well-known/oauth-protected-resource`；
/// - 带路径前缀的多租户入口（如 `https://hub.example.com/t/alice`）：按 RFC 9728 §3.1 路径插入规则返回
///   `https://hub.example.com/.well-known/oauth-protected-resource/t/alice/mcp`。
pub fn protected_resource_metadata_url(public_base_url: &str) -> String {
    let base = public_base_url.trim_end_matches('/');
    if let Ok(parsed) = url::Url::parse(base) {
        let path = parsed.path().trim_end_matches('/');
        if !path.is_empty() {
            return format!(
                "{}/.well-known/oauth-protected-resource{path}/mcp",
                parsed.origin().ascii_serialization()
            );
        }
    }
    format!("{base}/.well-known/oauth-protected-resource")
}

impl OAuthProvider {
    pub fn www_authenticate(public_base_url: &str, error: Option<&str>) -> String {
        let metadata_url = protected_resource_metadata_url(public_base_url);
        let mut parts = vec![
            "Bearer realm=\"nexus-mcp\"".to_string(),
            format!("resource_metadata=\"{metadata_url}\""),
            "scope=\"mcp\"".to_string(),
        ];
        if let Some(e) = error {
            parts.push(format!("error=\"{e}\""));
        }
        parts.join(", ")
    }

    pub fn is_oauth_path(pathname: &str) -> bool {
        pathname == "/oauth"
            || pathname.starts_with("/oauth/")
            || pathname.starts_with("/.well-known/oauth")
            || pathname == "/.well-known/openid-configuration"
            || pathname.starts_with("/.well-known/openid-configuration/")
    }
}

pub(super) fn extract_candidate_client_id(headers: &HeaderMap, body: &Value) -> Option<String> {
    if let Some(auth_hdr) = header_str(headers, header::AUTHORIZATION)
        && auth_hdr
            .as_bytes()
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"basic "))
        && let Some(decoded) = base64::engine::general_purpose::STANDARD
            .decode(auth_hdr[6..].trim())
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
        && let Some((raw_id, _)) = decoded.split_once(':')
    {
        let cid = url_decode_component(raw_id);
        if !cid.trim().is_empty() {
            return Some(cid);
        }
    }
    body.get("client_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn authenticate_client(store: &OAuthStore, headers: &HeaderMap, body: &Value) -> Option<String> {
    let mut client_id = body
        .get("client_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut client_secret = body
        .get("client_secret")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    if let Some(auth_hdr) = header_str(headers, header::AUTHORIZATION)
        && auth_hdr
            .as_bytes()
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"basic "))
    {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(auth_hdr[6..].trim())
            .ok()
            .and_then(|b| String::from_utf8(b).ok())?;
        let (raw_id, raw_sec) = decoded.split_once(':')?;
        client_id = url_decode_component(raw_id);
        client_secret = url_decode_component(raw_sec);
    }

    let client = store.clients.get(&client_id)?;
    if let Some(ref hash) = client.client_secret_hash
        && (client_secret.is_empty() || !safe_equal(&sha256_hex(&client_secret), hash))
    {
        return None;
    }
    Some(client.client_id.clone())
}

pub(super) fn url_decode_component(raw: &str) -> String {
    url::form_urlencoded::parse(format!("k={raw}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| raw.to_string())
}

pub(super) fn parse_form_or_json(body: &[u8], content_type: Option<&str>) -> Value {
    if body.is_empty() {
        return json!({});
    }
    if content_type.is_some_and(|ct| ct.to_ascii_lowercase().contains("application/json")) {
        return serde_json::from_slice::<Value>(body).unwrap_or_else(|_| json!({}));
    }
    let mut map = serde_json::Map::new();
    for (k, v) in url::form_urlencoded::parse(body) {
        map.insert(k.into_owned(), Value::String(v.into_owned()));
    }
    Value::Object(map)
}

pub(super) fn header_str(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

pub(super) fn oauth_json_response(
    status: StatusCode,
    payload: &Value,
    extra: &[(header::HeaderName, String)],
) -> Response {
    let body = serde_json::to_vec(payload).unwrap_or_default();
    let mut resp = (status, body).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    for (k, v) in extra {
        if let Ok(hv) = HeaderValue::from_str(v) {
            h.insert(k.clone(), hv);
        }
    }
    resp
}

pub(super) fn oauth_error_response(status: StatusCode, err: &str, desc: &str) -> Response {
    oauth_json_response(
        status,
        &json!({ "error": err, "error_description": desc }),
        &[],
    )
}

pub fn stealth_404_response() -> Response {
    let mut resp = (StatusCode::NOT_FOUND, "Not Found").into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(
        header::HeaderName::from_static("x-robots-tag"),
        HeaderValue::from_static("noindex, nofollow"),
    );
    resp
}
