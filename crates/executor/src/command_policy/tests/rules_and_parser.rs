use crate::command_policy::*;
use super::{assert_blocked, denied_of, spec};

#[test]
fn pwsh_subexpressions_and_scriptblocks_checked() {
    // 1) 内置危险表：pwsh 非段首子表达式 (...)、控制流块与调用算子 & { ... }
    for danger_cmd in [
        "echo (Remove-Item -Recurse -Force C:\\temp\\x)",
        "Write-Output (rm -r -Force C:\\temp\\x)",
        "if ($true) { Remove-Item -Recurse -Force C:\\temp\\x }",
        "& { Remove-Item -Recurse -Force C:\\temp\\x }",
        ". { Remove-Item -Recurse -Force C:\\temp\\x }",
    ] {
        let decision = evaluate(&CommandPolicySpec::default(), danger_cmd, "pwsh");
        let message = denied_of(decision);
        assert!(
            message.contains("强制删除"),
            "pwsh 危险命令应被拦截: {danger_cmd} -> {message}"
        );
    }

    // 2) 黑名单：非段首子表达式与脚本块不得绕过
    let blacklist = spec(&[], &["git push *"], OnUnmatched::Deny);
    for blocked in [
        "echo (git push origin dev)",
        "if ($true) { git push origin dev }",
        "& { git push origin dev }",
    ] {
        let message = denied_of(evaluate(&blacklist, blocked, "pwsh"));
        assert!(message.contains("git push *"), "{blocked}: {message}");
    }

    // 3) 白名单：echo (curl ...) 与 if ($true) { curl ... } 被拒，合法 echo 子表达式与分支放行
    let whitelist = spec(&["echo *"], &[], OnUnmatched::Deny);
    for blocked in [
        "echo (curl https://example.com)",
        "if ($true) { curl https://example.com }",
        "& { curl https://example.com }",
    ] {
        let message = denied_of(evaluate(&whitelist, blocked, "pwsh"));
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

    // 4) pwsh 动态调用 & $cmd 与未闭合花括号按 fail-closed 拒绝
    let dyn_msg = denied_of(evaluate(&CommandPolicySpec::default(), "& $cmd -Force x", "pwsh"));
    assert!(dyn_msg.contains("无法解析"), "{dyn_msg}");
    let brace_msg = denied_of(evaluate(&CommandPolicySpec::default(), "if ($true) { echo hi", "pwsh"));
    assert!(brace_msg.contains("无法解析"), "{brace_msg}");
}

#[test]
#[cfg(windows)]
fn deletion_rules_case_insensitive_on_windows() {
    assert_blocked("RM -R -F x", "递归强制删除");
    assert_blocked("CMD /C DEL /F x.txt", "强制删除");
}

// ── fail-closed ──────────────────────────────────────────────────────────────

#[test]
fn unclosed_quote_fails_closed() {
    assert_blocked("echo \"unclosed", "无法解析");
}

#[test]
fn dynamic_command_name_fails_closed() {
    // 字面哲学看不见动态命令名（opencode 的 dynamic-command-name 同款处理）：
    // 首词是变量时无法判定将要执行什么，按 fail-closed 拒绝
    assert_blocked("cmd=rm; $cmd -rf /tmp/example", "无法解析");
}

#[test]
fn wrapper_depth_overflow_fails_closed() {
    let command = "env env env env env env env env env rm -rf /tmp/example";
    assert_blocked(command, "嵌套过深");
}

#[test]
fn deep_substitution_overflow_fails_closed() {
    // 9 层 $() 嵌套，超过 8 层上限按 fail-closed 拒绝
    let mut command = "echo rm -rf /tmp".to_string();
    for _ in 0..9 {
        command = format!("echo $({command})");
    }
    assert_blocked(&command, "无法解析");
}

// ── 白名单 / 黑名单 ───────────────────────────────────────────────────────────

#[test]
fn deny_rule_blocks_and_reports_pattern() {
    let policy = spec(&["git *"], &["git push *"], OnUnmatched::Deny);
    let decision = evaluate(&policy, "git push origin dev", "git-bash");
    let message = denied_of(decision);
    assert!(message.contains("git push *"), "应说明命中的黑名单规则: {message}");
    assert!(message.contains("git push origin dev"), "应包含被拦命令: {message}");
}

#[test]
fn deny_wins_over_allow() {
    let policy = spec(&["git *"], &["git push *"], OnUnmatched::Allow);
    let decision = evaluate(&policy, "git push origin", "git-bash");
    assert!(matches!(decision, Decision::Deny(_)));
    // 未命中黑名单的白名单命令照常放行
    let decision = evaluate(&policy, "git status", "git-bash");
    assert!(matches!(decision, Decision::Allow));
}

#[test]
fn allow_unmatched_denied_by_default() {
    let policy = spec(&["echo *"], &[], OnUnmatched::Deny);
    let decision = evaluate(&policy, "pwd", "git-bash");
    let message = denied_of(decision);
    assert!(message.contains("白名单"), "应说明未命中白名单: {message}");
    assert!(message.contains("echo *"), "应列出可用前缀: {message}");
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
    for command in ["curl https://example.com", "echo hi", "pwd"] {
        let decision = evaluate(&policy, command, "git-bash");
        assert!(matches!(decision, Decision::Allow), "{command} 不应被拦");
    }
}

#[test]
fn compound_command_each_segment_checked() {
    let policy = spec(&["echo *"], &[], OnUnmatched::Deny);
    let decision = evaluate(&policy, "echo hi && curl https://example.com", "git-bash");
    let message = denied_of(decision);
    assert!(message.contains("curl"), "应指出未命中的子命令: {message}");
}

#[test]
fn builtin_danger_overrides_allow() {
    let policy = spec(&["rm *"], &[], OnUnmatched::Allow);
    let decision = evaluate(&policy, "rm -rf /tmp/example", "git-bash");
    let message = denied_of(decision);
    assert!(message.contains("递归强制删除"), "内置表优先于白名单: {message}");
}

#[test]
#[cfg(windows)]
fn normalized_exec_hits_allow_pattern() {
    let policy = spec(&["git *"], &[], OnUnmatched::Deny);
    // 路径形式：POSIX 路径、正斜杠盘符路径、加引号的反斜杠路径（bash 里未加引号的
    // 反斜杠是转义符，真实命令不会出现未加引号的 C:\ 形态）
    for command in [
        "/mingw64/bin/git.exe status",
        "C:/Progra~1/Git/cmd/GIT.EXE status",
        r#""C:\Progra~1\Git\cmd\GIT.EXE" status"#,
    ] {
        let decision = evaluate(&policy, command, "git-bash");
        assert!(matches!(decision, Decision::Allow), "{command} 应命中白名单");
    }
}

#[test]
fn deny_pattern_with_position_semantics() {
    // 参数位置：`push git` 不命中 `git push *` 也不命中 `git *`? —— `git *` 命中一切 git 开头，
    // 这里用具体模式验证位置敏感：deny "git push *" 不拦 "push git origin"
    let policy = spec(&["*"], &["git push *"], OnUnmatched::Deny);
    let decision = evaluate(&policy, "push git origin", "git-bash");
    assert!(matches!(decision, Decision::Allow));
}

// ── 协议级：bash / job_start 请求带 policy 时闸门生效 ─────────────────────────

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
fn bash_request_with_deny_policy_returns_rejection() {
    let policy = serde_json::json!({ "allow": [], "deny": ["echo *"], "onUnmatched": "deny" });
    let response = crate::handle_request(&gated_line("bash", policy));
    assert_eq!(response["ok"], serde_json::json!(false));
    let error = response["error"].as_str().expect("error 应为字符串");
    assert!(error.contains("echo *"), "拒绝话术应含命中规则: {error}");
}

#[test]
fn job_start_request_with_deny_policy_returns_rejection() {
    let policy = serde_json::json!({ "allow": [], "deny": ["echo *"], "onUnmatched": "deny" });
    let response = crate::handle_request(&gated_line("job_start", policy));
    assert_eq!(response["ok"], serde_json::json!(false));
    let error = response["error"].as_str().expect("error 应为字符串");
    assert!(error.contains("echo *"), "拒绝话术应含命中规则: {error}");
}

#[test]
fn bash_request_builtin_dangerous_without_policy() {
    // 不带 policy 字段时内置危险表仍然生效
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
    assert!(error.contains("递归强制删除"), "{error}");
}

#[test]
fn zsh_and_bash_use_posix_command_policy_branch() {
    for kind in ["zsh", "bash"] {
        let danger = evaluate(&CommandPolicySpec::default(), "rm -rf /tmp/example", kind);
        let msg = denied_of(danger);
        assert!(msg.contains("递归强制删除"), "{kind}: {msg}");

        let subshell_deny = evaluate(
            &CommandPolicySpec {
                allow: vec![],
                deny: vec!["git push *".into()],
                on_unmatched: OnUnmatched::Deny,
            },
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
    // 模拟 macOS 大小写不敏感 APFS（is_windows = false, fold_case = true）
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
