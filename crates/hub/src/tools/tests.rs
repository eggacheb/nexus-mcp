use serde_json::{Value, json};

use crate::config::load_config_from_path;
use crate::tools::builtin_tool_definitions;
use crate::tools::formatting::{
    check_allowed_keys, display_rel_path, unwrap_exec_response, validate_tool_path_input,
};

#[test]
fn display_rel_path_handles_unicode_case_folding_and_drive_inputs() {
    assert_eq!(
        display_rel_path("D:/İстанбул/Repo", "d:/i\u{307}станбул/repo/src/main.rs"),
        "src/main.rs"
    );
    assert_eq!(display_rel_path("D:/Github/nexus-mcp", "d:/github/nexus-mcp"), ".");
    assert!(validate_tool_path_input("").is_err());
    assert!(validate_tool_path_input("C:relative/file.txt").is_err());
    assert_eq!(validate_tool_path_input("D:").unwrap(), "D:/");
    assert_eq!(
        validate_tool_path_input(r"\\?\D:\Github\nexus-mcp").unwrap(),
        r"D:\Github\nexus-mcp"
    );
}

#[test]
fn builtin_tool_schemas_declare_safety_annotations_titles_and_bilingual_hints() {
    let cfg_path = std::env::temp_dir().join(format!(
        "nexus-tools-schema-test-{}-{}.json",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let cfg = load_config_from_path(&cfg_path).unwrap();
    let _ = std::fs::remove_file(&cfg_path);
    let tools = builtin_tool_definitions(&cfg);
    assert_eq!(tools.len(), 11);

    for tool in &tools {
        let name = tool["name"].as_str().expect("tool name");
        let title = tool["title"].as_str().expect("top-level title");
        assert!(!title.is_empty(), "{name} missing top-level title");

        let desc = tool["description"].as_str().expect("tool description");
        assert!(
            desc.chars().any(|c| c.is_ascii_alphabetic())
                && desc.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
            "{name} description must contain both English routing hints and Chinese summary"
        );

        let ann = tool["annotations"].as_object().expect("annotations object");
        assert_eq!(ann.get("title").and_then(Value::as_str), Some(title));
        let ro = ann
            .get("readOnlyHint")
            .and_then(Value::as_bool)
            .expect("readOnlyHint");
        let destr = ann
            .get("destructiveHint")
            .and_then(Value::as_bool)
            .expect("destructiveHint");
        let _idemp = ann
            .get("idempotentHint")
            .and_then(Value::as_bool)
            .expect("idempotentHint");
        let open_world = ann
            .get("openWorldHint")
            .and_then(Value::as_bool)
            .expect("openWorldHint");

        match name {
            "read" | "glob" | "grep" | "job_output" => {
                assert!(ro && !destr && !open_world, "{name} must be strictly read-only");
            }
            "target_bind" => {
                assert!(
                    !ro && !destr && !open_world,
                    "target_bind updates session state without disk destruction"
                );
            }
            "bash" | "job_start" => {
                assert!(
                    !ro && destr && open_world,
                    "{name} must declare destructive + openWorld hints"
                );
            }
            "write" | "edit" | "file_transfer" | "job_kill" => {
                assert!(
                    !ro && destr && !open_world,
                    "{name} must declare destructiveHint: true"
                );
            }
            other => panic!("unexpected builtin tool: {other}"),
        }
    }
}

#[test]
fn recoverable_errors_append_actionable_self_correction_hints() {
    let bad_args = json!({ "path": "a.rs", "bogus_flag": true });
    let err = check_allowed_keys(bad_args.as_object().unwrap(), &["path", "limit"]).unwrap_err();
    assert!(err.contains("bogus_flag") && err.contains("Allowed parameters: path, limit"));

    let edit_err = unwrap_exec_response(Ok(json!({
        "ok": false,
        "error": "未在文件中找到匹配的 old_string"
    })))
    .unwrap_err();
    assert!(edit_err.contains("Hint: Call `read`"));
}
