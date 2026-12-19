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

pub(super) fn is_remote_authenticated() -> bool {
    REMOTE_AUTHENTICATED.try_with(|v| *v).unwrap_or(false)
}

pub(super) fn reject_if_remote(action_desc: &str) -> Result<(), Response> {
    if is_remote_authenticated() {
        return Err(panel_json(
            StatusCode::FORBIDDEN,
            &json!({ "error": format!("远程管理模式禁止{action_desc}，请在本机面板操作") }),
        ));
    }
    Ok(())
}

fn is_windows_device_name(segment: &str) -> bool {
    let base = segment.split('.').next().unwrap_or(segment);
    matches!(
        base.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn strip_windows_verbatim_prefix(raw: &str) -> String {
    let norm = raw.replace('\\', "/");
    if let Some(rest) = norm.strip_prefix("//?/UNC/") {
        return format!("//{rest}");
    }
    if let Some(rest) = norm.strip_prefix("//?/") {
        return rest.to_string();
    }
    norm
}

/// 供 `POST /api/root`、`POST /api/allowed-paths`、本机 `POST /api/targets` 与节点 `grants`
/// 共用的目录路径安全校验：拒绝设备路径、盘符/文件系统根目录与系统关键目录；
/// `must_exist_locally == true` 时进一步要求目录真实存在并执行 `canonicalize`。
pub(super) fn validate_safe_directory_path(
    raw: &str,
    must_exist_locally: bool,
) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("目录路径不能为空".to_string());
    }
    if trimmed.contains('\0') {
        return Err("目录路径不能包含空字符".to_string());
    }

    let raw_norm = trimmed.replace('\\', "/");
    if raw_norm.starts_with("//./") || raw_norm.starts_with("//?/") {
        return Err(format!("禁止使用设备或特殊命名空间路径: {trimmed}"));
    }

    let mut candidate = raw_norm;
    if candidate.len() == 2
        && candidate.as_bytes()[0].is_ascii_alphabetic()
        && candidate.ends_with(':')
    {
        candidate.push('/');
    }

    let b = candidate.as_bytes();
    let is_win_abs = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/';
    let is_unix_abs = candidate.starts_with('/');
    if !is_win_abs && !is_unix_abs {
        return Err(format!("目录必须是绝对路径，收到: {trimmed}"));
    }

    // 折叠连续斜杠（仅精确双斜杠 `//host/...` 视作 UNC，三斜杠 `///` 按 POSIX 折叠为 `/`），
    // 并拒绝任何 `.` / `..` 遍历片段（防止 `C:/safe/../../Windows` 或 `C://Windows` 绕过）
    let collapse_slashes = |s: &str| -> String {
        let is_unc = s.starts_with("//") && !s.starts_with("///");
        let mut out = String::with_capacity(s.len());
        let mut prev_slash = false;
        for ch in s.chars() {
            if ch == '/' {
                if !prev_slash {
                    out.push('/');
                }
                prev_slash = true;
            } else {
                out.push(ch);
                prev_slash = false;
            }
        }
        if is_unc && !out.starts_with("//") {
            out.insert(0, '/');
        }
        out
    };

    let candidate_collapsed = collapse_slashes(&candidate);
    for seg in candidate_collapsed.split('/').filter(|s| !s.is_empty()) {
        if seg == "." || seg == ".." {
            return Err(format!("目录路径不能包含相对遍历片段（. / ..）: {trimmed}"));
        }
    }

    let resolved = if must_exist_locally {
        let p = std::path::Path::new(trimmed);
        if !p.is_dir() {
            return Err(format!("目录不存在或不是文件夹: {trimmed}"));
        }
        let canon = std::fs::canonicalize(p)
            .map_err(|e| format!("无法规范化目录路径 ({trimmed}): {e}"))?;
        collapse_slashes(&strip_windows_verbatim_prefix(&canon.to_string_lossy()))
    } else {
        candidate_collapsed
    };

    let clean = if resolved.len() > 1 {
        resolved.trim_end_matches('/').to_string()
    } else {
        resolved.clone()
    };

    // 拦截空路径、盘符根目录、文件系统根目录与 UNC 共享根目录
    let cb = clean.as_bytes();
    if clean.is_empty()
        || clean == "/"
        || (cb.len() == 2 && cb[0].is_ascii_alphabetic() && cb[1] == b':')
        || (clean.starts_with("//") && clean.trim_start_matches('/').split('/').count() <= 2)
    {
        return Err(format!("禁止将根目录或整块磁盘设为授权目录: {trimmed}"));
    }

    // 拦截 Windows 保留设备名片段
    for seg in clean.split('/').filter(|s| !s.is_empty()) {
        if is_windows_device_name(seg) {
            return Err(format!("禁止包含系统设备名路径: {trimmed}"));
        }
    }

    // 拦截系统关键目录（跨平台统一防护，兼顾远端节点 grants）
    let lower = clean.to_ascii_lowercase();
    if lower.len() >= 3 && lower.as_bytes()[0].is_ascii_alphabetic() && lower.as_bytes()[1] == b':' {
        let after_drive = &lower[2..];
        const WIN_FORBIDDEN: &[&str] = &[
            "/windows",
            "/program files",
            "/program files (x86)",
            "/programdata",
            "/system volume information",
            "/$recycle.bin",
            "/recovery",
            "/boot",
        ];
        if WIN_FORBIDDEN
            .iter()
            .any(|dir| after_drive == *dir || after_drive.starts_with(&format!("{dir}/")))
        {
            return Err(format!("禁止将系统关键目录设为授权目录: {trimmed}"));
        }
    } else {
        const UNIX_FORBIDDEN: &[&str] = &[
            "/etc",
            "/bin",
            "/sbin",
            "/usr",
            "/boot",
            "/dev",
            "/proc",
            "/sys",
            "/root",
            "/var/run",
            "/system",
            "/library",
            "/private/etc",
            "/private/var/db",
        ];
        let unix_check = format!("/{}", lower.trim_start_matches('/'));
        if UNIX_FORBIDDEN
            .iter()
            .any(|dir| unix_check == *dir || unix_check.starts_with(&format!("{dir}/")))
        {
            return Err(format!("禁止将系统关键目录设为授权目录: {trimmed}"));
        }
    }

    Ok(clean)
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
