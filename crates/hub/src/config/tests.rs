use std::fs;
use serde_json::{Value, json};
use crate::config::{NodeConfig, load_config_from_path, save_config_to_path};

#[test]
fn load_and_save_preserves_unknown_keys_and_nodes() {
    let dir = std::env::temp_dir().join(format!("nexus-hub-cfg-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("config.json");
    fs::write(
        &file,
        r#"{
  "root": "D:/Github/nexus-mcp",
  "transport": "http",
  "port": 8787,
  "panelPort": 8788,
  "token": "tok_secret_123",
  "shell": "auto",
  "maxOutputBytes": 65536,
  "defaultTimeoutMs": 45000,
  "customExtensionField": { "keep": true }
}"#,
    )
    .unwrap();

    let mut cfg = load_config_from_path(&file).unwrap();
    assert_eq!(cfg.port, 8787);
    assert_eq!(cfg.panel_port, 8788);
    assert_eq!(cfg.effective_history_retention_days(), 7);
    assert_eq!(cfg.effective_log_retention_days(), 7);
    assert_eq!(cfg.effective_auto_archive_idle_hours(), 24);

    cfg.nodes.insert(
        "node_1".into(),
        NodeConfig {
            id: "node_1".into(),
            label: "MacBook".into(),
            token_hash: "abc123hash".into(),
            restricted: false,
            grants: vec![],
            created_at: 1000,
            last_seen_at: None,
            hostname: Some("mbp".into()),
            os: Some("macOS".into()),
            arch: Some("aarch64".into()),
        },
    );
    save_config_to_path(&file, &cfg).unwrap();

    let saved_raw: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(saved_raw["customExtensionField"]["keep"], json!(true));
    assert_eq!(saved_raw["nodes"]["node_1"]["label"], json!("MacBook"));
    assert_eq!(saved_raw["historyRetentionDays"], json!(7));
    assert_eq!(saved_raw["logRetentionDays"], json!(7));
    assert_eq!(saved_raw["autoArchiveIdleHours"], json!(24));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn lifecycle_retention_fields_normalize_orthogonally() {
    let dir = std::env::temp_dir().join(format!("nexus-hub-cfg-life-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("config.json");

    // logRetentionDays=0 应归一化为 1；historyRetentionDays=0 保留 0（关闭自动清理）；超大值夹紧到上限
    fs::write(
        &file,
        r#"{
  "root": "D:/Github/nexus-mcp",
  "port": 8787,
  "panelPort": 8788,
  "historyRetentionDays": 0,
  "logRetentionDays": 0,
  "autoArchiveIdleHours": 0
}"#,
    )
    .unwrap();
    let cfg_zero = load_config_from_path(&file).unwrap();
    assert_eq!(cfg_zero.effective_history_retention_days(), 0);
    assert_eq!(cfg_zero.effective_log_retention_days(), 1);
    assert_eq!(cfg_zero.effective_auto_archive_idle_hours(), 0);

    fs::write(
        &file,
        r#"{
  "root": "D:/Github/nexus-mcp",
  "port": 8787,
  "panelPort": 8788,
  "historyRetentionDays": 99999,
  "logRetentionDays": 999,
  "autoArchiveIdleHours": 99999
}"#,
    )
    .unwrap();
    let cfg_max = load_config_from_path(&file).unwrap();
    assert_eq!(cfg_max.effective_history_retention_days(), 3650);
    assert_eq!(cfg_max.effective_log_retention_days(), 365);
    assert_eq!(cfg_max.effective_auto_archive_idle_hours(), 8760);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn normalize_public_url_accepts_bare_domain_and_rejects_bad_schemes() {
    use super::normalize_public_url;

    assert_eq!(
        normalize_public_url(Some("mcp.example.com")).unwrap(),
        Some("https://mcp.example.com".to_string())
    );
    assert_eq!(
        normalize_public_url(Some("mcp.example.com:8443/")).unwrap(),
        Some("https://mcp.example.com:8443".to_string())
    );
    assert_eq!(
        normalize_public_url(Some("HTTPS://MCP.EXAMPLE.COM/")).unwrap(),
        Some("https://mcp.example.com".to_string())
    );
    assert_eq!(
        normalize_public_url(Some("[::1]:8787")).unwrap(),
        Some("https://[::1]:8787".to_string())
    );
    assert_eq!(
        normalize_public_url(Some("http://127.0.0.1:8787/")).unwrap(),
        Some("http://127.0.0.1:8787".to_string())
    );
    assert_eq!(normalize_public_url(Some("   ")).unwrap(), None);
    assert!(normalize_public_url(Some("//evil.example.com")).is_err());
    assert!(normalize_public_url(Some("user@mcp.example.com")).is_err());
    assert!(normalize_public_url(Some("mcp.example.com/mcp")).is_err());
    assert!(normalize_public_url(Some("https://mcp.example.com/?a=1")).is_err());
    assert!(normalize_public_url(Some("https://mcp.example.com/#frag")).is_err());
    assert!(normalize_public_url(Some("javascript:alert(1)")).is_err());
    assert!(normalize_public_url(Some("ftp://example.com")).is_err());
    assert!(normalize_public_url(Some("https://user:pass@example.com")).is_err());
    assert!(normalize_public_url(Some("mcp.example\n.com")).is_err());
    assert!(normalize_public_url(Some("mcp.example.com\x07")).is_err());
}
