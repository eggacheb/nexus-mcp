use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::body::to_bytes;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};

use crate::ingress::{
    GoogleCidrMatcher, ICON_SVG, TrustedProxyMatcher, extract_client_ip_with_trusted,
    handle_icon_request,
};

#[test]
fn trusted_proxy_matcher_trusts_docker_bridge_and_blocks_spoofed_xff() {
    let matcher = TrustedProxyMatcher::new(&["172.16.0.0/12".to_string()]).unwrap();
    let docker_gw = Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(172, 18, 0, 1)), 54321));
    let public_attacker = Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9)), 54321));

    let mut hdrs = HeaderMap::new();
    hdrs.insert(
        "x-forwarded-for",
        HeaderValue::from_static("8.8.8.8, 108.177.12.34, 172.18.0.2"),
    );

    // 未配置可信代理时：忽略网桥上的 XFF，直接返回 172.18.0.1
    assert_eq!(
        extract_client_ip_with_trusted(docker_gw, &hdrs, None).as_deref(),
        Some("172.18.0.1")
    );
    // 配置 172.16.0.0/12 后：跳过末尾可信代理 172.18.0.2，取最右端非代理真实客户端 IP 108.177.12.34（不被左端伪造 8.8.8.8 骗过）
    assert_eq!(
        extract_client_ip_with_trusted(docker_gw, &hdrs, Some(&matcher)).as_deref(),
        Some("108.177.12.34")
    );
    // 公网直连攻击者不在可信代理内：即使伪造 XFF 仍返回真实源 IP
    assert_eq!(
        extract_client_ip_with_trusted(public_attacker, &hdrs, Some(&matcher)).as_deref(),
        Some("203.0.113.9")
    );
}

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
