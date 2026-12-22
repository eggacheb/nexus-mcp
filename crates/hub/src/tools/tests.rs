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
            if name == "grep" {
                assert_eq!(
                    tool["inputSchema"]["properties"]["context"]["maximum"].as_u64(),
                    Some(50),
                    "grep.context.maximum 应提升至 50"
                );
                let ctx_desc = tool["inputSchema"]["properties"]["context"]["description"]
                    .as_str()
                    .unwrap_or("");
                assert!(
                    ctx_desc.contains("0-50"),
                    "grep.context.description 应写明 0-50: {ctx_desc}"
                );
            }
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

    let edit_err = unwrap_exec_response(
        "edit",
        Ok(json!({
            "ok": false,
            "error": "未在文件中找到匹配的 old_string"
        })),
    )
    .unwrap_err();
    assert!(edit_err.contains("Hint: Call `read`"));

    // 多段 edits 区间重叠与 edits[i] 失败优先命中多段专属提示，不被单段 old_string 分支抢占
    let overlap_err = unwrap_exec_response(
        "edit",
        Ok(json!({
            "ok": false,
            "error": "edits[0] 与 edits[1] 匹配的字节区间重叠（第 2 行与第 3 行），整批编辑已取消且未修改文件。"
        })),
    )
    .unwrap_err();
    assert!(
        overlap_err.contains("Merge overlapping `edits` hunks"),
        "区间重叠应命中专属提示: {overlap_err}"
    );

    let hunk_err = unwrap_exec_response(
        "edit",
        Ok(json!({
            "ok": false,
            "error": "edits[1] 在 a.rs 中找不到 old_string，可能是缩进或空白差异"
        })),
    )
    .unwrap_err();
    assert!(
        hunk_err.contains("failing `edits[i]` hunk"),
        "edits[i] 错误即使包含 old_string 也应优先命中多段提示: {hunk_err}"
    );

    // 真实执行层沙箱越界文案（"路径越界" / "超出根目录"）必须稳定附带 target_bind / target_id 切换提示
    for (tool, err_text) in [
        (
            "read",
            "路径越界，拒绝访问: D:/other/a.rs（实际指向 D:\\other\\a.rs，超出根目录 D:\\repo）",
        ),
        ("edit", "路径超出根目录 D:/repo"),
        ("read", "节点本地路径白名单拒绝访问目标路径: /etc/passwd"),
    ] {
        let escape_err = unwrap_exec_response(
            tool,
            Ok(json!({
                "ok": false,
                "error": err_text
            })),
        )
        .unwrap_err();
        assert!(
            escape_err.contains("switch targets using `target_bind`"),
            "{tool} 执行层真实越界报错应附带 target_bind 切换提示: {escape_err}"
        );
    }

    // read / grep / edit / bash 访问含 "job" 子串的缺失路径（如 crates/executor/src/jobs.rs）时，绝不能误触发 job_output 提示
    for (tool, err_text) in [
        ("read", "文件或目录不存在: crates/executor/src/jobs.rs"),
        ("edit", "文件不存在: crates/executor/src/jobs.rs"),
        ("grep", "搜索起点不存在: crates/executor/src/jobs.rs"),
        ("bash", "执行目录不存在或不是目录: crates/executor/src/jobs"),
    ] {
        let jobs_path_err = unwrap_exec_response(
            tool,
            Ok(json!({
                "ok": false,
                "error": err_text
            })),
        )
        .unwrap_err();
        assert!(
            !jobs_path_err.contains("Call `job_output`") && jobs_path_err.contains("Use `glob`"),
            "{tool} 访问含 job 子串的文件路径报错不得误触发后台任务提示: {jobs_path_err}"
        );
    }

    // 真正的 job_output / job_kill 缺失任务仍正常触发无参 job_output 提示
    for tool in ["job_output", "job_kill"] {
        let missing_job_err = unwrap_exec_response(
            tool,
            Ok(json!({
                "ok": false,
                "error": "后台任务不存在: job-999"
            })),
        )
        .unwrap_err();
        assert!(
            missing_job_err.contains("Call `job_output` without `job_id`"),
            "{tool} 任务不存在应附带无参 job_output 提示: {missing_job_err}"
        );
    }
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

#[test]
fn v4_t05_schemas_and_instructions_advertise_scoped_target_handle_without_ascii_periods() {
    let cfg_path = std::env::temp_dir().join(format!(
        "nexus-tools-v4-t05-schema-{}-{}.json",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let mut cfg = load_config_from_path(&cfg_path).unwrap();
    let _ = std::fs::remove_file(&cfg_path);

    let instructions = crate::mcp::MCP_SERVER_INSTRUCTIONS;
    assert_no_independent_ascii_period("MCP_SERVER_INSTRUCTIONS", instructions);
    assert!(
        instructions.contains("#<角色名>"),
        "MCP_SERVER_INSTRUCTIONS 应引导子代理使用 #<角色名> 复合目标句柄: {instructions}"
    );

    let prop_desc_of = |tools: &[Value], tool_name: &str, prop: &str| -> String {
        tools
            .iter()
            .find(|t| t["name"].as_str() == Some(tool_name))
            .and_then(|t| t["inputSchema"]["properties"][prop]["description"].as_str())
            .unwrap_or("")
            .to_string()
    };

    // 1. targets 为空模式
    cfg.targets.clear();
    let empty_tools = builtin_tool_definitions(&cfg);
    for name in [
        "read",
        "write",
        "edit",
        "bash",
        "glob",
        "grep",
        "job_start",
        "job_output",
        "job_kill",
        "target_bind",
    ] {
        let desc = prop_desc_of(&empty_tools, name, "target_id");
        assert!(
            desc.contains("#<角色名>"),
            "targets 为空时 {name}.target_id 描述应补充 #<角色名> 用法: {desc}"
        );
    }
    for prop in ["src_target_id", "dst_target_id"] {
        let desc = prop_desc_of(&empty_tools, "file_transfer", prop);
        assert!(
            desc.contains("#<角色名>"),
            "targets 为空时 file_transfer.{prop} 描述应补充 #<角色名> 用法: {desc}"
        );
    }

    // 2. targets 非空且测试 requireTargetBinding = false / true 两种分支
    cfg.targets.insert(
        "prj_demo".to_string(),
        crate::config::TargetConfig {
            id: "prj_demo".to_string(),
            node_id: "local".to_string(),
            path: cfg.root.clone(),
            label: Some("演示仓库".to_string()),
        },
    );
    for strict in [false, true] {
        cfg.require_target_binding = Some(strict);
        let tools = builtin_tool_definitions(&cfg);
        for name in [
            "read",
            "write",
            "edit",
            "bash",
            "glob",
            "grep",
            "job_start",
            "job_output",
            "job_kill",
            "target_bind",
        ] {
            let desc = prop_desc_of(&tools, name, "target_id");
            assert!(
                desc.contains("#<角色名>"),
                "strict={strict} 时 {name}.target_id 描述应补充 #<角色名> 用法: {desc}"
            );
        }
        for prop in ["src_target_id", "dst_target_id"] {
            let desc = prop_desc_of(&tools, "file_transfer", prop);
            assert!(
                desc.contains("#<角色名>"),
                "strict={strict} 时 file_transfer.{prop} 描述应补充 #<角色名> 用法: {desc}"
            );
        }
    }
}

#[test]
fn v4_t05_scoped_target_handle_parser_enforces_anchors_control_chars_and_dual_ft_consistency() {
    use crate::sessions::{
        ExplicitParentAnchor, MAX_AGENT_ROLE_CHARS, parse_file_transfer_target_handles,
        parse_optional_target_arg,
    };

    assert_eq!(parse_optional_target_arg(None).unwrap(), None);
    assert_eq!(parse_optional_target_arg(Some("")).unwrap(), None);
    assert_eq!(parse_optional_target_arg(Some("   ")).unwrap(), None);

    // 标准形态、含斜杠或额外 # 的角色名、超长截断
    let p1 = parse_optional_target_arg(Some("prj_l7nbzmpk#UI/UX Reviewer #2"))
        .unwrap()
        .unwrap();
    assert_eq!(p1.base_target, "prj_l7nbzmpk");
    let sc1 = p1.subagent_scope.unwrap();
    assert_eq!(sc1.parent_anchor, None);
    assert_eq!(sc1.agent_role, "UI/UX Reviewer #2");

    let long_role = "审".repeat(MAX_AGENT_ROLE_CHARS + 25);
    let p_long = parse_optional_target_arg(Some(&format!("default#{long_role}")))
        .unwrap()
        .unwrap();
    assert_eq!(p_long.base_target, "default");
    assert_eq!(
        p_long.subagent_scope.unwrap().agent_role.chars().count(),
        MAX_AGENT_ROLE_CHARS
    );

    // 显式父锚点：c_<16..32 lower hex>/<role> 与 sid:<8..64 non-space>/<role>
    let p_chat =
        parse_optional_target_arg(Some("prj_l7nbzmpk#c_aecfecb752a0dc56/UI/UX Reviewer"))
            .unwrap()
            .unwrap();
    let sc_chat = p_chat.subagent_scope.unwrap();
    assert_eq!(
        sc_chat.parent_anchor,
        Some(ExplicitParentAnchor::WebChatHex(
            "aecfecb752a0dc56".to_string()
        ))
    );
    assert_eq!(sc_chat.agent_role, "UI/UX Reviewer");

    let p_sid = parse_optional_target_arg(Some("prj_l7nbzmpk#sid:12345678-abcd/Standards-2"))
        .unwrap()
        .unwrap();
    let sc_sid = p_sid.subagent_scope.unwrap();
    assert_eq!(
        sc_sid.parent_anchor,
        Some(ExplicitParentAnchor::SessionIdPrefix(
            "12345678-abcd".to_string()
        ))
    );
    assert_eq!(sc_sid.agent_role, "Standards-2");

    // 畸形输入与控制字符拒绝
    for bad in [
        "#Spec-1",
        "   #Spec-1",
        "prj_l7nbzmpk#",
        "prj_l7nbzmpk#   ",
        "prj_l7nbzmpk#c_aecfecb752a0dc56/",
        "prj_l7nbzmpk#c_aecfecb752a0dc56/   ",
        "prj_l7nbzmpk#sid:12345678/",
        "prj_l7nbzmpk#sid:12345678/   ",
        "prj_l7nbzmpk\n#Spec-1",
        "prj_l7nbzmpk#Spec\t1",
        "prj_l7nbzmpk#Spec\r1",
        "prj_l7nbzmpk\0",
    ] {
        assert!(
            parse_optional_target_arg(Some(bad)).is_err(),
            "畸形句柄 {bad:?} 必须报错拒绝"
        );
    }

    // file_transfer 双端一致性校验
    let ft_same = parse_file_transfer_target_handles(
        Some("prj_a#c_aecfecb752a0dc56/Worker"),
        Some("prj_b#c_aecfecb752a0dc56/Worker"),
    )
    .unwrap();
    assert_eq!(
        ft_same.subagent_scope.unwrap().agent_role,
        "Worker"
    );

    assert!(
        parse_file_transfer_target_handles(Some("prj_a#Spec-1"), Some("prj_b#Spec-2")).is_err(),
        "双端角色不一致必须拒绝"
    );
    assert!(
        parse_file_transfer_target_handles(
            Some("prj_a#c_aecfecb752a0dc56/Spec-1"),
            Some("prj_b#Spec-1"),
        )
        .is_err(),
        "双端父锚点不一致必须拒绝"
    );
}

#[test]
fn named_targets_disambiguate_default_root_and_forbid_repeating_target_dir_prefix() {
    let cfg_path = std::env::temp_dir().join(format!(
        "nexus-tools-relprefix-schema-{}-{}.json",
        std::process::id(),
        crate::oauth::now_ms()
    ));
    let mut cfg = load_config_from_path(&cfg_path).unwrap();
    let _ = std::fs::remove_file(&cfg_path);
    cfg.root = "D:/code/Nexus".to_string();

    let tool_desc_of = |tools: &[Value], tool_name: &str| -> String {
        tools
            .iter()
            .find(|t| t["name"].as_str() == Some(tool_name))
            .and_then(|t| t["description"].as_str())
            .unwrap_or("")
            .to_string()
    };
    let prop_desc_of = |tools: &[Value], tool_name: &str, prop: &str| -> String {
        tools
            .iter()
            .find(|t| t["name"].as_str() == Some(tool_name))
            .and_then(|t| t["inputSchema"]["properties"][prop]["description"].as_str())
            .unwrap_or("")
            .to_string()
    };

    // 1. targets 为空时保持单根极简提示
    cfg.targets.clear();
    let empty_tools = builtin_tool_definitions(&cfg);
    for name in ["read", "bash", "job_start"] {
        let desc = tool_desc_of(&empty_tools, name);
        assert!(desc.contains("（沙箱根：D:/code/Nexus｜"), "{name}: {desc}");
        assert!(!desc.contains("勿重复拼接目标目录名"), "{name}: {desc}");
    }
    assert!(
        !prop_desc_of(&empty_tools, "read", "path").contains("勿重复拼接目标目录名"),
        "targets 为空时 read.path 不应出现多目标防重前缀提示"
    );

    // 2. targets 非空时明确区分默认工作区沙箱根与命名 target_id 自身沙箱根，且无独立裸 ASCII 句点
    cfg.targets.insert(
        "prj_l7nbzmpk".to_string(),
        crate::config::TargetConfig {
            id: "prj_l7nbzmpk".to_string(),
            node_id: "local".to_string(),
            path: "D:/code/Nexus/nexus-mcp-pr1".to_string(),
            label: Some("nexus-mcp-pr1".to_string()),
        },
    );
    for strict in [false, true] {
        cfg.require_target_binding = Some(strict);
        let tools = builtin_tool_definitions(&cfg);
        for name in ["read", "bash", "job_start"] {
            let desc = tool_desc_of(&tools, name);
            assert!(
                desc.contains("默认工作区沙箱根：D:/code/Nexus")
                    && desc.contains("传入命名 target_id 时按该工作目标自身沙箱根解析相对路径，勿重复拼接目标目录名"),
                "strict={strict} 时 {name} description 应写清默认工作区沙箱根与命名目标相对路径规则: {desc}"
            );
            assert_no_independent_ascii_period(&format!("{name}.description"), &desc);
        }
        for (name, prop) in [
            ("read", "path"),
            ("write", "path"),
            ("edit", "path"),
            ("glob", "path"),
            ("grep", "path"),
            ("bash", "cwd"),
            ("job_start", "cwd"),
            ("file_transfer", "src_path"),
            ("file_transfer", "dst_path"),
        ] {
            let pdesc = prop_desc_of(&tools, name, prop);
            assert!(
                pdesc.contains("勿重复拼接目标目录名"),
                "strict={strict} 时 {name}.{prop} 应提醒勿重复拼接目标目录名: {pdesc}"
            );
            assert_no_independent_ascii_period(&format!("{name}.{prop}"), &pdesc);
        }
    }
}
