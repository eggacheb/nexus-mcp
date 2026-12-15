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

pub const ICON_SVG: &str = concat!(
    "<svg xmlns=\"http:",
    "//www.w3.org/2000/svg\" viewBox=\"0 0 64 64\" width=\"64\" height=\"64\">",
    "<defs><linearGradient id=\"nxbg\" x1=\"0\" y1=\"0\" x2=\"1\" y2=\"1\">",
    "<stop offset=\"0%\" stop-color=\"#5d71cf\"/><stop offset=\"100%\" stop-color=\"#4558b4\"/>",
    "</linearGradient></defs>",
    "<rect width=\"64\" height=\"64\" rx=\"15\" fill=\"url(#nxbg)\"/>",
    "<rect x=\"0.75\" y=\"0.75\" width=\"62.5\" height=\"62.5\" rx=\"14.25\" fill=\"none\" stroke=\"#ffffff\" stroke-opacity=\"0.18\" stroke-width=\"1.5\"/>",
    "<path d=\"M18.5 22 30.5 32 18.5 42\" fill=\"none\" stroke=\"#ffffff\" stroke-width=\"5.6\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/>",
    "<path d=\"M35 42H45.5\" fill=\"none\" stroke=\"#dce3ff\" stroke-width=\"5.6\" stroke-linecap=\"round\"/>",
    "</svg>"
);

const ICON_PNG_B64: &str = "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";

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
    let (ctype, body): (&'static str, Vec<u8>) = match pathname {
        "/favicon.svg" => ("image/svg+xml; charset=utf-8", ICON_SVG.as_bytes().to_vec()),
        "/icon.png" | "/apple-touch-icon.png" | "/favicon.ico" => {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(ICON_PNG_B64)
                .expect("ICON_PNG_B64 必须是合法 Base64 PNG");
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
