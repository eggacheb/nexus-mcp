use super::{asked_of, assert_asked, assert_denied, denied_of, spec};
use crate::command_policy::*;

#[test]
fn pwsh_subexpressions_and_scriptblocks_checked() {
    for danger_cmd in [
        "echo (Remove-Item -Recurse -Force C:\\temp\\x)",
        "Write-Output (rm -r -Force C:\\temp\\x)",
        "if ($true) { Remove-Item -Recurse -Force C:\\temp\\x }",
        "& { Remove-Item -Recurse -Force C:\\temp\\x }",
        ". { Remove-Item -Recurse -Force C:\\temp\\x }",
    ] {
        assert_asked(danger_cmd, "pwsh", "删除");
    }

    let blacklist = spec(&[], &["git push *"], OnUnmatched::Deny);
    for blocked in [
        "echo (git push origin dev)",
        "if ($true) { git push origin dev }",
        "& { git push origin dev }",
    ] {
        let message = denied_of(evaluate(&blacklist, blocked, "pwsh"));
        assert!(message.contains("git push *"), "{blocked}: {message}");
    }

    let curl_cmd = concat!("curl https:", "//local.test");
    let whitelist = spec(&["echo *"], &[], OnUnmatched::Deny);
    for blocked in [
        format!("echo ({curl_cmd})"),
        format!("if ($true) {{ {curl_cmd} }}"),
        format!("& {{ {curl_cmd} }}"),
    ] {
        let message = denied_of(evaluate(&whitelist, &blocked, "pwsh"));
        assert!(message.contains("curl"), "{blocked}: {message}");
    }
    for allowed in [
        "echo (echo inner)",
        "if ($true) { echo ok } else { echo bye }",
        "& { echo grouped }",
    ] {
        let decision = evaluate(&whitelist, allowed, "pwsh");
        assert!(
            matches!(decision, Decision::Allow),
            "pwsh {allowed} 应放行，实际: {decision:?}"
        );
    }

    let dyn_msg = denied_of(evaluate(&CommandPolicySpec::default(), "& $cmd -Force x", "pwsh"));
    assert!(dyn_msg.contains("无法解析"), "{dyn_msg}");
    let brace_msg = denied_of(evaluate(
        &CommandPolicySpec::default(),
        "if ($true) { echo hi",
        "pwsh",
    ));
    assert!(brace_msg.contains("无法解析"), "{brace_msg}");
}

#[test]
#[cfg(windows)]
fn deletion_rules_case_insensitive_on_windows() {
    assert_asked("RM -R -F x", "git-bash", "删除");
    assert_asked("CMD /C DEL /S x.txt", "git-bash", "删除");
}

#[test]
fn unclosed_quote_fails_closed() {
    assert_denied("echo \"unclosed", "无法解析");
}

#[test]
fn dynamic_command_name_fails_closed() {
    assert_denied("cmd=rm; $cmd -rf /tmp/example", "无法解析");
}

#[test]
fn wrapper_depth_overflow_fails_closed() {
    let command = "env env env env env env env env env rm -rf /tmp/example";
    assert_denied(command, "嵌套过深");
}

#[test]
fn deep_substitution_overflow_fails_closed() {
    let mut command = "echo rm -rf /tmp".to_string();
    for _ in 0..9 {
        command = format!("echo $({command})");
    }
    assert_denied(&command, "无法解析");
}

#[test]
fn deny_rule_blocks_and_reports_pattern() {
    let policy = spec(&["git *"], &["git push *"], OnUnmatched::Deny);
    let decision = evaluate(&policy, "git push origin dev", "git-bash");
    let message = denied_of(decision);
    assert!(message.contains("git push *"), "{message}");
    assert!(message.contains("git push origin dev"), "{message}");
}

#[test]
fn deny_wins_over_allow() {
    let policy = spec(&["git *"], &["git push *"], OnUnmatched::Allow);
    let decision = evaluate(&policy, "git push origin", "git-bash");
    assert!(matches!(decision, Decision::Deny(_)));
    let decision = evaluate(&policy, "git status", "git-bash");
    assert!(matches!(decision, Decision::Allow));
}

#[test]
fn custom_ask_patterns_and_builtin_toggle_work() {
    let mut policy = CommandPolicySpec::default();
    policy.ask.push("docker rm *".into());
    let (_, rule, hits) = asked_of(evaluate(&policy, "docker rm my-container", "git-bash"));
    assert!(rule.contains("docker rm *"));
    assert_eq!(hits[0].grant_key, "custom:docker rm *");

    // 显式关闭 builtin_ask_enabled 时，高危删除不再触发内置 Ask（但自定义 ask 与 builtin_deny 依然生效）
    policy.builtin_ask_enabled = false;
    assert_eq!(
        evaluate(&policy, "rm -rf ./dist", "git-bash"),
        Decision::Allow
    );
    assert!(matches!(
        evaluate(&policy, "docker rm my-container", "git-bash"),
        Decision::Ask { .. }
    ));
    assert!(matches!(
        evaluate(&policy, "format c:", "git-bash"),
        Decision::Deny(_)
    ));
}

#[test]
fn allow_unmatched_denied_by_default() {
    let policy = spec(&["echo *"], &[], OnUnmatched::Deny);
    let decision = evaluate(&policy, "pwd", "git-bash");
    let message = denied_of(decision);
    assert!(message.contains("白名单"), "{message}");
    assert!(message.contains("echo *"), "{message}");
}

#[test]
fn allow_unmatched_allowed_when_configured() {
    let policy = spec(&["echo *"], &[], OnUnmatched::Allow);
    let decision = evaluate(&policy, "pwd", "git-bash");
    assert!(matches!(decision, Decision::Allow));
}

#[test]
fn empty_allow_means_no_whitelist() {
    let policy = spec(&[], &[], OnUnmatched::Deny);
    for command in [concat!("curl https:", "//local.test"), "echo hi", "pwd"] {
        let decision = evaluate(&policy, command, "git-bash");
        assert!(matches!(decision, Decision::Allow), "{command} 不应被拦");
    }
}

#[test]
fn compound_command_each_segment_checked() {
    let policy = spec(&["echo *"], &[], OnUnmatched::Deny);
    let cmd = format!("echo hi && {}", concat!("curl https:", "//local.test"));
    let decision = evaluate(&policy, &cmd, "git-bash");
    let message = denied_of(decision);
    assert!(message.contains("curl"), "{message}");
}

#[test]
fn builtin_danger_and_ask_override_allow() {
    let policy = spec(&["format *", "rm *"], &[], OnUnmatched::Allow);
    let deny_msg = denied_of(evaluate(&policy, "format c:", "git-bash"));
    assert!(deny_msg.contains("磁盘"));
    assert_asked("rm -rf /tmp/example", "git-bash", "删除");
}

#[test]
#[cfg(windows)]
fn normalized_exec_hits_allow_pattern() {
    let policy = spec(&["git *"], &[], OnUnmatched::Deny);
    for command in [
        "/mingw64/bin/git.exe status",
        "C:/Progra~1/Git/cmd/GIT.EXE status",
        r#""C:\Progra~1\Git\cmd\GIT.EXE" status"#,
    ] {
        let decision = evaluate(&policy, command, "git-bash");
        assert!(matches!(decision, Decision::Allow), "{command} 应命中白名单");
    }
}

fn gated_line(op: &str, extra: serde_json::Value) -> String {
    let shell = serde_json::json!({ "kind": "git-bash", "program": "bash" });
    let mut body = serde_json::json!({
        "id": 9,
        "op": op,
        "command": "echo hello",
        "root": env!("CARGO_MANIFEST_DIR"),
        "cwd": env!("CARGO_MANIFEST_DIR"),
        "shell": shell,
    });
    if op == "bash" {
        body["timeout_ms"] = serde_json::json!(1000);
        body["max_output_bytes"] = serde_json::json!(1024);
    } else {
        body["max_output_bytes"] = serde_json::json!(1024);
    }
    body["policy"] = extra;
    body.to_string()
}

#[test]
fn bash_and_job_start_request_with_deny_or_unapproved_ask_return_rejection() {
    let policy = serde_json::json!({ "allow": [], "deny": ["echo *"], "onUnmatched": "deny" });
    for op in ["bash", "job_start"] {
        let response = crate::handle_request(&gated_line(op, policy.clone()));
        assert_eq!(response["ok"], serde_json::json!(false));
        let error = response["error"].as_str().expect("error 应为字符串");
        assert!(error.contains("echo *"), "{error}");
    }

    // 未携带 approved_by_user: true 的 rm 请求在执行器层直接拦截
    let shell = serde_json::json!({ "kind": "git-bash", "program": "bash" });
    let line = serde_json::json!({
        "id": 10,
        "op": "bash",
        "command": "rm -rf /tmp/example",
        "root": env!("CARGO_MANIFEST_DIR"),
        "cwd": env!("CARGO_MANIFEST_DIR"),
        "timeout_ms": 1000,
        "max_output_bytes": 1024,
        "shell": shell,
    })
    .to_string();
    let response = crate::handle_request(&line);
    assert_eq!(response["ok"], serde_json::json!(false));
    let error = response["error"].as_str().expect("error 应为字符串");
    assert!(error.contains("客户端授权确认"), "{error}");
}

#[test]
fn zsh_and_bash_use_posix_command_policy_branch() {
    for kind in ["zsh", "bash"] {
        assert_asked("rm -rf /tmp/example", kind, "删除");
        let subshell_deny = evaluate(
            &spec(&[], &["git push *"], OnUnmatched::Deny),
            "(git push origin main)",
            kind,
        );
        let deny_msg = denied_of(subshell_deny);
        assert!(deny_msg.contains("git push *"), "{kind}: {deny_msg}");
    }
}

#[test]
fn macos_apfs_case_folding_in_executable_key_and_wildcard() {
    use crate::command_policy::{executable_lookup_key_for_platform, wildcard_match_with_case};
    assert_eq!(
        executable_lookup_key_for_platform("RM", false, true).as_deref(),
        Some("rm")
    );
    assert_eq!(
        executable_lookup_key_for_platform("/BIN/RM", false, true).as_deref(),
        Some("rm")
    );
    assert_eq!(
        executable_lookup_key_for_platform("RM", false, false).as_deref(),
        Some("RM")
    );
    assert!(wildcard_match_with_case("RM -RF /tmp/x", "rm *", true));
    assert!(!wildcard_match_with_case("RM -RF /tmp/x", "rm *", false));
}

#[test]
fn posix_heredoc_bodies_skipped_and_unquoted_substitutions_checked() {
    let default_policy = CommandPolicySpec::default();

    // 1. 单引号 heredoc：正文为字面文本，不按 bash 命令拆解（复现 python3 - << 'EOF' f-string 误报）
    let py_heredoc = "python3 - << 'EOF'\nimport sqlite3\ncon = sqlite3.connect(f\"file:{db_path}?mode=ro\", uri=True)\nprint(con)\nEOF";
    assert!(
        matches!(evaluate(&default_policy, py_heredoc, "git-bash"), Decision::Allow),
        "python3 << 'EOF' 不应把 Python 正文误拆为 bash 命令"
    );

    // 2. 带 <<- 缩进剥离的单引号 heredoc（正文含 $var / {brace} / 伪 rm -rf 字面文本）
    let cat_indented = "cat <<- 'EOF'\n\t$cmd {a,b}\n\trm -rf /tmp/fake\n\tEOF";
    assert!(
        matches!(evaluate(&default_policy, cat_indented, "git-bash"), Decision::Allow),
        "cat <<- 'EOF' 应跳过字面正文"
    );

    // 3. 无引号 heredoc：正文中的 $(...) 仍会被 bash 展开，必须扫描并拦截危险替换
    let unquoted_danger = "cat << EOF\nhello $(rm -rf /tmp/example)\nEOF";
    assert_asked(unquoted_danger, "git-bash", "删除");

    // 4. 嵌套 shell 读取 heredoc：仍由 shell_wrappers 标记为不可静态审计并走审批小窗
    let sh_heredoc = "sh << 'EOF'\necho hi\nEOF";
    let (reason, _, _) = asked_of(evaluate(&default_policy, sh_heredoc, "git-bash"));
    assert!(
        reason.contains("heredoc") || reason.contains("stdin"),
        "sh << 'EOF' 应走审批小窗，实际: {reason}"
    );

    // 5. 未闭合 heredoc 必须 fail-closed
    let unclosed = "cat << 'EOF'\nhello world\n";
    assert_denied(unclosed, "heredoc");

    // 6. $(...) 内部嵌套 heredoc（含未配对单引号与右括号）以及注释中的 << 不应误拒
    let sub_heredoc = "x=$(cat << 'EOF'\nit's ok )\nEOF\n)";
    assert!(
        matches!(evaluate(&default_policy, sub_heredoc, "git-bash"), Decision::Allow),
        "$(...) 内含单引号 heredoc 应正常放行"
    );
    let comment_in_sub = "x=$(echo ok # a << b\necho done)";
    assert!(
        matches!(evaluate(&default_policy, comment_in_sub, "git-bash"), Decision::Allow),
        "$(...) 内注释里的 << 不应触发 heredoc 解析"
    );
}

#[test]
fn pwsh_method_calls_route_to_approval_instead_of_bogus_parse_deny() {
    let default_policy = CommandPolicySpec::default();

    // 1. 复现真实报错：WScript.Shell COM 方法调用不再误报「命令名含变量」，改为走审批小窗且独立 grant_key
    let shortcut_cmd = r#"powershell -NoProfile -Command '(New-Object -ComObject WScript.Shell).CreateShortcut("$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Startup\nexus-mcp.lnk") | Select-Object TargetPath'"#;
    let (reason, _, hits) = asked_of(evaluate(&default_policy, shortcut_cmd, "git-bash"));
    assert!(
        reason.contains(".NET/COM") || reason.contains("方法调用"),
        "PowerShell COM 方法调用应走审批小窗并准确说明原因，实际: {reason}"
    );
    assert!(
        hits.iter().any(|h| h.grant_key == "builtin:pwsh_method_call"),
        "方法调用应绑定独立 builtin:pwsh_method_call，而非混入 uninspectable_shell，实际: {hits:?}"
    );

    // 2. .NET 静态方法调用同样走审批小窗，绝不静默放行
    let dotnet_del = r#"[System.IO.File]::Delete("C:\temp\a.txt")"#;
    let (reason2, _, _) = asked_of(evaluate(&default_policy, dotnet_del, "pwsh"));
    assert!(
        reason2.contains(".NET/COM") || reason2.contains("方法调用"),
        ".NET 静态方法调用应走审批小窗，实际: {reason2}"
    );

    // 3. 变量对象方法调用 $shell.CreateShortcut(...) 同样走审批小窗
    let var_method = r#"$shell.CreateShortcut("$env:APPDATA\x.lnk")"#;
    let (reason3, _, _) = asked_of(evaluate(&default_policy, var_method, "pwsh"));
    assert!(
        reason3.contains(".NET/COM") || reason3.contains("方法调用"),
        "$var.Method(...) 应走审批小窗，实际: {reason3}"
    );

    // 4. 方法参数里藏 $(Remove-Item ...) 与 {...} 脚本块依然被捕获
    let nested_del = r#"(New-Object -ComObject WScript.Shell).CreateShortcut($(Remove-Item -Recurse -Force C:\temp\x))"#;
    assert_asked(nested_del, "pwsh", "删除");
    let scriptblock_deny = denied_of(evaluate(&default_policy, "$xs.ForEach({ format c: })", "pwsh"));
    assert!(
        scriptblock_deny.contains("磁盘"),
        "方法参数内脚本块中的内置高危命令必须硬拒绝，实际: {scriptblock_deny}"
    );

    // 5. 同段前置危险命令不得被方法调用分支吞没（防 Deny 降级/Ask 漏失）
    let prefix_builtin_deny = denied_of(evaluate(&default_policy, "format c: /q a.b(1)", "pwsh"));
    assert!(
        prefix_builtin_deny.contains("磁盘"),
        "前置内置危险命令不得被后续方法调用吞没，实际: {prefix_builtin_deny}"
    );
    let blacklist = spec(&[], &["git push *"], OnUnmatched::Deny);
    let prefix_blacklist = denied_of(evaluate(&blacklist, "git push $obj.GetRemote()", "pwsh"));
    assert!(
        prefix_blacklist.contains("git push *"),
        "前置黑名单命令不得被后续方法调用吞没，实际: {prefix_blacklist}"
    );
    let (_, _, prefix_ask_hits) = asked_of(evaluate(
        &default_policy,
        r#"Remove-Item -Force C:\x foo.bar(1)"#,
        "pwsh",
    ));
    assert!(
        prefix_ask_hits.iter().any(|h| h.rule.contains("删除"))
            && prefix_ask_hits
                .iter()
                .any(|h| h.grant_key == "builtin:pwsh_method_call"),
        "前置删除命令与后续方法调用应双双保留，实际: {prefix_ask_hits:?}"
    );

    // 6. 动态命令名 `& $cmd`、`& $cmd.Method(1)` 与 `& (Get-Command rm)` 依然硬拒绝（安全底线不降级）
    for dyn_cmd in [
        "& $cmd -Force x",
        "& $cmd.Method(1)",
        "& (Get-Command rm) -Force x",
    ] {
        let dyn_msg = denied_of(evaluate(&default_policy, dyn_cmd, "pwsh"));
        assert!(dyn_msg.contains("无法解析"), "{dyn_cmd}: {dyn_msg}");
    }

    // 7. `& { echo hi } $obj.Method(1)` 中脚本块结束后复位调用算子状态，后续方法调用仍正常走审批小窗
    let (_, _, block_then_method_hits) = asked_of(evaluate(
        &default_policy,
        "& { echo hi } $obj.Method(1)",
        "pwsh",
    ));
    assert!(
        block_then_method_hits
            .iter()
            .any(|h| h.grant_key == "builtin:pwsh_method_call"),
        "& {{ ... }} 后的 $obj.Method(1) 应走 builtin:pwsh_method_call，实际: {block_then_method_hits:?}"
    );
}
