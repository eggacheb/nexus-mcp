use super::{asked_of, assert_asked, denied_of, spec};
use crate::command_policy::*;

#[test]
fn posix_git_bash_assignment_and_dollar_command_behavior_unchanged() {
    let default_policy = CommandPolicySpec::default();
    // POSIX 下 `$dir = "a"` 首词仍为动态变量命令名，必须保持硬拒绝
    let msg = denied_of(evaluate(&default_policy, r#"$dir = "a""#, "git-bash"));
    assert!(msg.contains("无法解析"), "{msg}");

    // POSIX 下双引号独立语句 `"iex"` 仍是命令名 `"iex"`，命中动态执行审批
    assert_asked(r#""iex""#, "git-bash", "动态");
}

#[test]
fn pwsh_scalar_chained_braced_assignments_and_array_subexpr_allow_under_default_and_whitelist() {
    let default_policy = CommandPolicySpec::default();
    let whitelist = spec(
        &[
            "Join-Path *",
            "Get-Item *",
            "Select-Object *",
            "Test-Path *",
            "Out-String *",
        ],
        &[],
        OnUnmatched::Deny,
    );

    for cmd in [
        r#"$dir = Join-Path $env:LOCALAPPDATA "Programs"; "ok=$(Test-Path $dir)""#,
        r#"${dir} = "a"; $arr += "x"; $dir"#,
        r#"$env:FOO = "1"; $script:v = 42; $global:g = $local:l = $private:p = "ok""#,
        r#"$a = $b = 1; $c=$d="tight"; ${e}+="more""#,
        r#"$x = Get-Item a | Select-Object Name"#,
        r#"$x = (Get-Item a)"#,
        r#"$x = @(Get-Item a)"#,
        r#"$x = @("a", "b"); $nums = @(1, 2, 3)"#,
        r#""iex""#,
        r#"'[IO.File]::Delete $env:PATH = 1'"#,
        r#"$dir | Out-String"#,
        r#"${env:TEMP} | Out-String"#,
    ] {
        assert_eq!(
            evaluate(&default_policy, cmd, "pwsh"),
            Decision::Allow,
            "default policy should allow pwsh statement: {cmd}"
        );
        assert_eq!(
            evaluate(&whitelist, cmd, "pwsh"),
            Decision::Allow,
            "whitelist policy should allow pwsh statement: {cmd}"
        );
    }

    // 管道右段未在白名单中的命令仍被独立拦截
    let pipe_unmatched = denied_of(evaluate(&whitelist, "$dir | Write-Host", "pwsh"));
    assert!(pipe_unmatched.contains("Write-Host") || pipe_unmatched.contains("write-host"));

    // 比较表达式 `$a == 1` / `$a==1` / `$a != 1` 绝不能误判为赋值静默放行
    for cmp_cmd in ["$a == 1", "$a==1", "$a != 1", "$a!=1", "$obj.Prop = 1", "$arr[0] = 1"] {
        let dec = evaluate(&default_policy, cmp_cmd, "pwsh");
        assert!(
            matches!(dec, Decision::Deny(_)),
            "非标量安全变量赋值不得被当作赋值剥离放行: {cmp_cmd} => {dec:?}"
        );
    }
}

#[test]
fn pwsh_search_path_env_assignments_require_approval_across_all_channels() {
    let default_policy = CommandPolicySpec::default();

    for hijack_cmd in [
        r#"$env:PATH = "C:\evil""#,
        r#"${env:PATH} = "C:\evil""#,
        r#"$ENV:Path += ";C:\evil""#,
        r#"$env:PATHEXT = ".EVIL;.EXE""#,
        r#"${ENV:pathext} += ";.FOO""#,
        r#"$env:PSModulePath = "C:\evil_modules""#,
        r#"${env:PSModulePath} = "C:\evil_modules""#,
        r#"$a = $env:PATH = (Get-Location)"#,
        r#"$a=$env:PSModulePath=@(Get-Location)"#,
        r#"if ($env:PATH = "C:\evil") { Write-Output "ok" }"#,
        r#"if (${env:PATHEXT} = ".bat") { Write-Output "ok" }"#,
    ] {
        let (reason, _, hits) = asked_of(evaluate(&default_policy, hijack_cmd, "pwsh"));
        assert!(
            hits.iter().any(|h| h.grant_key == "builtin:pwsh_env_hijack"),
            "搜索路径环境变量篡改应命中 builtin:pwsh_env_hijack: {hijack_cmd} => hits={hits:?}, reason={reason}"
        );
    }

    // 若右侧还包含内置硬拒绝命令，Deny 必须优先于 Ask
    let deny_msg = denied_of(evaluate(
        &default_policy,
        r#"$env:PATH = (format c:)"#,
        "pwsh",
    ));
    assert!(deny_msg.contains("磁盘"), "{deny_msg}");
}

#[test]
fn pwsh_dotnet_static_member_access_requires_approval_across_all_channels() {
    let default_policy = CommandPolicySpec::default();

    for dotnet_cmd in [
        r#"$x = [IO.File]::Delete("a")"#,
        r#"$x=[IO.File]::Delete("a")"#,
        r#"$f = [IO.File]::Delete"#,
        r#"$f=[System.IO.File]::Delete"#,
        r#"([IO.File]::Delete)"#,
        r#"@([IO.File]::Delete)"#,
        r#"[Environment]::CurrentDirectory = "C:\""#,
        r#"if ([Environment]::CurrentDirectory = "C:\") { Write-Output "ok" }"#,
        r#"if ([IntPtr]::Size -eq 8) { Write-Output "x64" }"#,
        r#"Write-Output [Environment]::MachineName"#,
        r#""user=$([Environment]::UserName)""#,
        r#"[Collections.Generic.List[string]]::new()"#,
    ] {
        let (reason, _, hits) = asked_of(evaluate(&default_policy, dotnet_cmd, "pwsh"));
        assert!(
            hits.iter().any(|h| h.grant_key == "builtin:pwsh_method_call"),
            ".NET 静态成员访问应触发 builtin:pwsh_method_call: {dotnet_cmd} => hits={hits:?}, reason={reason}"
        );
    }

    // 静态属性赋值右侧若含内置绝对禁止命令，仍须硬拒绝（Deny > Ask）
    let deny_msg = denied_of(evaluate(
        &default_policy,
        r#"[Environment]::CurrentDirectory = format c:"#,
        "pwsh",
    ));
    assert!(deny_msg.contains("磁盘"), "{deny_msg}");
}

#[test]
fn pwsh_call_operators_obfuscated_iex_and_embedded_dangerous_commands_remain_blocked() {
    let default_policy = CommandPolicySpec::default();

    // 动态命令/脚本调用算子继续 fail-closed 硬拒绝
    for dyn_call in [
        "& $cmd",
        "& $cmd -Force x",
        r#"& "$dir/tool.exe""#,
        r#"& "$dir/a.exe" --flag"#,
        ". $script",
        ".$script",
        r#". "$dir/init.ps1""#,
        "& (Get-Command rm)",
        "& @(Get-Command rm)",
        r#". ("a.ps1")"#,
        "$x = & $cmd",
        "$x = . $script",
    ] {
        let msg = denied_of(evaluate(&default_policy, dyn_call, "pwsh"));
        assert!(
            msg.contains("无法解析"),
            "动态调用必须硬拒绝: {dyn_call} => {msg}"
        );
    }

    // `& "iex"`、`. "a.ps1"`、未加引号 `iex` / `Invoke-Expression`、反引号混淆 `i`e`x` 严禁走值表达式豁免
    let strict_whitelist = spec(&["Test-Path *"], &[], OnUnmatched::Deny);
    for indirect_exec in [
        r#"& "iex""#,
        r#"&"iex""#,
        "$x = & \"iex\"",
        r#". "a.ps1""#,
        r#"."a.ps1""#,
        "$x = . \"a.ps1\"",
        r#". "a.ps1" { Write-Output "hi" }"#,
        "iex $code",
        "Invoke-Expression $code",
        "i`e`x $code",
        "i`e`x",
    ] {
        assert_asked(indirect_exec, "pwsh", "动态");
        assert!(
            matches!(
                evaluate(&strict_whitelist, indirect_exec, "pwsh"),
                Decision::Deny(_)
            ),
            "白名单模式下间接执行命令不得被当作字面值放行: {indirect_exec}"
        );
    }

    // 赋值右侧、数组子表达式、管道右段或双引号插值 $(...) 内嵌高危删除 / 黑名单 / iex
    for embedded_rm in [
        r#"$x = Remove-Item -Recurse -Force ./dist"#,
        r#"$x = @(Remove-Item -Recurse -Force ./dist)"#,
        r#""msg=$(Remove-Item -Recurse -Force ./dist)""#,
        r#"$dir | Remove-Item -Recurse -Force"#,
    ] {
        assert_asked(embedded_rm, "pwsh", "删除");
    }

    for embedded_iex in [
        r#"$x = iex $payload"#,
        r#""msg=$(iex $payload)""#,
        r#""rm -rf /" | Invoke-Expression"#,
    ] {
        assert_asked(embedded_iex, "pwsh", "动态");
    }

    let blacklist = spec(&[], &["git push *"], OnUnmatched::Deny);
    for blacklisted in [
        "$x = git push origin main",
        "$x = @(git push origin main)",
        r#""res=$(git push origin main)""#,
    ] {
        let msg = denied_of(evaluate(&blacklist, blacklisted, "pwsh"));
        assert!(msg.contains("git push *"), "{blacklisted} => {msg}");
    }
}
