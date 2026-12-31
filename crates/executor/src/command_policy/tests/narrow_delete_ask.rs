use super::super::{
    CommandPolicySpec, Decision, OnUnmatched, ScriptInspectionContext, TargetPlatform,
    evaluate_for_platform, evaluate_for_platform_with_scripts,
};

fn win() -> TargetPlatform {
    TargetPlatform {
        is_windows: true,
        fold_case: true,
    }
}

fn linux() -> TargetPlatform {
    TargetPlatform {
        is_windows: false,
        fold_case: false,
    }
}

fn assert_allow(cmd: &str, shell: &str, platform: TargetPlatform) {
    let spec = CommandPolicySpec::default();
    let dec = evaluate_for_platform(&spec, cmd, shell, platform);
    assert_eq!(
        dec,
        Decision::Allow,
        "预期 Allow，实际 {dec:?} | shell={shell} | cmd={cmd}"
    );
}

fn assert_grant_key(cmd: &str, shell: &str, platform: TargetPlatform, expected_key: &str) {
    let spec = CommandPolicySpec::default();
    let dec = evaluate_for_platform(&spec, cmd, shell, platform);
    match dec {
        Decision::Ask { hits, .. } => {
            assert!(
                hits.iter().any(|h| h.grant_key == expected_key),
                "预期 grant_key={expected_key}，实际 hits={hits:?} | shell={shell} | cmd={cmd}"
            );
        }
        other => panic!(
            "预期 Ask({expected_key})，实际 {other:?} | shell={shell} | cmd={cmd}"
        ),
    }
}

#[test]
fn t01_literal_relative_single_and_multi_deletes_are_allowed_across_shells() {
    for cmd in [
        "rm a.tmp",
        "rm -f .scratch/live-edit-smoke.txt",
        "rm -fv ./a.tmp b.tmp",
        "rm -- -weird.txt",
        "rm a..b.txt",
        "rm '{a,b}.txt'",
        "rm \"{a,b}.txt\"",
        "unlink old.tmp",
        "unlink -- -old.tmp",
        "rmdir empty_dir",
        "rmdir -p a/b/c",
        "cmd /c del a.tmp",
        "cmd /c del /f /q a.tmp b.tmp",
        "cmd /c erase /f a.tmp",
        "cmd /c rmdir empty_dir",
        "cmd /c rd /q empty_dir",
    ] {
        assert_allow(cmd, "git-bash", win());
    }

    for cmd in [
        "rm -f ./foo.tmp bar.tmp",
        "unlink foo.tmp",
        "rmdir empty_dir",
    ] {
        assert_allow(cmd, "bash", linux());
    }

    for cmd in [
        "Remove-Item a.tmp",
        "Remove-Item -Force ./a.tmp",
        "Remove-Item -Path a.tmp,b.tmp",
        "Remove-Item -LiteralPath:./a.tmp",
        "ri -Path a.tmp",
        "rm -Force a.tmp",
        "del a.tmp",
        "rmdir empty_dir",
    ] {
        assert_allow(cmd, "pwsh", win());
    }
}

#[test]
fn t01_no_path_deletes_allowed_unless_batch_driven_without_overriding_higher_risks() {
    for (cmd, shell) in [
        ("rm", "git-bash"),
        ("rm -f", "git-bash"),
        ("unlink", "git-bash"),
        ("rmdir", "git-bash"),
        ("cmd /c del", "git-bash"),
        ("Remove-Item -Force", "pwsh"),
    ] {
        assert_allow(cmd, shell, win());
    }

    for cmd in [
        "find . -name '*.tmp' | xargs rm",
        "find . -name '*.tmp' | xargs rm -f",
        "find . -name '*.tmp' | xargs env rm -f",
        "find . -name '*.tmp' | xargs sudo rm -f",
        "find . -name '*.tmp' | xargs bash -c 'rm -f'",
        "find . -name '*.tmp' | xargs sh -c 'rm -f'",
        "find . -name '*.tmp' | xargs cmd /c del a.tmp",
        "find . -name '*.tmp' | xargs pwsh -Command 'Remove-Item a.tmp'",
        "find . -name '*.tmp' -exec rm {} +",
        "find . -name '*.tmp' -execdir rm {} ';'",
        "find . -name '*.tmp' -ok rm {} ';'",
        "find . -name '*.tmp' -okdir rm {} ';'",
        "find . -name '*.tmp' -exec env rm -f {} +",
        "find . -name '*.tmp' -exec bash -c 'rm -f a.tmp' ';'",
    ] {
        assert_grant_key(cmd, "git-bash", win(), "builtin:batch_delete");
    }

    // 批量驱动绝不覆盖更高优先级的递归与越界规则
    assert_grant_key(
        "find . -name '*.tmp' | xargs rm -rf",
        "git-bash",
        win(),
        "builtin:rm_rf",
    );
    assert_grant_key(
        "find . -name '*.tmp' -exec env rm -rf {} +",
        "git-bash",
        win(),
        "builtin:rm_rf",
    );
    assert_grant_key(
        "find . -name '*.tmp' | xargs bash -c 'rm -rf'",
        "git-bash",
        win(),
        "builtin:rm_rf",
    );
    assert_grant_key(
        "find . -exec rm ../x {} +",
        "git-bash",
        win(),
        "builtin:outside_delete",
    );
    assert_grant_key(
        "find . -exec env rm {../x,y}.txt {} +",
        "git-bash",
        win(),
        "builtin:outside_delete",
    );
    assert_grant_key(
        "find . | xargs bash -c 'rm /tmp/x'",
        "git-bash",
        win(),
        "builtin:outside_delete",
    );
}

#[test]
fn t01_recursive_deletes_hit_specific_grant_keys() {
    for cmd in [
        "rm -r dir",
        "rm -rf dir",
        "rm -R dir",
        "rm --recursive dir",
    ] {
        assert_grant_key(cmd, "git-bash", win(), "builtin:rm_rf");
    }

    for cmd in [
        "cmd /c rmdir /s dir",
        "cmd /c rd /s /q dir",
        "cmd /c rmdir /sq dir",
        "cmd /c rmdir -s dir",
        "cmd /c rmdir /s/q dir",
    ] {
        assert_grant_key(cmd, "git-bash", win(), "builtin:rmdir_recursive");
    }

    for cmd in [
        "cmd /c del /s a.tmp",
        "cmd /c erase /s a.tmp",
        "cmd /c del -s a.tmp",
        "cmd /c del /s/q a.tmp",
        "cmd /c del /sq a.tmp",
        "cmd /c erase /f/s a.tmp",
    ] {
        assert_grant_key(cmd, "git-bash", win(), "builtin:del_recursive");
    }

    for cmd in [
        "Remove-Item -Recurse dist",
        "Remove-Item -rec -Force dist",
        "ri -r dist",
    ] {
        assert_grant_key(cmd, "pwsh", win(), "builtin:remove_item_recursive");
    }

    // PowerShell 中 del/erase/rmdir/rd 均为 Remove-Item 别名，携带 -Recurse 必须拦截（含跨 Shell 嵌套）
    assert_grant_key("rd -Recurse dir", "pwsh", win(), "builtin:rmdir_recursive");
    assert_grant_key("rmdir -Recurse dir", "pwsh", win(), "builtin:rmdir_recursive");
    assert_grant_key("del -Recurse dir", "pwsh", win(), "builtin:del_recursive");
    assert_grant_key("erase -Recurse dir", "pwsh", win(), "builtin:del_recursive");
    assert_grant_key(
        "pwsh -Command 'del -Recurse dir'",
        "git-bash",
        win(),
        "builtin:del_recursive",
    );
    assert_grant_key(
        "pwsh -Command 'rd -Recurse dir'",
        "git-bash",
        win(),
        "builtin:rmdir_recursive",
    );
    assert_grant_key(
        "cmd /c del /s a.tmp",
        "pwsh",
        win(),
        "builtin:del_recursive",
    );
    assert_allow("cmd /c del /f /q a.tmp", "pwsh", win());
}

#[test]
fn t01_batch_deletes_hit_batch_or_find_delete_grant_keys() {
    for cmd in [
        "rm *.tmp",
        "rm logs/?.log",
        "rm file[0-9].tmp",
        "rm {a,b}.txt",
        "rm logs/{1..100}.log",
        "cmd /c del *.tmp",
        "cmd /c erase ?.log",
    ] {
        assert_grant_key(cmd, "git-bash", win(), "builtin:batch_delete");
    }

    for cmd in [
        "Remove-Item *.tmp",
        "Remove-Item -Path *.tmp",
        "Remove-Item -Include *.log .",
        "Remove-Item -Exclude *.keep .",
        "Remove-Item -Filter:*.tmp .",
        "ri -inc *.log .",
    ] {
        assert_grant_key(cmd, "pwsh", win(), "builtin:batch_delete");
    }

    assert_grant_key(
        "find . -name '*.tmp' -delete",
        "git-bash",
        win(),
        "builtin:find_delete",
    );
}

#[test]
fn t01_outside_and_dynamic_deletes_fail_closed_to_outside_delete() {
    for cmd in [
        "rm ../x.tmp",
        "rm a/../b.tmp",
        "rm -- ../x.tmp",
        "rm /tmp/x.tmp",
        "rm ~/x.tmp",
        "rm $TARGET",
        "rm ${TARGET}/a.tmp",
        "rm \"$(pwd)/a.tmp\"",
        "rm `echo a.tmp`",
        "rm {../x,y}.txt",
        "rm {a,{../x,y}}.txt",
        "rm a/{.,}{.,.}/x",
        "rm {/tmp/x,y}.txt",
        "unlink ../x.tmp",
        "rmdir ../empty_dir",
        "cmd /c del '\\foo.tmp'",
        "cmd /c del 'C:\\temp\\foo.tmp'",
        "cmd /c del D:/temp/foo.tmp",
        "cmd /c del C:foo.tmp",
        "cmd /c del '\\\\server\\share\\foo.tmp'",
        "cmd /c del //server/share/foo.tmp",
        "cmd /c del '%TEMP%\\foo.tmp'",
        "cmd /c 'del ..\\secret.txt'",
        "cmd /c 'del \\foo.tmp'",
        "cmd /c 'del C:\\temp\\foo.tmp'",
        "cmd /c 'del \\\\server\\share\\a.tmp'",
    ] {
        assert_grant_key(cmd, "git-bash", win(), "builtin:outside_delete");
    }

    for cmd in [
        "Remove-Item ../x.tmp",
        "Remove-Item -Path a.tmp,../b.tmp",
        "Remove-Item -LiteralPath:C:\\temp\\a.tmp",
        "Remove-Item -pat C:foo.tmp",
        "Remove-Item -pa foo.tmp",
        "Remove-Item $target",
        "Remove-Item -UnknownSwitch foo.tmp",
        "ri -UnknownSwitch foo.tmp",
    ] {
        assert_grant_key(cmd, "pwsh", win(), "builtin:outside_delete");
    }
}

#[test]
fn t01_priority_order_and_shred_grant_key() {
    // 越界递归 > 越界/动态 > 批量（防止工作区内 30 分钟递归授权越界复用）
    assert_grant_key("rm -rf ../*.txt", "git-bash", win(), "builtin:rm_rf_outside");
    assert_grant_key("rm -rf ./dist", "git-bash", win(), "builtin:rm_rf");
    assert_grant_key("rm ../*.txt", "git-bash", win(), "builtin:outside_delete");
    assert_grant_key(
        "Remove-Item -Include *.log ../x",
        "pwsh",
        win(),
        "builtin:outside_delete",
    );
    assert_grant_key(
        "Remove-Item -Recurse -Include *.log ../x",
        "pwsh",
        win(),
        "builtin:remove_item_recursive_outside",
    );
    assert_grant_key(
        "Remove-Item -Recurse -Include *.log ./dist",
        "pwsh",
        win(),
        "builtin:remove_item_recursive",
    );

    // shred 独立 grant_key
    assert_grant_key("shred foo.tmp", "git-bash", win(), "builtin:shred");
}

#[test]
fn t01_policy_invariants_allow_ask_and_short_script_inspection() {
    // 1. allow 不绕过内置审批表
    let allow_all = CommandPolicySpec {
        allow: vec!["rm *".to_string()],
        on_unmatched: OnUnmatched::Deny,
        ..CommandPolicySpec::default()
    };
    let dec = evaluate_for_platform(&allow_all, "rm -rf dist", "git-bash", win());
    assert!(matches!(dec, Decision::Ask { .. }), "allow 不得绕过内置审批表: {dec:?}");
    let dec_ok = evaluate_for_platform(&allow_all, "rm a.tmp", "git-bash", win());
    assert_eq!(dec_ok, Decision::Allow);

    // 2. 自定义 ask 配 rm * 仍可拦截普通 rm
    let custom_ask = CommandPolicySpec {
        ask: vec!["rm *".to_string()],
        ..CommandPolicySpec::default()
    };
    let dec_custom = evaluate_for_platform(&custom_ask, "rm a.tmp", "git-bash", win());
    match dec_custom {
        Decision::Ask { hits, .. } => {
            assert!(hits.iter().any(|h| h.grant_key == "custom:rm *"));
        }
        other => panic!("自定义 ask 应拦截普通 rm，实际: {other:?}"),
    }

    // 3. 沙箱内短脚本静态展开遵循同一口径
    let tmp = std::env::temp_dir().join(format!(
        "nexus_narrow_delete_script_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    let safe_script = tmp.join("clean_one.sh");
    let batch_script = tmp.join("clean_glob.sh");
    let outside_script = tmp.join("clean_outside.sh");
    std::fs::write(&safe_script, "#!/bin/sh\nrm -f ./a.tmp\n").unwrap();
    std::fs::write(&batch_script, "#!/bin/sh\nrm -f *.tmp\n").unwrap();
    std::fs::write(&outside_script, "#!/bin/sh\nrm -f ../a.tmp\n").unwrap();

    let ctx = ScriptInspectionContext {
        root: &tmp,
        cwd: &tmp,
    };
    let default_policy = CommandPolicySpec::default();
    assert_eq!(
        evaluate_for_platform_with_scripts(
            &default_policy,
            "sh clean_one.sh",
            "git-bash",
            win(),
            Some(ctx)
        ),
        Decision::Allow
    );
    match evaluate_for_platform_with_scripts(
        &default_policy,
        "sh clean_glob.sh",
        "git-bash",
        win(),
        Some(ctx),
    ) {
        Decision::Ask { hits, .. } => {
            assert!(hits.iter().any(|h| h.grant_key == "builtin:batch_delete"));
        }
        other => panic!("脚本内通配删除应命中 batch_delete，实际: {other:?}"),
    }
    match evaluate_for_platform_with_scripts(
        &default_policy,
        "sh clean_outside.sh",
        "git-bash",
        win(),
        Some(ctx),
    ) {
        Decision::Ask { hits, .. } => {
            assert!(hits.iter().any(|h| h.grant_key == "builtin:outside_delete"));
        }
        other => panic!("脚本内越界删除应命中 outside_delete，实际: {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&tmp);
}
