use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::Response;
use serde_json::{Map, Value, json};

use super::PANEL_LISTEN_HOST;

pub const PANEL_TOKEN_HEADER: &str = "x-nexus-panel-token";
pub(super) const MAX_PANEL_BODY_BYTES: usize = 128 * 1024;
const HTTP_PREFIX: &str = concat!("http:", "//");

tokio::task_local! {
    pub(super) static REMOTE_AUTHENTICATED: bool;
}

fn is_remote_authenticated() -> bool {
    REMOTE_AUTHENTICATED.try_with(|v| *v).unwrap_or(false)
}

pub(super) fn attach_anti_framing_headers(headers: &mut HeaderMap) {
    headers.insert(
        header::X_FRAME_OPTIONS,
        HeaderValue::from_static("DENY"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static("frame-ancestors 'none'"),
    );
}

pub(super) fn panel_json(status: StatusCode, payload: &Value) -> Response {
    let body = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    attach_anti_framing_headers(h);
    resp
}

pub(super) fn host_allowed(headers: &HeaderMap, panel_port: u16) -> Result<(), Response> {
    let raw = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let ok = raw == format!("{PANEL_LISTEN_HOST}:{panel_port}")
        || raw.eq_ignore_ascii_case(&format!("localhost:{panel_port}"))
        || raw == format!("[::1]:{panel_port}");
    if ok {
        Ok(())
    } else {
        let shown = if raw.is_empty() { "(空)" } else { raw };
        Err(panel_json(
            StatusCode::FORBIDDEN,
            &json!({ "error": format!("面板只接受本机 Host，收到 {shown}") }),
        ))
    }
}

pub(super) fn check_local_panel_token(
    headers: &HeaderMap,
    expected_token: &str,
) -> Result<(), Response> {
    let expected = expected_token.trim();
    if expected.is_empty() {
        return Err(panel_json(
            StatusCode::UNAUTHORIZED,
            &json!({ "error": "未授权：本地面板令牌未就绪" }),
        ));
    }
    let provided = headers
        .get(PANEL_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    if provided.is_empty() || !crate::oauth::safe_equal(provided, expected) {
        return Err(panel_json(
            StatusCode::UNAUTHORIZED,
            &json!({ "error": "未授权：缺少或无效的 X-Nexus-Panel-Token" }),
        ));
    }
    Ok(())
}

fn is_allowed_panel_origin(trimmed: &str, panel_port: u16) -> bool {
    !trimmed.is_empty()
        && (trimmed == format!("{HTTP_PREFIX}{PANEL_LISTEN_HOST}:{panel_port}")
            || trimmed.eq_ignore_ascii_case(&format!("{HTTP_PREFIX}localhost:{panel_port}"))
            || trimmed == format!("{HTTP_PREFIX}[::1]:{panel_port}"))
}

fn is_allowed_panel_referer(trimmed: &str, panel_port: u16) -> bool {
    !trimmed.is_empty()
        && url::Url::parse(trimmed).ok().is_some_and(|u| {
            u.scheme() == "http"
                && u.username().is_empty()
                && u.password().is_none()
                && u.port_or_known_default() == Some(panel_port)
                && u.host_str().is_some_and(|h| {
                    let clean = h.trim_matches(['[', ']']);
                    clean == PANEL_LISTEN_HOST
                        || clean.eq_ignore_ascii_case("localhost")
                        || clean == "::1"
                })
        })
}

pub(super) fn check_unsafe_origin(headers: &HeaderMap, panel_port: u16) -> Result<(), Response> {
    if is_remote_authenticated() {
        return Ok(());
    }
    for val in headers.get_all(header::ORIGIN) {
        let Ok(origin) = val.to_str() else {
            return Err(panel_json(
                StatusCode::FORBIDDEN,
                &json!({ "error": "拒绝非法 Origin 头" }),
            ));
        };
        if !is_allowed_panel_origin(origin.trim(), panel_port) {
            return Err(panel_json(
                StatusCode::FORBIDDEN,
                &json!({ "error": "拒绝跨站写操作" }),
            ));
        }
    }
    for val in headers.get_all("sec-fetch-site") {
        let Ok(sfs) = val.to_str() else {
            return Err(panel_json(
                StatusCode::FORBIDDEN,
                &json!({ "error": "拒绝非法 Sec-Fetch-Site 头" }),
            ));
        };
        let t = sfs.trim();
        if !t.eq_ignore_ascii_case("same-origin") {
            return Err(panel_json(
                StatusCode::FORBIDDEN,
                &json!({ "error": "拒绝跨站或跨端口写操作" }),
            ));
        }
    }
    for val in headers.get_all(header::REFERER) {
        let Ok(referer) = val.to_str() else {
            return Err(panel_json(
                StatusCode::FORBIDDEN,
                &json!({ "error": "拒绝非法 Referer 头" }),
            ));
        };
        if !is_allowed_panel_referer(referer.trim(), panel_port) {
            return Err(panel_json(
                StatusCode::FORBIDDEN,
                &json!({ "error": "拒绝跨站 Referer 写操作" }),
            ));
        }
    }
    Ok(())
}

pub(super) fn check_unsafe_write(headers: &HeaderMap, panel_port: u16) -> Result<(), Response> {
    check_unsafe_origin(headers, panel_port)?;
    let ctype = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    if !ctype.eq_ignore_ascii_case("application/json") {
        return Err(panel_json(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            &json!({ "error": "写操作只接受 application/json" }),
        ));
    }
    Ok(())
}

pub(super) async fn parse_write_json(
    headers: &HeaderMap,
    body: Body,
    panel_port: u16,
) -> Result<Map<String, Value>, Response> {
    check_unsafe_write(headers, panel_port)?;
    let bytes = to_bytes(body, MAX_PANEL_BODY_BYTES).await.map_err(|_| {
        panel_json(
            StatusCode::PAYLOAD_TOO_LARGE,
            &json!({ "error": "请求体超过大小上限" }),
        )
    })?;
    let parsed: Value = serde_json::from_slice(&bytes).map_err(|_| {
        panel_json(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "请求体不是合法 JSON" }),
        )
    })?;
    match parsed {
        Value::Object(map) => Ok(map),
        _ => Err(panel_json(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "请求体必须是 JSON 对象" }),
        )),
    }
}

pub(super) fn decode_path_segment(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.contains('/') {
        return None;
    }
    let mut bytes = Vec::with_capacity(raw.len());
    let src = raw.as_bytes();
    let mut i = 0;
    while i < src.len() {
        if src[i] == b'%' {
            if i + 2 >= src.len() {
                return None;
            }
            let hex = std::str::from_utf8(&src[i + 1..i + 3]).ok()?;
            let b = u8::from_str_radix(hex, 16).ok()?;
            bytes.push(b);
            i += 3;
        } else {
            bytes.push(src[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(bytes).ok()?;
    if decoded.trim().is_empty() || decoded.contains('/') {
        None
    } else {
        Some(decoded)
    }
}

pub(super) fn parse_query_params(query: Option<&str>) -> Vec<(String, String)> {
    let Some(q) = query else {
        return Vec::new();
    };
    url::form_urlencoded::parse(q.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

pub(super) fn get_query_param<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

pub(super) fn path_cmp_key(p: &str) -> String {
    let norm = p.replace('\\', "/");
    let trimmed = if norm.len() > 1 {
        norm.trim_end_matches('/')
    } else {
        norm.as_str()
    };
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_string()
    }
}
