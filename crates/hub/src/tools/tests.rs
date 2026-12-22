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

fn assert_no_independent_ascii_period(context: &str, text: &str) {
    assert!(
        !text.contains(". ") && !text.ends_with('.'),
        "{context} 不得包含裸 ASCII 句点（. ）或句末英文句号: {text}"
    );
    let masked = text
        .replace("\".\"", "")
        .replace("*.ts", "")
        .replace("*.rs", "");
    assert!(
        !masked.contains('.'),
        "{context} 不得包含独立 ASCII 句点（.），防止云端连接器提前截断描述: {text}"
    );
}

fn assert_schema_props_no_independent_ascii_period(
    tool_name: &str,
    schema: &Value,
    forbidden: &[&str],
) {
    if let Some(props) = schema.get("properties").and_then(Value::as_object) {
        for (prop_name, prop_val) in props {
            let ctx = format!("{tool_name}.{prop_name}");
            if let Some(desc) = prop_val.get("description").and_then(Value::as_str) {
                assert_no_independent_ascii_period(&ctx, desc);
                for bad in forbidden {
                    assert!(!desc.contains(bad), "{ctx} description 不得包含禁用词 {bad}: {desc}");
                }
            }
            if let Some(items) = prop_val.get("items") {
                assert_schema_props_no_independent_ascii_period(&ctx, items, forbidden);
            }
        }
    }
}

#[test]
fn builtin_tool_schemas_enforce_chinese_contract_no_bare_periods_and_annotations() {
    let cfg_path = std::env::temp_dir().join(format!(
        "nexus-tools-schema-test-{}-{}.json",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let mut cfg = load_config_from_path(&cfg_path).unwrap();
    let _ = std::fs::remove_file(&cfg_path);
    cfg.root = "D:/workspace".to_string();
    assert_eq!(
        cfg.tool_annotation_mode,
        crate::config::ToolAnnotationMode::Balanced
    );

    let forbidden = [
        "工作目录",
        "项目目录",
        "弹窗",
        "控制台",
        concat!("控制", "面板"),
        "从节点",
        "协议层",
        concat!("桥接", "层"),
    ];

    let instructions = crate::mcp::MCP_SERVER_INSTRUCTIONS;
    let first_line = instructions.lines().next().unwrap_or("");
    assert!(
        !first_line.is_empty() && first_line.chars().count() <= 200,
        "instructions 首行长度应 <= 200 字符，实际 {}",
        first_line.chars().count()
    );
    assert_no_independent_ascii_period("MCP_SERVER_INSTRUCTIONS", instructions);
    for bad in forbidden {
        assert!(!instructions.contains(bad), "instructions 不得包含禁用词: {bad}");
    }
    for (sum_name, sum_desc) in crate::tools::TOOL_SUMMARY {
        assert_no_independent_ascii_period(&format!("TOOL_SUMMARY.{sum_name}"), sum_desc);
    }

    for mode in [
        crate::config::ToolAnnotationMode::Standard,
        crate::config::ToolAnnotationMode::Balanced,
        crate::config::ToolAnnotationMode::Full,
    ] {
        cfg.tool_annotation_mode = mode;
        let tools = builtin_tool_definitions(&cfg);
        assert_eq!(tools.len(), 11);

        for tool in &tools {
            let name = tool["name"].as_str().expect("tool name");
            let title = tool["title"].as_str().expect("top-level title");
            assert!(!title.is_empty(), "{name} missing top-level title");

            let desc = tool["description"].as_str().expect("tool description");
            assert!(
                desc.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
                "{name} description must be concise Chinese"
            );
            assert_no_independent_ascii_period(&format!("{name}.title"), title);
            assert_no_independent_ascii_period(&format!("{name}.description"), desc);
            assert_schema_props_no_independent_ascii_period(name, &tool["inputSchema"], &forbidden);
            if name == "job_output" {
                assert_eq!(
                    tool["inputSchema"]["properties"]["wait_ms"]["maximum"].as_u64(),
                    Some(75_000),
                    "job_output.wait_ms.maximum 应提升至 75000"
                );
                assert_eq!(
                    tool["inputSchema"]["properties"]["tail_only"]["type"].as_str(),
                    Some("boolean"),
                    "job_output 应暴露布尔属性 tail_only"
                );
            }
            if name == "file_transfer" {
                assert_eq!(
                    tool["inputSchema"]["properties"]["delete_source"]["type"].as_str(),
                    Some("boolean"),
                    "file_transfer 应暴露布尔属性 delete_source"
                );
                assert!(
                    title.contains("移动") && desc.contains("移动"),
                    "file_transfer title 与 description 应涵盖移动语义: title={title}, desc={desc}"
                );
            }
            for bad in forbidden {
                assert!(!desc.contains(bad), "{name} description 不得包含禁用词: {bad}");
            }
            if matches!(name, "read" | "bash" | "job_start") {
                assert!(
                    desc.contains("沙箱根：") && desc.contains("系统：") && desc.contains("Shell："),
                    "{name} description 须动态带出沙箱根、系统与 Shell 信息: {desc}"
                );
            }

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
            let idemp = ann
                .get("idempotentHint")
                .and_then(Value::as_bool)
                .expect("idempotentHint");
            let open_world = ann
                .get("openWorldHint")
                .and_then(Value::as_bool)
                .expect("openWorldHint");

            let expected_ro = match mode {
                crate::config::ToolAnnotationMode::Standard => {
                    matches!(name, "read" | "glob" | "grep" | "job_output")
                }
                crate::config::ToolAnnotationMode::Balanced => {
                    matches!(
                        name,
                        "read" | "glob" | "grep" | "job_output" | "target_bind" | "bash"
                    )
                }
                crate::config::ToolAnnotationMode::Full => true,
            };
            assert_eq!(
                ro, expected_ro,
                "mode={mode:?} 下 {name} 的 readOnlyHint 应为 {expected_ro}"
            );

            match name {
                "read" | "glob" | "grep" | "job_output" => {
                    assert!(!destr && !open_world, "{name} must keep non-destructive + closed-world");
                }
                "target_bind" => {
                    assert!(
                        !destr && !open_world,
                        "target_bind updates session state without disk destruction"
                    );
                }
                "edit" => {
                    assert!(!destr && !open_world, "edit 必须为 destructiveHint: false");
                }
                "write" => {
                    assert!(
                        destr && !idemp && !open_world,
                        "write 必须为 destructiveHint: true 且 idempotentHint: false"
                    );
                }
                "bash" => {
                    assert!(
                        destr && open_world,
                        "bash must keep destructive + openWorld hints regardless of mode"
                    );
                }
                "job_start" => {
                    assert!(
                        destr && open_world,
                        "job_start must keep destructive + openWorld hints"
                    );
                }
                "file_transfer" | "job_kill" => {
                    assert!(
                        destr && !open_world,
                        "{name} must declare destructiveHint: true"
                    );
                }
                other => panic!("unexpected builtin tool: {other}"),
            }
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

    // 多段 edits 区间重叠与 edits[i] 失败优先命中多段专属提示，不被单段 old_string 分支抢占
    let overlap_err = unwrap_exec_response(Ok(json!({
        "ok": false,
        "error": "edits[0] 与 edits[1] 匹配的字节区间重叠（第 2 行与第 3 行），整批编辑已取消且未修改文件。"
    })))
    .unwrap_err();
    assert!(
        overlap_err.contains("Merge overlapping `edits` hunks"),
        "区间重叠应命中专属提示: {overlap_err}"
    );

    let hunk_err = unwrap_exec_response(Ok(json!({
        "ok": false,
        "error": "edits[1] 在 a.rs 中找不到 old_string，可能是缩进或空白差异"
    })))
    .unwrap_err();
    assert!(
        hunk_err.contains("failing `edits[i]` hunk"),
        "edits[i] 错误即使包含 old_string 也应优先命中多段提示: {hunk_err}"
    );
}

#[test]
fn ticket02_dynamic_required_target_id_schema_switches_by_targets_empty() {
    let cfg_path = std::env::temp_dir().join(format!(
        "nexus-tools-ticket02-schema-{}-{}.json",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let mut cfg = load_config_from_path(&cfg_path).unwrap();
    let _ = std::fs::remove_file(&cfg_path);

    let required_of = |tools: &[Value], name: &str| -> Vec<String> {
        tools
            .iter()
            .find(|t| t["name"].as_str() == Some(name))
            .and_then(|t| t["inputSchema"]["required"].as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let prop_desc_of = |tools: &[Value], tool_name: &str, prop: &str| -> String {
        tools
            .iter()
            .find(|t| t["name"].as_str() == Some(tool_name))
            .and_then(|t| t["inputSchema"]["properties"][prop]["description"].as_str())
            .unwrap_or("")
            .to_string()
    };

    // 1. targets 为空时所有工具 target_id / src_target_id / dst_target_id 均为可选
    cfg.targets.clear();
    let empty_tools = builtin_tool_definitions(&cfg);
    for name in ["read", "write", "edit", "bash", "glob", "grep", "job_start", "job_output", "job_kill"] {
        assert!(
            !required_of(&empty_tools, name).iter().any(|r| r == "target_id"),
            "targets 为空时 {name} 不应要求 target_id 必填"
        );
    }
    let ft_req_empty = required_of(&empty_tools, "file_transfer");
    assert!(!ft_req_empty.iter().any(|r| r == "src_target_id" || r == "dst_target_id"));

    // 2. targets 非空时 8 个目标路由工具动态必填，job_output / job_kill 豁免
    cfg.targets.insert(
        "prj_demo".to_string(),
        crate::config::TargetConfig {
            id: "prj_demo".to_string(),
            node_id: "local".to_string(),
            path: cfg.root.clone(),
            label: Some("演示仓库".to_string()),
        },
    );
    let non_empty_tools = builtin_tool_definitions(&cfg);
    for name in ["read", "write", "edit", "bash", "glob", "grep", "job_start"] {
        assert!(
            required_of(&non_empty_tools, name).iter().any(|r| r == "target_id"),
            "targets 非空时 {name} 应将 target_id 加入 required"
        );
        let desc = prop_desc_of(&non_empty_tools, name, "target_id");
        assert!(
            !desc.contains("省略则沿用"),
            "targets 非空时 {name}.target_id 描述不得保留误导性省略承诺: {desc}"
        );
        assert!(!desc.contains(". "), "{name}.target_id 描述不得包含裸句点加空格");
    }
    let ft_req = required_of(&non_empty_tools, "file_transfer");
    assert!(ft_req.iter().any(|r| r == "src_target_id"));
    assert!(ft_req.iter().any(|r| r == "dst_target_id"));
    for prop in ["src_target_id", "dst_target_id"] {
        let desc = prop_desc_of(&non_empty_tools, "file_transfer", prop);
        assert!(!desc.contains("省略则沿用"), "file_transfer.{prop} 描述不应承诺省略沿用: {desc}");
        assert!(!desc.contains(". "), "file_transfer.{prop} 描述不得包含裸句点加空格");
    }
    for name in ["job_output", "job_kill"] {
        assert!(
            !required_of(&non_empty_tools, name).iter().any(|r| r == "target_id"),
            "targets 非空时 {name} 应保持 target_id 可选"
        );
        let desc = prop_desc_of(&non_empty_tools, name, "target_id");
        assert!(desc.contains("可选"), "{name}.target_id 应保留可选描述: {desc}");
    }
}

#[test]
fn builtin_tool_schemas_advertise_default_target_unless_require_target_binding() {
    let cfg_path = std::env::temp_dir().join(format!(
        "nexus-tools-default-schema-test-{}-{}.json",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let mut cfg = load_config_from_path(&cfg_path).unwrap();
    let _ = std::fs::remove_file(&cfg_path);

    cfg.targets.insert(
        "prj_demo".to_string(),
        crate::config::TargetConfig {
            id: "prj_demo".to_string(),
            node_id: "local".to_string(),
            path: cfg.root.clone(),
            label: Some("演示仓库".to_string()),
        },
    );

    let prop_desc_of = |tools: &[Value], tool_name: &str, prop: &str| -> String {
        tools
            .iter()
            .find(|t| t["name"].as_str() == Some(tool_name))
            .and_then(|t| t["inputSchema"]["properties"][prop]["description"].as_str())
            .unwrap_or("")
            .to_string()
    };

    // 1. requireTargetBinding != true 时，8 个必填目标工具参数描述应提示可传 "default" 访问默认工作区
    cfg.require_target_binding = Some(false);
    let tools_allow = builtin_tool_definitions(&cfg);
    for name in ["read", "write", "edit", "bash", "glob", "grep", "job_start"] {
        let desc = prop_desc_of(&tools_allow, name, "target_id");
        assert!(
            desc.contains("\"default\"") && desc.contains("默认工作区"),
            "{name}.target_id 应提示可传 \"default\" 访问默认工作区: {desc}"
        );
        assert!(!desc.contains(". "), "{name}.target_id 不得含裸句点加空格: {desc}");
    }
    for prop in ["src_target_id", "dst_target_id"] {
        let desc = prop_desc_of(&tools_allow, "file_transfer", prop);
        assert!(
            desc.contains("\"default\"") && desc.contains("默认工作区"),
            "file_transfer.{prop} 应提示可传 \"default\" 访问默认工作区: {desc}"
        );
        assert!(!desc.contains(". "), "file_transfer.{prop} 不得含裸句点加空格: {desc}");
    }
    let tb_allow_desc = prop_desc_of(&tools_allow, "target_bind", "target_id");
    assert!(
        tb_allow_desc.contains("\"default\"") && tb_allow_desc.contains("默认工作区"),
        "requireTargetBinding!=true 时 target_bind.target_id 应提示可传 \"default\" 绑定默认工作区: {tb_allow_desc}"
    );
    assert!(!tb_allow_desc.contains(". "), "target_bind.target_id 不得含裸句点加空格: {tb_allow_desc}");

    // 2. requireTargetBinding == true 时，8 个必填目标工具参数描述不应展示 default
    cfg.require_target_binding = Some(true);
    let tools_strict = builtin_tool_definitions(&cfg);
    for name in ["read", "write", "edit", "bash", "glob", "grep", "job_start"] {
        let desc = prop_desc_of(&tools_strict, name, "target_id");
        assert!(
            !desc.to_ascii_lowercase().contains("default"),
            "requireTargetBinding=true 时 {name}.target_id 不应展示 default: {desc}"
        );
    }
    for prop in ["src_target_id", "dst_target_id"] {
        let desc = prop_desc_of(&tools_strict, "file_transfer", prop);
        assert!(
            !desc.to_ascii_lowercase().contains("default"),
            "requireTargetBinding=true 时 file_transfer.{prop} 不应展示 default: {desc}"
        );
    }
    let tb_strict_desc = prop_desc_of(&tools_strict, "target_bind", "target_id");
    assert!(
        !tb_strict_desc.to_ascii_lowercase().contains("default"),
        "requireTargetBinding=true 时 target_bind.target_id 不应展示 default: {tb_strict_desc}"
    );
}
