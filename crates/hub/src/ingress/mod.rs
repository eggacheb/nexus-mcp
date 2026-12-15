//! 入口门禁（Google CIDR + UA + 探针 + 配对锁）、`/mcp` Host/Origin 校验、IP 防爆破锁与静态图标。

mod cidr_ranges;
mod gate;
#[cfg(test)]
mod tests;

use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use serde_json::{Value, json};

pub use cidr_ranges::*;
pub use gate::*;

pub const PROBE_HEADER_NAME: &str = "x-nexus-probe";
pub const RPC_AUTH_FAILED: i64 = -32001;

pub const ICON_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 64 64\" width=\"64\" height=\"64\"><defs><linearGradient id=\"bg\" x1=\"0\" y1=\"0\" x2=\"0\" y2=\"1\"><stop offset=\"0%\" stop-color=\"#2563eb\"/><stop offset=\"100%\" stop-color=\"#1d4ed8\"/></linearGradient></defs><rect width=\"64\" height=\"64\" rx=\"14\" fill=\"url(#bg)\"/><path d=\"M18 46V18L46 46V18\" fill=\"none\" stroke=\"#ffffff\" stroke-width=\"7\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/><circle cx=\"18\" cy=\"46\" r=\"5.5\" fill=\"#ffffff\"/><circle cx=\"18\" cy=\"18\" r=\"5.5\" fill=\"#ffffff\"/><circle cx=\"46\" cy=\"46\" r=\"5.5\" fill=\"#ffffff\"/><circle cx=\"46\" cy=\"18\" r=\"5.5\" fill=\"#7dd3fc\"/></svg>";

const ICON_PNG_B64: &str = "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";

pub fn server_icons(base_url: &str) -> Value {
    let base = base_url.trim_end_matches('/');
    json!([
        { "src": format!("{base}/icon.png"), "mimeType": "image/png", "sizes": ["64x64"] },
        { "src": format!("{base}/favicon.svg"), "mimeType": "image/svg+xml", "sizes": ["any"] },
    ])
}

pub fn is_icon_path(pathname: &str) -> bool {
    matches!(
        pathname,
        "/favicon.ico" | "/favicon.svg" | "/icon.png" | "/apple-touch-icon.png"
    )
}

pub fn handle_icon_request(method: &Method, pathname: &str) -> Option<Response> {
    let (ctype, body): (&'static str, Vec<u8>) = match pathname {
        "/favicon.svg" => ("image/svg+xml; charset=utf-8", ICON_SVG.as_bytes().to_vec()),
        "/icon.png" | "/apple-touch-icon.png" | "/favicon.ico" => {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(ICON_PNG_B64)
                .unwrap_or_default();
            ("image/png", bytes)
        }
        _ => return None,
    };

    if *method != Method::GET && *method != Method::HEAD {
        let mut resp = StatusCode::METHOD_NOT_ALLOWED.into_response();
        resp.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return Some(resp);
    }

    let len = body.len();
    let payload = if *method == Method::HEAD { Vec::new() } else { body };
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
    Some(resp)
}
