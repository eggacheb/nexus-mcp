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
    "//www.w3.org/2000/svg\" viewBox=\"0 0 100 100\" width=\"64\" height=\"64\" fill=\"none\">",
    "<style>g{stroke:#111318}@media(prefers-color-scheme:dark){g{stroke:#ffffff}}</style>",
    "<g stroke-width=\"9.4\" stroke-linecap=\"butt\" stroke-linejoin=\"round\">",
    "<path d=\"M31.53 54.97 C32.15 56.43 33.80 60.93 35.28 63.75 C36.76 66.56 38.51 69.32 40.41 71.85 C42.31 74.38 44.45 76.78 46.69 78.91 C48.92 81.04 51.35 82.98 53.80 84.62 C56.25 86.27 58.84 87.67 61.38 88.76 C63.92 89.85 66.54 90.66 69.04 91.16 C71.53 91.67 74.04 91.88 76.35 91.80 C78.67 91.72 80.92 91.33 82.93 90.70 C84.93 90.07 86.81 89.14 88.39 88.02 C89.97 86.90 91.35 85.50 92.42 83.97 C93.48 82.44 94.29 80.67 94.76 78.84 C95.23 77.01 95.40 74.99 95.24 72.98 C95.08 70.96 94.60 68.83 93.80 66.76 C92.99 64.70 91.86 62.58 90.44 60.59 C89.02 58.61 87.27 56.64 85.29 54.85 C83.31 53.06 79.68 50.71 78.56 49.88\"/>",
    "<path d=\"M61.83 43.47 C60.25 43.28 55.53 42.46 52.36 42.33 C49.18 42.21 45.91 42.34 42.77 42.72 C39.63 43.11 36.48 43.76 33.52 44.63 C30.56 45.50 27.66 46.63 25.02 47.93 C22.37 49.23 19.86 50.78 17.65 52.43 C15.43 54.09 13.42 55.95 11.73 57.86 C10.05 59.77 8.62 61.83 7.53 63.88 C6.44 65.92 5.64 68.07 5.19 70.12 C4.73 72.17 4.60 74.26 4.78 76.19 C4.96 78.12 5.48 80.02 6.28 81.70 C7.07 83.39 8.20 84.97 9.55 86.30 C10.90 87.62 12.56 88.78 14.38 89.65 C16.21 90.51 18.30 91.16 20.49 91.50 C22.67 91.84 25.08 91.91 27.51 91.68 C29.94 91.44 32.52 90.91 35.06 90.09 C37.59 89.27 41.45 87.30 42.72 86.75\"/>",
    "<path d=\"M56.64 75.47 C57.59 74.19 60.67 70.52 62.37 67.83 C64.06 65.14 65.58 62.25 66.82 59.34 C68.06 56.42 69.07 53.37 69.79 50.37 C70.52 47.37 70.99 44.30 71.19 41.35 C71.38 38.41 71.30 35.47 70.97 32.72 C70.65 29.98 70.04 27.30 69.23 24.89 C68.42 22.47 67.34 20.20 66.12 18.23 C64.90 16.27 63.43 14.51 61.88 13.09 C60.34 11.66 58.59 10.51 56.83 9.70 C55.07 8.89 53.16 8.39 51.31 8.24 C49.45 8.08 47.52 8.27 45.69 8.78 C43.87 9.28 42.04 10.14 40.38 11.29 C38.71 12.43 37.11 13.92 35.72 15.64 C34.33 17.37 33.07 19.42 32.05 21.64 C31.04 23.86 30.21 26.36 29.65 28.97 C29.10 31.58 28.87 35.90 28.72 37.28\"/>",
    "</g></svg>"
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
