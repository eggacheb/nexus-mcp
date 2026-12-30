use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::body::to_bytes;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};

use crate::config::LogLevel;
use crate::ingress::{
    GoogleCidrMatcher, ICON_SVG, IngressGuard, TrustedProxyMatcher,
    extract_client_ip_with_trusted, extract_client_ip_with_trusted_and_cf, handle_icon_request,
    validate_trusted_proxy_entry,
};
use crate::log_store::LogStore;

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

#[test]
fn d1_h1_cf_ray_and_cf_connecting_ip_ignored_unless_explicitly_trusted() {
    let matcher = TrustedProxyMatcher::new(&["172.16.0.0/12".to_string()]).unwrap();
    let docker_gw = Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(172, 18, 0, 1)), 54321));

    let mut hdrs = HeaderMap::new();
    hdrs.insert("cf-ray", HeaderValue::from_static("spoofed-ray-id-001"));
    hdrs.insert("cf-connecting-ip", HeaderValue::from_static("66.249.64.1"));
    hdrs.insert(
        "x-forwarded-for",
        HeaderValue::from_static("1.2.3.4, 203.0.113.77, 172.18.0.2"),
    );

    // 未显式启用 Cloudflare 信任开关时：忽略伪造的 CF-Ray + CF-Connecting-IP，取最右端非代理 XFF 跳
    assert_eq!(
        extract_client_ip_with_trusted_and_cf(docker_gw, &hdrs, Some(&matcher), false).as_deref(),
        Some("203.0.113.77")
    );
    // 显式启用 Cloudflare 信任开关后：在可信代理跳上才采信 CF-Connecting-IP
    assert_eq!(
        extract_client_ip_with_trusted_and_cf(docker_gw, &hdrs, Some(&matcher), true).as_deref(),
        Some("66.249.64.1")
    );
}

#[test]
fn d1_h1_account_brute_lock_isolated_from_ip_flood_and_overbroad_cidr_rejected() {
    let dir = std::env::temp_dir().join(format!("nexus-acct-brute-{}", std::process::id()));
    let cidr = GoogleCidrMatcher::new(dir.join("goog.json"), Some("off".into()));
    let guard = IngressGuard::new(cidr);
    let now = 1_700_000_000_000u64;

    // 触发管理员账号防爆破锁（11 次失败超过上限 10）
    let mut locked = false;
    for _ in 0..11 {
        locked = guard.record_invalid_token("login_acct:admin", now);
    }
    assert!(locked);
    assert!(guard.is_ip_locked("login_acct:admin", now));

    // 洪泛 1,200 个伪造 IP 打满并淘汰 IP 防爆破表的 1,000 槽位
    for idx in 0..1_200u32 {
        let fake_ip = format!("198.51.{}.{}", (idx / 256) % 256, idx % 256);
        for _ in 0..11 {
            let _ = guard.record_invalid_token(&fake_ip, now + 1);
        }
    }

    // 独立 account_brute 映射表中的管理员账号锁绝不得被 IP 洪泛淘汰
    assert!(
        guard.is_ip_locked("login_acct:admin", now + 2),
        "IP 洪泛淘汰槽位绝不能驱逐 login_acct:admin 账号锁"
    );

    // CIDR 解析拒绝过宽掩码（IPv4 < /8、IPv6 < /16），放行合法掩码
    for bad in ["0.0.0.0/0", "10.0.0.0/7", "::/0", "2000::/15"] {
        assert!(
            validate_trusted_proxy_entry(bad).is_err(),
            "应拒绝过宽 CIDR 掩码: {bad}"
        );
        assert!(TrustedProxyMatcher::new(&[bad.to_string()]).is_err());
    }
    assert!(TrustedProxyMatcher::new(&["10.0.0.0/8".into(), "fd00::/16".into()]).is_ok());
}

#[test]
fn d1_c1_enforce_pairing_lock_blocks_loopback_register_when_locked() {
    let dir = std::env::temp_dir().join(format!("nexus-pairlock-{}", std::process::id()));
    let cidr = GoogleCidrMatcher::new(dir.join("goog.json"), Some("off".into()));
    let guard = IngressGuard::new(cidr);
    let logs = LogStore::new(LogLevel::Warn, None, vec![]);
    let loopback = Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 43210));
    let empty_hdrs = HeaderMap::new();

    // 锁定态下即使本机回环也不放行 /oauth/register
    let local_reg = guard
        .enforce_pairing_lock(loopback, &empty_hdrs, "/oauth/register", false, &logs)
        .expect("locked loopback /oauth/register must be blocked");
    assert_eq!(local_reg.status(), StatusCode::FORBIDDEN);

    // 公网路径在锁定态下统一隐身 404
    let mut pub_hdrs = HeaderMap::new();
    pub_hdrs.insert("x-forwarded-for", HeaderValue::from_static("203.0.113.5"));
    let pub_auth = guard
        .enforce_pairing_lock(loopback, &pub_hdrs, "/oauth/authorize", false, &logs)
        .expect("locked public /oauth/authorize must return 404");
    assert_eq!(pub_auth.status(), StatusCode::NOT_FOUND);

    // 开放配对窗口后放行
    assert!(
        guard
            .enforce_pairing_lock(loopback, &empty_hdrs, "/oauth/register", true, &logs)
            .is_none()
    );
}
