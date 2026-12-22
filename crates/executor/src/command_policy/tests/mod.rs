//! command_policy 的单元测试：纯逻辑，不起子进程。
//!
//! 覆盖三态闸门验收线：前缀匹配、参数位置、大小写、路径形式、
//! 内置硬拦截（Deny）、内置/自定义客户端授权拦截（Ask）、嵌套包装穿透、白名单未命中策略、fail-closed。

mod narrow_delete_ask;
mod pwsh_assignment_and_expr;
mod rules_and_parser;

#[cfg(windows)]
use super::executable_lookup_key;
use super::{AskHit, CommandPolicySpec, Decision, OnUnmatched, evaluate, gate, wildcard_match};

pub(super) fn spec(allow: &[&str], deny: &[&str], on_unmatched: OnUnmatched) -> CommandPolicySpec {
    CommandPolicySpec {
        allow: allow.iter().map(|s| s.to_string()).collect(),
        ask: Vec::new(),
        deny: deny.iter().map(|s| s.to_string()).collect(),
        on_unmatched,
        builtin_ask_enabled: true,
        approval_timeout_sec: 120,
    }
}

pub(super) fn denied_of(decision: Decision) -> String {
    match decision {
        Decision::Deny(message) => message,
        other => panic!("期望 Deny，实际 {other:?}"),
    }
}

pub(super) fn asked_of(decision: Decision) -> (String, String, Vec<AskHit>) {
    match decision {
        Decision::Ask {
            reason,
            matched_rule,
            hits,
        } => (reason, matched_rule, hits),
        other => panic!("期望 Ask，实际 {other:?}"),
    }
}

#[test]
fn wildcard_prefix_star_matches_bare_and_extended() {
    assert!(wildcard_match("git push origin main", "git push *"));
    assert!(wildcard_match("git push", "git push *"));
    assert!(!wildcard_match("git pushx", "git push *"));
    assert!(!wildcard_match("git pull", "git push *"));
}

#[test]
fn wildcard_star_in_middle_requires_separator() {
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

#[test]
#[cfg(windows)]
fn executable_lookup_key_strips_path_drive_and_suffix() {
    for raw in [
        "RM.EXE",
        "C:\\Windows\\System32\\rm.exe",
        "/bin/rm",
        "./rm",
        "C:rm.exe",
        "Rm",
    ] {
        assert_eq!(executable_lookup_key(raw).as_deref(), Some("rm"), "{raw}");
    }
    assert_eq!(executable_lookup_key("cmd.exe").as_deref(), Some("cmd"));
    assert_eq!(executable_lookup_key("").as_deref(), None);
}

pub(super) fn assert_denied(command: &str, needle: &str) {
    let decision = evaluate(&CommandPolicySpec::default(), command, "git-bash");
    let message = denied_of(decision);
    assert!(
        message.contains(needle),
        "拒绝话术缺少「{needle}」: {message}"
    );
    let reason_pos = message
        .find("命中规则:")
        .or_else(|| message.find("原因:"))
        .unwrap_or_else(|| panic!("拒绝话术缺少前置原因或命中规则: {message}"));
    let echo_pos = message
        .find("命令摘要")
        .unwrap_or_else(|| panic!("拒绝话术缺少命令摘要行: {message}"));
    assert!(
        reason_pos < echo_pos && !message[echo_pos..].contains('\n'),
        "拒绝话术必须将原因前置且命令摘要保持单行: {message}"
    );

    let line_count = command.lines().count().max(1);
    let redacted = crate::redact::redact_command(command);
    let single_line = if line_count > 1 || redacted.contains(['\r', '\n']) {
        redacted
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ↵ ")
    } else {
        redacted
    };
    let mut chars = single_line.chars();
    let mut expected_excerpt: String = chars.by_ref().take(200).collect();
    let is_truncated = chars.next().is_some();
    if is_truncated {
        expected_excerpt.push_str("...");
    }
    assert!(
        message[echo_pos..].contains(&expected_excerpt),
        "拒绝话术命令摘要与 200 字符脱敏单行预期不一致，期望包含「{expected_excerpt}」，实际: {message}"
    );
    if line_count > 1 {
        assert!(
            message[echo_pos..].contains(&format!("共 {line_count} 行")),
            "多行拒绝话术应标注总行数 {line_count}: {message}"
        );
    }
}

pub(super) fn assert_asked(command: &str, shell: &str, needle: &str) {
    let decision = evaluate(&CommandPolicySpec::default(), command, shell);
    let (reason, rule, hits) = asked_of(decision);
    assert!(!hits.is_empty(), "{command} 应包含命中详情");
    assert!(
        rule.contains(needle) || reason.contains(needle),
        "授权原因缺少「{needle}」: rule={rule}, reason={reason}"
    );
}

#[test]
fn all_rm_variants_require_client_approval() {
    for command in [
        "rm -r /tmp/example",
        "rm -- ../x",
        "rm -rf /tmp/example",
        "rm -fr /tmp/example",
        "rm -r -f /tmp/example",
        "rm --recursive --force /tmp/example",
        "/bin/rm -rf /tmp/example",
        "sudo rm -rf /tmp/example",
        "sudo -nu root rm /tmp/example",
        "VAR=1 rm -rf /tmp/example",
        "env FOO=1 rm /tmp/example",
        "command rm /tmp/example",
        "exec -cl rm -rf /tmp/example",
        "builtin exec rm /tmp/example",
        "rmdir /s empty_dir",
        "unlink ../old.bin",
    ] {
        assert_asked(command, "git-bash", "删除");
    }
    assert_asked("shred old.bin", "git-bash", "粉碎");

    // env -S 等未知选项、sudo -s 带命令参数仍按 fail-closed 硬拦截（Deny）
    assert!(matches!(
        evaluate(
            &CommandPolicySpec::default(),
            r#"env -S "rm -rf /tmp/x""#,
            "zsh"
        ),
        Decision::Deny(_)
    ));
    assert!(matches!(
        evaluate(
            &CommandPolicySpec::default(),
            r#"sudo -s "rm -rf /tmp/x""#,
            "zsh"
        ),
        Decision::Deny(_)
    ));

    let strict = spec(&["git *"], &[], OnUnmatched::Deny);
    assert!(matches!(
        evaluate(&strict, "sudo -i", "zsh"),
        Decision::Deny(_)
    ));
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
    for command in ["RM.EXE -RF x", r#""C:\Windows\System32\rm.exe" ../x"#] {
        assert_asked(command, "git-bash", "删除");
    }
}

#[test]
fn format_diskpart_mkfs_bcdedit_dd_reg_delete_hard_denied() {
    assert_denied("format c:", "磁盘");
    assert_denied("format", "磁盘");
    #[cfg(windows)]
    assert_denied("FORMAT.COM c: /q", "磁盘");
    assert_denied("diskpart", "磁盘");
    assert_denied("mkfs.ext4 /dev/sda1", "格式化");
    assert_denied("fdisk /dev/sda", "分区");
    assert_denied("bcdedit /delete {current}", "引导");
    assert_denied("cipher /w:C:", "擦除");
    assert_denied("cipher /w", "擦除");
    assert_denied("dd if=/dev/zero of=/dev/sda bs=1M", "裸设备");
    assert_denied("reg delete HKLM\\Software\\X /f", "注册表");
    // dd 写入普通文件或 /dev/null 正常放行
    assert_eq!(
        evaluate(
            &CommandPolicySpec::default(),
            "dd if=/dev/zero of=/dev/null count=1",
            "git-bash"
        ),
        Decision::Allow
    );
}

#[test]
fn reg_non_delete_allowed() {
    for command in ["reg query HKLM\\Software", "reg export HKLM\\X out.hiv"] {
        let decision = evaluate(&CommandPolicySpec::default(), command, "git-bash");
        assert!(matches!(decision, Decision::Allow), "{command} 不应被拦");
    }
}

#[test]
fn cmd_and_pwsh_and_nested_wrappers_require_approval_or_fail_closed() {
    for command in [
        "cmd /c del /s x.txt",
        "cmd /c del /f *.txt",
        "cmd /c rd /s /q tmpdir",
        "cmd /c rmdir /s tmpdir",
        r#"cmd /c "echo hi&del *.txt""#,
        r#"bash -c "echo ok && rm *.tmp""#,
        r#"sh -lc "rm -rf dist""#,
        r#"pwsh -NoProfile -Command "Remove-Item -Recurse x -Force""#,
        "find . -name '*.tmp' -delete",
        "find . -name '*.tmp' -exec rm {} +",
        "find . -name '*.tmp' | xargs -0 rm -f",
    ] {
        assert_asked(command, "git-bash", "删除");
    }

    assert_eq!(
        evaluate(&CommandPolicySpec::default(), "cmd /c echo hello", "git-bash"),
        Decision::Allow
    );
    assert_eq!(
        evaluate(&CommandPolicySpec::default(), "Get-ChildItem -Force", "pwsh"),
        Decision::Allow
    );

    // PowerShell -EncodedCommand 必须 fail-closed 拦截
    assert_denied("pwsh -EncodedCommand ZWNobyBoaQ==", "EncodedCommand");
    assert_denied("powershell -enc ZWNobyBoaQ==", "EncodedCommand");

    for command in [
        "Remove-Item -Recurse x",
        "Remove-Item *.tmp -Force",
        "rm -Recurse x -Force",
        "ri ../x",
        "if ($true) { Remove-Item -Recurse x -Force }",
    ] {
        assert_asked(command, "pwsh", "删除");
    }
}

#[test]
fn git_destructive_subcommands_require_approval_while_safe_git_allowed() {
    for command in [
        "git reset --hard HEAD~1",
        "git -C subrepo reset --merge",
        "git clean -fd",
        "git checkout -- src/main.rs",
        "git checkout -f main",
        "git restore src/main.rs",
        "git restore -S -W src/main.rs",
        "git push --force origin feat",
        "git push -f origin feat",
        "git push --force-with-lease origin feat",
        "git push origin +HEAD:main",
    ] {
        assert_asked(command, "git-bash", "Git");
    }

    for safe in [
        "git status",
        "git diff HEAD",
        "git reset HEAD src/main.rs",
        "git reset --soft HEAD~1",
        "git clean -n -d",
        "git clean --dry-run -fd",
        "git checkout -b feat/new",
        "git restore --staged src/main.rs",
        "git push origin feat",
    ] {
        let d = evaluate(&CommandPolicySpec::default(), safe, "git-bash");
        assert_eq!(d, Decision::Allow, "{safe} 应直接放行");
    }
}

#[test]
fn deny_always_wins_over_ask_even_when_ask_appears_first() {
    // 先出现高危删除（Ask），后面串联 format / 黑名单（Deny）时，绝不能在 Ask 处短路放过 Deny！
    let d1 = evaluate(
        &CommandPolicySpec::default(),
        "rm -rf temp_dir && format c:",
        "git-bash",
    );
    assert!(matches!(d1, Decision::Deny(_)), "Deny 必须优先于前序 Ask: {d1:?}");

    let mut custom = CommandPolicySpec::default();
    custom.deny.push("curl *".to_string());
    let d2 = evaluate(&custom, "rm -rf temp_dir && curl local.test", "git-bash");
    assert!(matches!(d2, Decision::Deny(_)), "黑名单 Deny 必须优先于前序 Ask: {d2:?}");

    // gate() 在 approved_by_user=false 时拦截 Ask，在 approved_by_user=true 时放行 Ask 但绝不放行 Deny
    assert!(gate(None, "rm -rf temp_dir", "git-bash", Some(1), false).is_some());
    assert!(gate(None, "rm -rf temp_dir", "git-bash", Some(1), true).is_none());
    assert!(gate(None, "format c:", "git-bash", Some(1), true).is_some());
}

#[test]
fn multiline_and_subshell_and_substitutions_checked() {
    for command in [
        "echo $(rm -rf /tmp/example)",
        "echo `rm /tmp/example`",
        "echo ok\nrm /tmp/example",
        "(rm -rf /tmp/example)",
        "{ rm /tmp/example; }",
        "if true; then rm /tmp/example; fi",
        "ARR=($(rm /tmp/example)); echo ok",
    ] {
        assert_asked(command, "git-bash", "删除");
    }

    let url_target = concat!("curl https:", "//local.test");
    let whitelist = spec(&["echo *"], &[], OnUnmatched::Deny);
    for blocked in [
        format!("echo a\n{url_target}"),
        format!("({url_target})"),
        format!("{{ {url_target}; }}"),
    ] {
        let message = denied_of(evaluate(&whitelist, &blocked, "git-bash"));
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
        assert!(matches!(decision, Decision::Allow), "{allowed}: {decision:?}");
    }

    assert_denied("(echo hi", "无法解析");
    assert_denied("echo hi)", "无法解析");
}

#[test]
fn hardened_wrappers_and_recursive_grant_keys_are_enforced() {
    // 1. PowerShell 斜杠前缀、缩写前缀、编码参数与未知开关硬拦截
    for denied_pwsh in [
        "pwsh /e aGVsbG8=",
        "pwsh /en aGVsbG8=",
        "powershell -en aGVsbG8=",
        "pwsh -ea aGVsbG8=",
        "pwsh -unknownswitch rm foo",
    ] {
        assert_denied(denied_pwsh, "无法解析");
    }
    for asked_pwsh in [
        "pwsh /c Remove-Item -Recurse ./dist",
        "pwsh -co \"rm -Recurse ./dist\"",
        "powershell -nop -noni -ex Bypass -com \"del *.txt\"",
    ] {
        assert_asked(asked_pwsh, "git-bash", "删除");
    }

    // 2. xargs / find -exec / cmd 内部嵌套 sudo/env 穿透与黏连开关
    assert_denied("echo /dev/sda | xargs -0n 1 sudo mkfs.ext4", "格式化");
    assert_denied("dd if=/dev/zero 'of=\\\\.\\Volume{1234}'", "裸设备");
    assert_denied("dd if=/dev/zero of=\\\\.\\PhysicalDrive0", "裸设备");
    assert_asked("find . -name '*.tmp' -exec env rm -rf {} +", "git-bash", "删除");
    assert_asked("bash --norc --noprofile -eo pipefail -c \"rm *.txt\"", "git-bash", "删除");
    assert_asked("cmd /s/c \"@del /s build.log\"", "git-bash", "删除");
    assert_denied("cmd /c \"d^el build.log\"", "无法解析");

    // 3. 递归删除与单文件删除的 grant_key 严格隔离，且自定义宽泛 ask 不掩盖内置 grant_key
    let mut custom = CommandPolicySpec::default();
    custom.ask.push("rm *".to_string());
    let Decision::Ask { hits, .. } = evaluate(&custom, "rm -r --token=mysecret ./dir", "git-bash")
    else {
        panic!("expected Ask");
    };
    assert!(hits.iter().any(|h| h.grant_key == "builtin:rm_rf"));
    assert!(hits.iter().any(|h| h.grant_key == "custom:rm *"));
    assert!(hits.iter().all(|h| !h.segment.contains("mysecret")));
}

#[test]
fn sandbox_short_shell_script_inspection_allows_safe_and_catches_dangerous() {
    use super::{ScriptInspectionContext, TargetPlatform, evaluate_for_platform_with_scripts};

    let tmp_base = std::env::temp_dir().join(format!(
        "nexus_script_inspect_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let root = tmp_base.join("sandbox");
    let outside = tmp_base.join("outside.sh");
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::write(&outside, "#!/bin/sh\necho outside\n").unwrap();

    // 1. 沙箱内安全短 .sh 脚本（含注释中的单引号/括号与 case 语句）应静默放行
    let safe_sh = root.join("scripts/safe.sh");
    std::fs::write(
        &safe_sh,
        "#!/bin/sh\n# don't panic (test comment)\ncase \"$1\" in\n  \"\"|\\#*) echo empty ;;\nesac\ngit status --short\n",
    )
    .unwrap();

    // 2. 沙箱内无扩展名但带 #!/bin/sh shebang 的安全脚本（模拟 scripts/hooks/pre-commit）应静默放行
    let safe_hook = root.join("scripts/pre-commit");
    std::fs::write(&safe_hook, "#!/bin/sh\nunset MSYS_NO_PATHCONV\nnpm run typecheck\n").unwrap();

    // 3. 沙箱内脚本含 rm -rf 应命中内置高危 Ask（而非静默放行）
    let rm_sh = root.join("scripts/danger_rm.sh");
    std::fs::write(&rm_sh, "#!/bin/sh\necho cleaning\nrm -rf ./dist\n").unwrap();

    // 4. 沙箱内脚本含 format 应命中内置硬拦截 Deny
    let fmt_sh = root.join("scripts/danger_fmt.sh");
    std::fs::write(&fmt_sh, "#!/bin/sh\nformat C:\n").unwrap();

    // 5. 沙箱内脚本含 eval 应命中 Ask
    let eval_sh = root.join("scripts/danger_eval.sh");
    std::fs::write(&eval_sh, "#!/bin/sh\neval \"$USER_CMD\"\n").unwrap();

    // 6. 超过 64 KiB 的脚本应 fail-closed 返回 Ask
    let big_sh = root.join("scripts/big.sh");
    std::fs::write(&big_sh, format!("#!/bin/sh\n{}\n", "echo ok\n".repeat(10_000))).unwrap();

    let policy = CommandPolicySpec::default();
    let ctx = ScriptInspectionContext {
        root: &root,
        cwd: &root,
    };

    assert_eq!(
        evaluate_for_platform_with_scripts(
            &policy,
            "git add -A && sh scripts/safe.sh",
            "git-bash",
            TargetPlatform::current(),
            Some(ctx)
        ),
        Decision::Allow
    );
    assert_eq!(
        evaluate_for_platform_with_scripts(
            &policy,
            "git add -A && sh scripts/pre-commit",
            "git-bash",
            TargetPlatform::current(),
            Some(ctx)
        ),
        Decision::Allow
    );

    let (_, rule_rm, hits_rm) = asked_of(evaluate_for_platform_with_scripts(
        &policy,
        "sh scripts/danger_rm.sh",
        "git-bash",
        TargetPlatform::current(),
        Some(ctx),
    ));
    assert!(rule_rm.contains("删除"), "应命中删除规则，实际: {rule_rm}");
    assert!(hits_rm.iter().any(|h| h.grant_key == "builtin:rm_rf"));

    let deny_msg = denied_of(evaluate_for_platform_with_scripts(
        &policy,
        "sh scripts/danger_fmt.sh",
        "git-bash",
        TargetPlatform::current(),
        Some(ctx),
    ));
    assert!(deny_msg.contains("格式化"), "应命中硬拦截格式化规则，实际: {deny_msg}");

    let (_, rule_eval, _) = asked_of(evaluate_for_platform_with_scripts(
        &policy,
        "sh scripts/danger_eval.sh",
        "git-bash",
        TargetPlatform::current(),
        Some(ctx),
    ));
    assert!(
        rule_eval.contains("eval") || rule_eval.contains("动态") || rule_eval.contains("不可静态审计"),
        "eval 应触发 Ask，实际: {rule_eval}"
    );

    let (reason_big, _, _) = asked_of(evaluate_for_platform_with_scripts(
        &policy,
        "sh scripts/big.sh",
        "git-bash",
        TargetPlatform::current(),
        Some(ctx),
    ));
    assert!(reason_big.contains("64 KiB"), "超限脚本应提示 64 KiB 上限，实际: {reason_big}");

    let (reason_out, _, _) = asked_of(evaluate_for_platform_with_scripts(
        &policy,
        "sh ../outside.sh",
        "git-bash",
        TargetPlatform::current(),
        Some(ctx),
    ));
    assert!(reason_out.contains("沙箱之外"), "沙箱外脚本应拒绝静默放行，实际: {reason_out}");

    // 7. 实测仓库自身 scripts/hooks/pre-commit 可直接静态审计通过
    let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    if repo_root.join("scripts/hooks/pre-commit").is_file() {
        let repo_ctx = ScriptInspectionContext {
            root: repo_root,
            cwd: repo_root,
        };
        assert_eq!(
            evaluate_for_platform_with_scripts(
                &policy,
                "git add -A && sh scripts/hooks/pre-commit",
                "git-bash",
                TargetPlatform::current(),
                Some(repo_ctx)
            ),
            Decision::Allow,
            "仓库自身 scripts/hooks/pre-commit 应静态审计放行"
        );
    }

    // 8. 携带额外位置参数、heredoc (<<) 与畸形 case 绕过均必须 fail-closed
    let (reason_args, _, _) = asked_of(evaluate_for_platform_with_scripts(
        &policy,
        "sh scripts/safe.sh 'rm -rf /'",
        "git-bash",
        TargetPlatform::current(),
        Some(ctx),
    ));
    assert!(
        reason_args.contains("位置参数"),
        "携带位置参数的短脚本应 fail-closed，实际: {reason_args}"
    );

    let heredoc_sh = root.join("scripts/heredoc.sh");
    std::fs::write(&heredoc_sh, "#!/bin/sh\ncat <<EOF\nhello\nEOF\n").unwrap();
    let (reason_heredoc, _, _) = asked_of(evaluate_for_platform_with_scripts(
        &policy,
        "sh scripts/heredoc.sh",
        "git-bash",
        TargetPlatform::current(),
        Some(ctx),
    ));
    assert!(
        reason_heredoc.contains("heredoc"),
        "含 heredoc 的脚本应 fail-closed，实际: {reason_heredoc}"
    );

    // 9. case 体内含 rm -rf（含 ;& 与 ;;& 分支终止符）仍必须被捕获，绝不被 ) 吞掉
    let case_rm_sh = root.join("scripts/case_rm.sh");
    std::fs::write(
        &case_rm_sh,
        "#!/bin/sh\ncase \"$1\" in\n  a) echo ok ;&\n  b) rm -rf ./tmp ;;&\n  c) echo done ;;\nesac\n",
    )
    .unwrap();
    let (_, rule_case_rm, _) = asked_of(evaluate_for_platform_with_scripts(
        &policy,
        "sh scripts/case_rm.sh",
        "git-bash",
        TargetPlatform::current(),
        Some(ctx),
    ));
    assert!(rule_case_rm.contains("删除"), "case 体内 rm -rf 应触发删除 Ask，实际: {rule_case_rm}");

    let _ = std::fs::remove_dir_all(&tmp_base);
}
