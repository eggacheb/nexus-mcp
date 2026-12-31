//! 入口门禁（Google CIDR + UA + 探针 + 配对锁）、`/mcp` Host/Origin 校验、IP 防爆破锁与静态图标。

mod cidr_ranges;
mod gate;
#[cfg(test)]
mod tests;

use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

pub use cidr_ranges::*;
pub use gate::*;

pub const PROBE_HEADER_NAME: &str = "x-nexus-probe";
pub const RPC_AUTH_FAILED: i64 = -32001;

pub const ICON_SVG: &str = include_str!("../../assets/favicon.svg");
pub const ICON_PNG: &[u8] = include_bytes!("../../assets/icon-64.png");

pub fn server_icons(base_url: &str) -> Value {
    let base = base_url.trim_end_matches('/');
    json!([
        { "src": format!("{base}/favicon.svg"), "mimeType": "image/svg+xml", "sizes": ["any"] },
        { "src": format!("{base}/icon.png"), "mimeType": "image/png", "sizes": ["64x64"] },
    ])
}

pub fn is_icon_path(pathname: &str) -> bool {
    matches!(
        pathname,
        "/favicon.ico" | "/favicon.svg" | "/icon.png" | "/apple-touch-icon.png"
    )
}

pub fn handle_icon_request(method: &Method, pathname: &str) -> Option<Response> {
    let (ctype, body): (&'static str, &'static [u8]) = match pathname {
        "/favicon.svg" => ("image/svg+xml; charset=utf-8", ICON_SVG.as_bytes()),
        "/icon.png" | "/apple-touch-icon.png" | "/favicon.ico" => ("image/png", ICON_PNG),
        _ => return None,
    };

    if *method != Method::GET && *method != Method::HEAD {
        let mut resp = StatusCode::METHOD_NOT_ALLOWED.into_response();
        resp.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return Some(resp);
    }

    let len = body.len();
    let payload: &'static [u8] = if *method == Method::HEAD { &[] } else { body };
    let mut resp = (StatusCode::OK, payload).into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(ctype));
    if let Ok(hv) = HeaderValue::from_str(&len.to_string()) {
        h.insert(header::CONTENT_LENGTH, hv);
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=86400"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Some(resp)
}
