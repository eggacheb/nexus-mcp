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
    assert_asked("CMD /C DEL /F x.txt", "git-bash", "删除");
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

    // 显式关闭 builtin_ask_enabled 时，rm 不再触发内置 Ask（但自定义 ask 与 builtin_deny 依然生效）
    policy.builtin_ask_enabled = false;
    assert_eq!(
        evaluate(&policy, "rm temp.txt", "git-bash"),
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
