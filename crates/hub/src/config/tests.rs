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

#[test]
fn ticket03_tool_annotation_mode_defaults_and_rejects_invalid_values() {
    use super::{ToolAnnotationMode, save_config_to_path};

    let dir = std::env::temp_dir().join(format!(
        "nexus-hub-cfg-ann-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("config.json");

    // 1. 缺省或显式 null 默认 Balanced
    let root_str = dir.to_string_lossy().replace('\\', "/");
    fs::write(
        &file,
        format!(r#"{{ "root": "{root_str}", "port": 18787, "panelPort": 18788 }}"#),
    )
    .unwrap();
    let cfg_default = load_config_from_path(&file).unwrap();
    assert_eq!(cfg_default.tool_annotation_mode, ToolAnnotationMode::Balanced);

    fs::write(
        &file,
        format!(r#"{{ "root": "{root_str}", "port": 18787, "panelPort": 18788, "toolAnnotationMode": null }}"#),
    )
    .unwrap();
    let cfg_null = load_config_from_path(&file).unwrap();
    assert_eq!(cfg_null.tool_annotation_mode, ToolAnnotationMode::Balanced);

    // 2. 合法三档可解析且持久化往返一致
    let mut cfg_full = cfg_default;
    cfg_full.tool_annotation_mode = ToolAnnotationMode::Full;
    save_config_to_path(&file, &cfg_full).unwrap();
    let reloaded = load_config_from_path(&file).unwrap();
    assert_eq!(reloaded.tool_annotation_mode, ToolAnnotationMode::Full);

    // 3. 非法枚举值或非字符串返回 Err 拒绝启动
    for raw in [
        format!(r#"{{ "root": "{root_str}", "port": 18787, "panelPort": 18788, "toolAnnotationMode": "unsafe" }}"#),
        format!(r#"{{ "root": "{root_str}", "port": 18787, "panelPort": 18788, "toolAnnotationMode": 123 }}"#),
    ] {
        fs::write(&file, raw).unwrap();
        let err = load_config_from_path(&file).unwrap_err();
        assert!(
            err.contains("toolAnnotationMode"),
            "非法 toolAnnotationMode 应报错: {err}"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn validate_target_id_rejects_reserved_default_variants() {
    use super::validate_target_id;

    for bad in ["default", "Default", "DEFAULT", " default ", "\tDeFaUlT\n"] {
        let err = validate_target_id(bad)
            .expect_err(&format!("应拒绝保留字 targetId: {bad:?}"));
        assert!(
            err.contains("default") && err.contains("保留"),
            "拒绝保留字 targetId 应给出明确保留字提示，实际: {err}"
        );
    }

    for ok in ["prj_alpha", "default_repo", "my-default", "default1"] {
        assert!(
            validate_target_id(ok).is_ok(),
            "合法命名工作目标 {ok:?} 不应被误拦"
        );
    }
}

#[test]
fn external_tunnel_mode_auto_detected_and_explicitly_configurable() {
    use super::TunnelMode;

    let dir = std::env::temp_dir().join(format!(
        "nexus-hub-cfg-ext-{}-{}",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("config.json");
    let root_str = dir.to_string_lossy().replace('\\', "/");

    // 1. 仅配置 tunnelUrl（如本地 SSH 反向隧道 + 自建 Nginx）未写 tunnelMode 时自动识别为 External
    fs::write(
        &file,
        format!(
            r#"{{ "root": "{root_str}", "port": 18787, "panelPort": 18788, "tunnelUrl": "https://relay.example.com" }}"#
        ),
    )
    .unwrap();
    let cfg_legacy = load_config_from_path(&file).unwrap();
    assert_eq!(cfg_legacy.effective_tunnel_mode(), TunnelMode::External);
    assert_eq!(cfg_legacy.external_public_url(), Some("https://relay.example.com"));

    // 2. 显式写入 tunnelMode: "none" 时保持 None（允许用户主动关闭）
    fs::write(
        &file,
        format!(
            r#"{{ "root": "{root_str}", "port": 18787, "panelPort": 18788, "tunnelMode": "none", "tunnelUrl": "https://relay.example.com" }}"#
        ),
    )
    .unwrap();
    let cfg_none = load_config_from_path(&file).unwrap();
    assert_eq!(cfg_none.effective_tunnel_mode(), TunnelMode::None);

    // 3. 显式写入 tunnelMode: "external" 可持久化往返
    let mut cfg_ext = cfg_none;
    cfg_ext.tunnel_mode = Some(TunnelMode::External);
    cfg_ext.public_url = Some("https://mcp.example.com".to_string());
    save_config_to_path(&file, &cfg_ext).unwrap();
    let reloaded = load_config_from_path(&file).unwrap();
    assert_eq!(reloaded.effective_tunnel_mode(), TunnelMode::External);
    assert_eq!(reloaded.external_public_url(), Some("https://mcp.example.com"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn save_and_reload_preserves_local_auto_allow_non_sensitive_false() {
    let dir = std::env::temp_dir().join(format!("nexus-cfg-laans-{}-{}", std::process::id(), crate::oauth::now_ms()));
    let _ = std::fs::create_dir_all(&dir);
    let file = dir.join("config.json");
    let root_str = dir.to_string_lossy().replace("\\", "/");
    std::fs::write(&file, format!(r#"{{ "root": "{root_str}", "port": 18787, "panelPort": 18788 }}"#)).expect("seed config");
    let mut cfg = load_config_from_path(&file).expect("load seed config");
    cfg.local_auto_allow_non_sensitive = false;
    save_config_to_path(&file, &cfg).expect("save config");
    let loaded = load_config_from_path(&file).expect("reload config");
    assert!(!loaded.local_auto_allow_non_sensitive);
    let _ = std::fs::remove_dir_all(&dir);
}
