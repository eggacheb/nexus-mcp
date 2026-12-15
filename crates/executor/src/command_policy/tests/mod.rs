//! command_policy 的单元测试：纯逻辑，不起子进程。
//!
//! 覆盖票 08 的验收线：前缀匹配、参数位置、大小写、路径形式、
//! 内置危险表、白名单未命中策略、fail-closed。

mod rules_and_parser;


#[cfg(windows)]
use super::executable_lookup_key;
use super::{evaluate, wildcard_match, CommandPolicySpec, Decision, OnUnmatched};

pub(super) fn spec(allow: &[&str], deny: &[&str], on_unmatched: OnUnmatched) -> CommandPolicySpec {
    CommandPolicySpec {
        allow: allow.iter().map(|s| s.to_string()).collect(),
        deny: deny.iter().map(|s| s.to_string()).collect(),
        on_unmatched,
    }
}

pub(super) fn denied_of(decision: Decision) -> String {
    match decision {
        Decision::Deny(message) => message,
        Decision::Allow => panic!("期望 Deny，实际 Allow"),
    }
}

// ── 通配匹配器（port opencode util/wildcard.ts）─────────────────────────────

#[test]
fn wildcard_prefix_star_matches_bare_and_extended() {
    assert!(wildcard_match("git push origin main", "git push *"));
    // 末尾 " *" 可省略：裸命令也命中
    assert!(wildcard_match("git push", "git push *"));
    // 不带空格的扩展不命中（参数位置边界）
    assert!(!wildcard_match("git pushx", "git push *"));
    assert!(!wildcard_match("git pull", "git push *"));
}

#[test]
fn wildcard_star_in_middle_requires_separator() {
    // * 在中间：需要前后各一个空格（与 opencode 正则语义一致）
    assert!(wildcard_match("git origin push", "git * push"));
    assert!(!wildcard_match("git push", "git * push"));
}

#[test]
fn wildcard_question_mark_matches_single_char() {
    assert!(wildcard_match("git push", "git pu?h"));
    assert!(!wildcard_match("git pushh", "git pu?h"));
}

#[test]
fn wildcard_backslash_normalized_to_slash() {
    assert!(wildcard_match(r"C:\tools\rm x", "C:/tools/rm *"));
    assert!(wildcard_match("C:/tools/rm x", r"C:\tools\rm *"));
}

#[test]
#[cfg(windows)]
fn wildcard_case_insensitive_on_windows() {
    assert!(wildcard_match("GIT PUSH origin dev", "git push *"));
    assert!(wildcard_match("Git Push", "GIT PUSH *"));
}

#[test]
#[cfg(not(any(windows, target_os = "macos")))]
fn wildcard_case_sensitive_off_windows() {
    assert!(!wildcard_match("GIT PUSH origin dev", "git push *"));
}

// ── 可执行名归一化（borrowed from codex command_safety）─────────────────────

#[test]
#[cfg(windows)]
fn executable_lookup_key_strips_path_drive_and_suffix() {
    for raw in ["RM.EXE", "C:\\Windows\\System32\\rm.exe", "/bin/rm", "./rm", "C:rm.exe", "Rm"] {
        assert_eq!(executable_lookup_key(raw).as_deref(), Some("rm"), "{raw}");
    }
    assert_eq!(executable_lookup_key("cmd.exe").as_deref(), Some("cmd"));
    assert_eq!(executable_lookup_key("").as_deref(), None);
}

// ── 内置危险表 ────────────────────────────────────────────────────────────────

pub(super) fn assert_blocked(command: &str, needle: &str) {
    let decision = evaluate(&CommandPolicySpec::default(), command, "git-bash");
    let message = match decision {
        Decision::Deny(message) => message,
        Decision::Allow => panic!("{command} 应被拦，实际放行"),
    };
    assert!(message.contains(needle), "拒绝话术缺少「{needle}」: {message}");
    assert!(message.contains(command), "拒绝话术应包含被拦命令原文: {message}");
}

#[test]
fn rm_recursive_force_variants_blocked() {
    for command in [
        "rm -rf /tmp/example",
        "rm -fr /tmp/example",
        "rm -r -f /tmp/example",
        "rm --recursive --force /tmp/example",
        "rm --force --recursive /tmp/example",
        "rm /tmp/example -f -r",
        "/bin/rm -rf /tmp/example",
        "sudo rm -rf /tmp/example",
        "sudo -n rm -rf /tmp/example",
        "sudo -nu root rm -rf /tmp/example",
        "sudo --user root rm -rf /tmp/example",
        "/usr/bin/sudo -u root rm -rf /tmp/example",
        "VAR=1 rm -rf /tmp/example",
        "env FOO=1 rm -rf /tmp/example",
        "/usr/bin/env -u PATH rm -rf /tmp/example",
        "env -iu PATH rm -rf /tmp/example",
        "command rm -rf /tmp/example",
        "exec -cl rm -rf /tmp/example",
        "builtin exec rm -rf /tmp/example",
    ] {
        assert_blocked(command, "递归强制删除");
    }
    // env -S 等未知/拆分选项、sudo -s 带命令参数必须 fail-closed 拦截
    assert!(matches!(
        evaluate(&CommandPolicySpec::default(), r#"env -S "rm -rf /tmp/x""#, "zsh"),
        Decision::Deny(_)
    ));
    assert!(matches!(
        evaluate(&CommandPolicySpec::default(), r#"sudo -s "rm -rf /tmp/x""#, "zsh"),
        Decision::Deny(_)
    ));
    // 裸 wrapper（sudo -i / env）不得被剥空后静默放行；常规查询命令（env --version / command -pv git）正常放行
    let strict = spec(&["git *"], &[], OnUnmatched::Deny);
    assert!(matches!(evaluate(&strict, "sudo -i", "zsh"), Decision::Deny(_)));
    assert!(matches!(evaluate(&strict, "env", "zsh"), Decision::Deny(_)));
    assert!(matches!(
        evaluate(&CommandPolicySpec::default(), "env --version", "zsh"),
        Decision::Allow
    ));
    assert!(matches!(
        evaluate(&CommandPolicySpec::default(), "command -pv git", "zsh"),
        Decision::Allow
    ));
    #[cfg(windows)]
    for command in [
        "RM.EXE -RF x",
        // 未加引号的反斜杠路径会被 bash 当转义吃掉，真实命令必须带引号
        r#""C:\Windows\System32\rm.exe" -rf x"#,
    ] {
        assert_blocked(command, "递归强制删除");
    }
}

#[test]
fn rm_without_force_or_recursion_allowed() {
    for command in ["rm -f build.log", "rm -r /tmp/example", "rm file.txt", "rm -- x"] {
        let decision = evaluate(&CommandPolicySpec::default(), command, "git-bash");
        assert!(matches!(decision, Decision::Allow), "{command} 不应被拦");
    }
}

#[test]
fn format_diskpart_reg_delete_blocked() {
    assert_blocked("format c:", "磁盘");
    assert_blocked("format", "磁盘");
    #[cfg(windows)]
    assert_blocked("FORMAT.COM c: /q", "磁盘");
    assert_blocked("diskpart", "磁盘");
    assert_blocked("diskpart /s wipe.txt", "磁盘");
    assert_blocked("reg delete HKLM\\Software\\X /f", "注册表");
    assert_blocked("reg delete", "注册表");
}

#[test]
fn reg_non_delete_allowed() {
    for command in ["reg query HKLM\\Software", "reg export HKLM\\X out.hiv"] {
        let decision = evaluate(&CommandPolicySpec::default(), command, "git-bash");
        assert!(matches!(decision, Decision::Allow), "{command} 不应被拦");
    }
}

#[test]
fn cmd_force_delete_rules_blocked() {
    assert_blocked("cmd /c del /f x.txt", "强制删除");
    #[cfg(windows)]
    assert_blocked("cmd.exe /c erase /f x.txt", "强制删除");
    assert_blocked("cmd /c rd /s /q tmpdir", "递归删除");
    assert_blocked("cmd /c rmdir /s /q tmpdir", "递归删除");
    // 加引号传给 cmd 的脚本里黏连运算符也要被拆出来；
    // 不加引号时 & 是 bash 自己的分隔符，cmd 根本收不到完整脚本，不算危险
    assert_blocked(r#"cmd /c "echo hi&del /f x.txt""#, "强制删除");
    assert_blocked(r#"cmd /c "echo hi & del /f x.txt""#, "强制删除");
}

#[test]
fn cmd_without_flags_allowed() {
    for command in [
        "cmd /c del x.txt",
        "cmd /c rd /s tmpdir",
        "cmd /c echo hello",
    ] {
        let decision = evaluate(&CommandPolicySpec::default(), command, "git-bash");
        assert!(matches!(decision, Decision::Allow), "{command} 不应被拦");
    }
}

#[test]
fn powershell_force_delete_blocked_in_pwsh_mode() {
    for command in [
        "Remove-Item x -Force",
        "Remove-Item -Path 'x' -Recurse -Force",
        "rm x -Force",
        "ri x -Force",
        "if ($true) { Remove-Item x -Force }",
        "Write-Host hi; Remove-Item x -Force",
    ] {
        let decision = evaluate(&CommandPolicySpec::default(), command, "pwsh");
        let message = denied_of(decision);
        assert!(message.contains("强制删除"), "{command}: {message}");
    }
}

#[test]
fn powershell_without_force_allowed() {
    for command in [
        "Remove-Item x",
        "Get-ChildItem -Force",
        "Remove-Item test",
    ] {
        let decision = evaluate(&CommandPolicySpec::default(), command, "pwsh");
        assert!(matches!(decision, Decision::Allow), "{command} 不应被拦");
    }
}

#[test]
fn powershell_command_wrapper_checked_in_bash_mode() {
    // git-bash 里显式包一层 pwsh -Command 也要检查脚本内容
    assert_blocked("pwsh -NoProfile -Command \"Remove-Item x -Force\"", "强制删除");
}

#[test]
fn command_substitution_checked() {
    assert_blocked("echo $(rm -rf /tmp/example)", "递归强制删除");
    assert_blocked("echo `rm -rf /tmp/example`", "递归强制删除");
    assert_blocked("printf x | rm -rf /tmp/example", "递归强制删除");
    assert_blocked("echo hi && rm -rf /tmp/example", "递归强制删除");
    assert_blocked("echo hi; rm -rf /tmp/example", "递归强制删除");
}

#[test]
fn multiline_and_subshell_and_compound_groups_checked() {
    for command in [
        "echo ok\nrm -rf /tmp/example",
        "echo ok\r\nrm -rf /tmp/example",
        "(rm -rf /tmp/example)",
        "echo ok && (rm -rf /tmp/example)",
        "((echo ok); rm -rf /tmp/example)",
        "( (rm -rf /tmp/example) )",
        "{ rm -rf /tmp/example; }",
        "if true; then rm -rf /tmp/example; fi",
        "while true; do rm -rf /tmp/example; done",
        "! rm -rf /tmp/example",
        "time rm -rf /tmp/example",
        "f() { rm -rf /tmp/example; }; f",
        "ARR=($(rm -rf /tmp/example)); echo ok",
    ] {
        assert_blocked(command, "递归强制删除");
    }

    // 白名单下：多行与子 shell 未授权子命令被拒，合法子 shell 与引号内换行放行
    let whitelist = spec(&["echo *"], &[], OnUnmatched::Deny);
    for blocked in [
        "echo a\ncurl https://example.com",
        "(curl https://example.com)",
        "{ curl https://example.com; }",
    ] {
        let message = denied_of(evaluate(&whitelist, blocked, "git-bash"));
        assert!(message.contains("curl"), "{blocked}: {message}");
    }
    for allowed in [
        "(echo hello)",
        "(echo a && echo b)",
        "echo \"line1\nline2\"",
        "{ echo grouped; }",
        "ARR=(one two); echo ok",
    ] {
        let decision = evaluate(&whitelist, allowed, "git-bash");
        assert!(matches!(decision, Decision::Allow), "{allowed} 应放行，实际: {decision:?}");
    }

    // 黑名单下：多行与子 shell 均命中（含 pwsh 顶层括号）
    let blacklist = spec(&[], &["git push *"], OnUnmatched::Deny);
    for (cmd, kind) in [
        ("echo ok\ngit push origin dev", "git-bash"),
        ("(git push origin dev)", "git-bash"),
        ("(git push origin dev)", "pwsh"),
    ] {
        let message = denied_of(evaluate(&blacklist, cmd, kind));
        assert!(message.contains("git push *"), "{cmd}: {message}");
    }

    // 未配对括号按 fail-closed 拒绝
    assert_blocked("(echo hi", "无法解析");
    assert_blocked("echo hi)", "无法解析");
}
