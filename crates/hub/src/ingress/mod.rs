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
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Some(resp)
}
