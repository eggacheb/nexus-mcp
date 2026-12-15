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

    let _ = fs::remove_dir_all(&dir);
}
