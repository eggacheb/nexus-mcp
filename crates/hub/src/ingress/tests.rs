use axum::body::to_bytes;
use axum::http::{Method, StatusCode};

use crate::ingress::{GoogleCidrMatcher, ICON_SVG, handle_icon_request};

#[test]
fn google_cidr_matches_ipv4_ipv6_and_mapped_ipv4() {
    let dir = std::env::temp_dir().join(format!("nexus-cidr-test-{}", std::process::id()));
    let matcher = GoogleCidrMatcher::new(dir.join("goog.json"), Some("off".into()));
    assert!(matcher.matches(Some("108.177.12.34")));
    assert!(matcher.matches(Some("192.178.6.10")));
    assert!(matcher.matches(Some("::ffff:192.178.6.10")));
    assert!(matcher.matches(Some("2001:4860:4860::8888")));
    assert!(!matcher.matches(Some("1.1.1.1")));
}

#[tokio::test]
async fn builtin_icon_endpoints_return_valid_non_empty_png_and_svg() {
    for path in ["/icon.png", "/apple-touch-icon.png", "/favicon.ico"] {
        let resp = handle_icon_request(&Method::GET, path).expect("icon route exists");
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
        assert!(bytes.len() > 200, "{path} 返回空或损坏字节");
        assert_eq!(
            &bytes[..8],
            b"\x89PNG\r\n\x1a\n",
            "{path} 必须以合法 PNG 魔数开头"
        );
    }

    let svg_resp = handle_icon_request(&Method::GET, "/favicon.svg").expect("svg route exists");
    assert_eq!(svg_resp.status(), StatusCode::OK);
    let svg_bytes = to_bytes(svg_resp.into_body(), 16 * 1024).await.unwrap();
    assert_eq!(svg_bytes.as_ref(), ICON_SVG.as_bytes());
}
