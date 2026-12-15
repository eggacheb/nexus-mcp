use crate::ingress::GoogleCidrMatcher;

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
