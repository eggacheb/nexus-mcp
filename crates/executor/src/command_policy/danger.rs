//! 内置危险表（`builtin_deny`）与内置审批表（`builtin_ask`）规则集。

use super::parser::ShellKind;
use super::{Segment, TargetPlatform, executable_lookup_key_for_platform};

pub(super) struct BuiltinAskMatch {
    pub(super) rule: &'static str,
    pub(super) grant_key: &'static str,
    pub(super) executable: String,
    pub(super) why: &'static str,
}

/// 第一层：内置绝对禁止表（磁盘格式化、分区重写、系统引导/注册表删除、裸块设备写入）。
/// 任何用户配置或 `approved_by_user` 都不得放行。
pub(super) fn builtin_deny(
    words: &[String],
    platform: TargetPlatform,
) -> Option<(&'static str, &'static str, &'static str)> {
    let first = words.first()?;
    let exec = executable_lookup_key_for_platform(first, platform.is_windows, platform.fold_case)
        .unwrap_or_else(|| first.clone());
    let lower = exec.to_ascii_lowercase();

    if lower == "mkfs" || lower.starts_with("mkfs.") {
        return Some((
            "文件系统格式化",
            "mkfs 会重写块设备文件系统，数据不可恢复。",
            "沙箱内没有合法的文件系统格式化场景；如确需操作磁盘，请让用户本人手动执行。",
        ));
    }

    match lower.as_str() {
        "format" => Some((
            "磁盘格式化",
            "format 会格式化磁盘卷，数据不可恢复。",
            "沙箱内没有合法的格式化场景；如确需操作磁盘，请让用户本人手动执行。",
        )),
        "diskpart" | "fdisk" | "sfdisk" | "parted" => Some((
            "磁盘分区操作",
            "分区工具会清空或改写磁盘分区表，数据不可恢复。",
            "沙箱内没有合法的分区操作场景；如确需操作磁盘，请让用户本人手动执行。",
        )),
        "bcdedit" => Some((
            "系统引导修改",
            "bcdedit 会修改 Windows 启动配置数据，可能导致系统无法启动。",
            "沙箱内禁止修改系统引导配置。",
        )),
        "reg" if words.get(1).is_some_and(|w| w.eq_ignore_ascii_case("delete")) => Some((
            "注册表批量删除",
            "reg delete 会不可恢复地删除注册表键值，且注册表位于沙箱之外。",
            "如确需清理注册表项，请让用户本人手动执行。",
        )),
        "cipher"
            if words[1..].iter().any(|w| {
                let l = w.to_ascii_lowercase();
                l == "/w" || l.starts_with("/w:")
            }) =>
        {
            Some((
                "磁盘擦除覆写",
                "cipher /w 会对整个卷执行多轮擦除写满操作。",
                "沙箱内禁止执行全盘擦除。",
            ))
        }
        "dd" if words[1..].iter().any(|w| {
            let norm = w.to_ascii_lowercase().replace('\\', "/");
            norm.starts_with("of=/dev/")
                && !matches!(
                    norm.as_str(),
                    "of=/dev/null" | "of=/dev/stdout" | "of=/dev/stderr"
                )
                || norm.starts_with("of=//./")
                || norm.starts_with("of=//?/")
                || (norm.starts_with("of=") && norm.contains("physicaldrive"))
        }) =>
        {
            Some((
                "裸设备直接写入",
                "dd 直接写入 /dev/* 或物理设备会毁坏底层分区数据。",
                "请改为写入工作区内的普通文件路径。",
            ))
        }
        _ => None,
    }
}

/// 第二层：内置审批表（递归/批量/越界删除、`shred`、`find -delete` / 破坏性 `git` / 强制终止进程）。
pub(super) fn builtin_ask(
    segment: &Segment,
    shell: ShellKind,
    platform: TargetPlatform,
) -> Option<BuiltinAskMatch> {
    let words = &segment.words;
    let first = words.first()?;
    let exec = executable_lookup_key_for_platform(first, platform.is_windows, platform.fold_case)
        .unwrap_or_else(|| first.clone());
    let lower = exec.to_ascii_lowercase();
    let args = &words[1..];

    match lower.as_str() {
        "rm" => {
            if shell == ShellKind::Pwsh {
                let parsed = parse_pwsh_remove_item_args(args);
                let path_match = classify_delete_paths(
                    &parsed.paths,
                    segment,
                    shell,
                    "rm",
                    parsed.has_batch_filter,
                    parsed.has_unknown_flag,
                );
                if parsed.is_recursive {
                    let is_outside = path_match
                        .as_ref()
                        .is_some_and(|m| m.grant_key == "builtin:outside_delete");
                    return Some(rm_recursive_ask_match(parsed.has_force, is_outside));
                }
                return path_match;
            }
            let has_rec = rm_has_flag(args, &['r', 'R'], "--recursive");
            let paths = extract_posix_delete_paths(args);
            let path_match = classify_delete_paths(&paths, segment, shell, "rm", false, false);
            if has_rec {
                let is_outside = path_match
                    .as_ref()
                    .is_some_and(|m| m.grant_key == "builtin:outside_delete");
                Some(rm_recursive_ask_match(
                    rm_has_flag(args, &['f'], "--force"),
                    is_outside,
                ))
            } else {
                path_match
            }
        }
        "rmdir" | "rd" => {
            if shell == ShellKind::Pwsh {
                let parsed = parse_pwsh_remove_item_args(args);
                let path_match = classify_delete_paths(
                    &parsed.paths,
                    segment,
                    shell,
                    &lower,
                    parsed.has_batch_filter,
                    parsed.has_unknown_flag,
                );
                if parsed.is_recursive {
                    let is_outside = path_match
                        .as_ref()
                        .is_some_and(|m| m.grant_key == "builtin:outside_delete");
                    return Some(rmdir_recursive_ask_match(lower, is_outside, true));
                }
                return path_match;
            }
            let (is_rec, paths) = parse_rmdir_args(args);
            let path_match = classify_delete_paths(&paths, segment, shell, &lower, false, false);
            if is_rec {
                let is_outside = path_match
                    .as_ref()
                    .is_some_and(|m| m.grant_key == "builtin:outside_delete");
                Some(rmdir_recursive_ask_match(lower, is_outside, false))
            } else {
                path_match
            }
        }
        "unlink" => {
            let paths = extract_posix_delete_paths(args);
            classify_delete_paths(&paths, segment, shell, "unlink", false, false)
        }
        "shred" => Some(BuiltinAskMatch {
            rule: "文件粉碎覆写 (shred)",
            grant_key: "builtin:shred",
            executable: "shred".to_string(),
            why: "shred 会多次覆写并销毁目标文件内容，数据不可恢复。",
        }),
        "del" | "erase" => {
            if shell == ShellKind::Pwsh {
                let parsed = parse_pwsh_remove_item_args(args);
                let path_match = classify_delete_paths(
                    &parsed.paths,
                    segment,
                    shell,
                    &lower,
                    parsed.has_batch_filter,
                    parsed.has_unknown_flag,
                );
                if parsed.is_recursive {
                    let is_outside = path_match
                        .as_ref()
                        .is_some_and(|m| m.grant_key == "builtin:outside_delete");
                    return Some(del_recursive_ask_match(lower, is_outside, true));
                }
                return path_match;
            }
            let (is_rec, paths) = parse_del_args(args);
            let path_match = classify_delete_paths(&paths, segment, shell, &lower, false, false);
            if is_rec {
                let is_outside = path_match
                    .as_ref()
                    .is_some_and(|m| m.grant_key == "builtin:outside_delete");
                Some(del_recursive_ask_match(lower, is_outside, false))
            } else {
                path_match
            }
        }
        "remove-item" | "ri" => {
            let parsed = parse_pwsh_remove_item_args(args);
            let path_match = classify_delete_paths(
                &parsed.paths,
                segment,
                shell,
                "remove-item",
                parsed.has_batch_filter,
                parsed.has_unknown_flag,
            );
            if parsed.is_recursive {
                let is_outside = path_match
                    .as_ref()
                    .is_some_and(|m| m.grant_key == "builtin:outside_delete");
                if is_outside {
                    Some(BuiltinAskMatch {
                        rule: "PowerShell 越界递归删除 (Remove-Item -Recurse)",
                        grant_key: "builtin:remove_item_recursive_outside",
                        executable: "remove-item".to_string(),
                        why: "Remove-Item 携带 -Recurse，属于递归删除且涉及工作区外部/动态路径，将递归删除工作区外或无法静态确认的目录树。",
                    })
                } else {
                    Some(BuiltinAskMatch {
                        rule: "PowerShell 递归删除 (Remove-Item -Recurse)",
                        grant_key: "builtin:remove_item_recursive",
                        executable: "remove-item".to_string(),
                        why: "Remove-Item 携带 -Recurse 将递归删除整棵目录树。",
                    })
                }
            } else {
                path_match
            }
        }
        "find" if args.iter().any(|a| a == "-delete") => Some(BuiltinAskMatch {
            rule: "批量查找删除 (find -delete)",
            grant_key: "builtin:find_delete",
            executable: "find".to_string(),
            why: "find -delete 会批量删除所有匹配到的文件或目录。",
        }),
        "git" => git_destructive_ask(args),
        "taskkill" | "killall" | "pkill" | "stop-process" => Some(BuiltinAskMatch {
            rule: "强制终止系统进程",
            grant_key: "builtin:process_kill",
            executable: lower,
            why: "该命令会按名称或 PID 强制终止宿主进程。",
        }),
        "eval"
        | "source"
        | "."
        | "coproc"
        | "iex"
        | "icm"
        | "saps"
        | "start"
        | "invoke-expression"
        | "invoke-command"
        | "start-process" => Some(BuiltinAskMatch {
            rule: "动态/间接命令执行",
            grant_key: "builtin:dynamic_exec",
            executable: lower,
            why: "该内置命令或 cmdlet 会动态执行脚本或外部进程，无法在执行前静态审计内部操作，需客户端确认后执行。",
        }),
        _ => None,
    }
}

fn rm_recursive_ask_match(has_force: bool, is_outside: bool) -> BuiltinAskMatch {
    match (has_force, is_outside) {
        (true, true) => BuiltinAskMatch {
            rule: "越界递归强制删除 (rm -rf)",
            grant_key: "builtin:rm_rf_outside",
            executable: "rm".to_string(),
            why: "rm 同时携带递归与强制标记，属于递归删除且涉及工作区外部/动态路径，将无确认删除工作区外或无法静态确认的目录树。",
        },
        (false, true) => BuiltinAskMatch {
            rule: "越界递归目录删除 (rm -r)",
            grant_key: "builtin:rm_rf_outside",
            executable: "rm".to_string(),
            why: "rm 携带递归标记，属于递归删除且涉及工作区外部/动态路径，将删除工作区外或无法静态确认的目录树。",
        },
        (true, false) => BuiltinAskMatch {
            rule: "递归强制删除 (rm -rf)",
            grant_key: "builtin:rm_rf",
            executable: "rm".to_string(),
            why: "rm 同时携带递归与强制标记，将无确认删除目标目录树或文件。",
        },
        (false, false) => BuiltinAskMatch {
            rule: "递归目录删除 (rm -r)",
            grant_key: "builtin:rm_rf",
            executable: "rm".to_string(),
            why: "rm 携带递归标记，将删除整棵目录树及其子文件。",
        },
    }
}

fn rmdir_recursive_ask_match(
    executable: String,
    is_outside: bool,
    is_pwsh: bool,
) -> BuiltinAskMatch {
    if is_outside {
        BuiltinAskMatch {
            rule: "越界递归删除目录树 (rmdir /s)",
            grant_key: "builtin:rmdir_recursive_outside",
            executable,
            why: "rmdir / rd 携带递归标记，属于递归删除且涉及工作区外部/动态路径，将删除工作区外或无法静态确认的整棵目录树。",
        }
    } else if is_pwsh {
        BuiltinAskMatch {
            rule: "递归删除目录树 (rmdir /s)",
            grant_key: "builtin:rmdir_recursive",
            executable,
            why: "rmdir / rd 携带递归标记将删除整棵目录树及其中所有文件。",
        }
    } else {
        BuiltinAskMatch {
            rule: "递归删除目录树 (rmdir /s)",
            grant_key: "builtin:rmdir_recursive",
            executable,
            why: "rmdir / rd 携带 /s 将递归删除整棵目录树及其中所有文件。",
        }
    }
}

fn del_recursive_ask_match(
    executable: String,
    is_outside: bool,
    is_pwsh: bool,
) -> BuiltinAskMatch {
    if is_outside {
        BuiltinAskMatch {
            rule: "越界递归删除文件 (del /s)",
            grant_key: "builtin:del_recursive_outside",
            executable,
            why: "del / erase 携带递归标记，属于递归删除且涉及工作区外部/动态路径，将删除工作区外或无法静态确认的目标文件。",
        }
    } else if is_pwsh {
        BuiltinAskMatch {
            rule: "递归删除文件 (del /s)",
            grant_key: "builtin:del_recursive",
            executable,
            why: "del / erase 携带递归标记将删除所在目录及所有子目录中的目标文件。",
        }
    } else {
        BuiltinAskMatch {
            rule: "递归删除文件 (del /s)",
            grant_key: "builtin:del_recursive",
            executable,
            why: "del / erase 携带 /s 将递归删除所在目录及所有子目录中的目标文件。",
        }
    }
}

fn rm_has_flag(args: &[String], short_chars: &[char], long: &str) -> bool {
    args.iter()
        .take_while(|arg| arg.as_str() != "--")
        .any(|arg| {
            arg.eq_ignore_ascii_case(long)
                || (arg.starts_with('-')
                    && !arg.starts_with("--")
                    && arg[1..]
                        .chars()
                        .any(|c| short_chars.iter().any(|s| s.eq_ignore_ascii_case(&c))))
        })
}

fn extract_posix_delete_paths(args: &[String]) -> Vec<String> {
    let mut paths = Vec::new();
    let mut after_dd = false;
    for arg in args {
        if !after_dd && arg == "--" {
            after_dd = true;
            continue;
        }
        if !after_dd && arg.starts_with('-') && arg != "-" {
            continue;
        }
        paths.push(arg.clone());
    }
    paths
}

fn parse_rmdir_args(args: &[String]) -> (bool, Vec<String>) {
    let mut is_rec = false;
    let mut paths = Vec::new();
    let mut after_dd = false;
    for arg in args {
        if !after_dd && arg == "--" {
            after_dd = true;
            continue;
        }
        if !after_dd {
            let lower = arg.to_ascii_lowercase();
            // 识别 cmd 风格开关（/s、/q、/s/q、/sq、/qs、//s、-s、-q）及 POSIX rmdir 选项
            if let Some(sw) = parse_cmd_flag_group(&lower, &['s', 'q']) {
                if sw.contains(&'s') {
                    is_rec = true;
                }
                continue;
            }
            if matches!(
                lower.as_str(),
                "-p" | "-v" | "-pv" | "-vp" | "--parents" | "--verbose" | "--ignore-fail-on-non-empty"
            ) {
                continue;
            }
            if lower.starts_with('-') && lower != "-" {
                continue;
            }
        }
        paths.push(arg.clone());
    }
    (is_rec, paths)
}

fn parse_del_args(args: &[String]) -> (bool, Vec<String>) {
    let mut is_rec = false;
    let mut paths = Vec::new();
    for arg in args {
        let lower = arg.to_ascii_lowercase();
        if let Some(rec) = parse_del_switch(&lower) {
            if rec {
                is_rec = true;
            }
            continue;
        }
        paths.push(arg.clone());
    }
    (is_rec, paths)
}

fn strip_cmd_switch_prefix(lower: &str) -> Option<&str> {
    let rest = if let Some(s) = lower.strip_prefix("//") {
        s
    } else if let Some(s) = lower.strip_prefix('/') {
        s
    } else {
        let s = lower.strip_prefix('-')?;
        if s.starts_with('-') {
            return None;
        }
        s
    };
    (!rest.is_empty()).then_some(rest)
}

/// 识别 `cmd` 风格的短开关组（如 `/s`、`/q`、`/s/q`、`/sq`、`-s`、`//s`），返回命中的开关字母集合；
/// 非合法开关（如 POSIX 绝对路径 `/tmp/foo`）返回 `None`，交由路径校验 fail-closed 拦截。
fn parse_cmd_flag_group(lower: &str, allowed: &[char]) -> Option<Vec<char>> {
    let rest = strip_cmd_switch_prefix(lower)?;
    let mut found = Vec::new();
    for part in rest.split('/') {
        if part.is_empty() {
            return None;
        }
        for ch in part.chars() {
            if !allowed.contains(&ch) {
                return None;
            }
            found.push(ch);
        }
    }
    Some(found)
}

/// 识别 `del` / `erase` 合法开关（`/p`、`/f`、`/s`、`/q`、`/a[:attrs]` 及黏连或 `-` 形式）。
/// 返回 `Some(is_recursive)` 表示为开关，返回 `None` 表示非开关（视为目标路径）。
fn parse_del_switch(lower: &str) -> Option<bool> {
    let rest = strip_cmd_switch_prefix(lower)?;
    let mut is_rec = false;
    for part in rest.split('/') {
        if part.is_empty() {
            return None;
        }
        if part == "a" || part.starts_with("a:") {
            continue;
        }
        for ch in part.chars() {
            match ch {
                's' => is_rec = true,
                'p' | 'f' | 'q' => {}
                _ => return None,
            }
        }
    }
    Some(is_rec)
}

struct ParsedPwshRemoveItem {
    is_recursive: bool,
    has_force: bool,
    has_batch_filter: bool,
    has_unknown_flag: bool,
    paths: Vec<String>,
}

fn pwsh_flag_matches(flag: &str, min_prefix: &str, full: &str) -> bool {
    flag.starts_with(min_prefix) && full.starts_with(flag)
}

fn push_pwsh_comma_paths(out: &mut Vec<String>, raw: &str) {
    for part in raw.split(',') {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }
}

fn parse_pwsh_remove_item_args(args: &[String]) -> ParsedPwshRemoveItem {
    let mut parsed = ParsedPwshRemoveItem {
        is_recursive: false,
        has_force: false,
        has_batch_filter: false,
        has_unknown_flag: false,
        paths: Vec::new(),
    };
    let mut after_dd = false;
    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        if !after_dd && arg == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if after_dd || !arg.starts_with('-') || arg == "-" {
            if arg != "," {
                push_pwsh_comma_paths(&mut parsed.paths, arg);
            }
            i += 1;
            continue;
        }

        let lower = arg.to_ascii_lowercase();
        let (flag, inline_val) = match lower.split_once(':') {
            Some((f, _)) => (f, Some(&arg[f.len() + 1..])),
            None => (lower.as_str(), None),
        };

        // 递归开关：-r / -re / -rec ... -recurse
        if flag == "-r" || pwsh_flag_matches(flag, "-re", "-recurse") {
            let explicit_false = inline_val.is_some_and(|v| {
                let vl = v.trim().to_ascii_lowercase();
                matches!(vl.as_str(), "$false" | "false" | "0")
            });
            if !explicit_false {
                parsed.is_recursive = true;
            }
            i += 1;
            continue;
        }

        // 路径参数：-Path / -LiteralPath（含缩写、:value 内联与逗号列表；-pa 与 -PassThru 存在歧义，留给 fail-closed）
        if pwsh_flag_matches(flag, "-pat", "-path")
            || flag == "-lp"
            || flag == "-pspath"
            || pwsh_flag_matches(flag, "-li", "-literalpath")
        {
            if let Some(val) = inline_val {
                if val.trim().is_empty() {
                    parsed.has_unknown_flag = true;
                } else {
                    push_pwsh_comma_paths(&mut parsed.paths, val);
                }
                i += 1;
            } else if i + 1 < args.len() {
                i += 1;
                push_pwsh_comma_paths(&mut parsed.paths, &args[i]);
                // 支持 `-Path a.txt, b.txt` 或 `-Path a.txt , b.txt`
                while i + 1 < args.len() {
                    if args[i].ends_with(',') {
                        i += 1;
                        push_pwsh_comma_paths(&mut parsed.paths, &args[i]);
                    } else if args[i + 1] == "," && i + 2 < args.len() {
                        i += 2;
                        push_pwsh_comma_paths(&mut parsed.paths, &args[i]);
                    } else if args[i + 1].starts_with(',') {
                        i += 1;
                        push_pwsh_comma_paths(&mut parsed.paths, &args[i]);
                    } else {
                        break;
                    }
                }
                i += 1;
            } else {
                parsed.has_unknown_flag = true;
                i += 1;
            }
            continue;
        }

        // 批量筛选参数：-Include / -Exclude / -Filter
        if pwsh_flag_matches(flag, "-inc", "-include")
            || pwsh_flag_matches(flag, "-exc", "-exclude")
            || pwsh_flag_matches(flag, "-fi", "-filter")
        {
            parsed.has_batch_filter = true;
            if inline_val.is_none() && i + 1 < args.len() {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }

        // 已知无值布尔开关
        if flag == "-fo" || pwsh_flag_matches(flag, "-for", "-force") {
            parsed.has_force = true;
            i += 1;
            continue;
        }
        if matches!(flag, "-cf" | "-wi" | "-vb" | "-db")
            || pwsh_flag_matches(flag, "-con", "-confirm")
            || pwsh_flag_matches(flag, "-wh", "-whatif")
            || pwsh_flag_matches(flag, "-v", "-verbose")
            || pwsh_flag_matches(flag, "-d", "-debug")
            || pwsh_flag_matches(flag, "-pas", "-passthru")
            || pwsh_flag_matches(flag, "-use", "-usetransaction")
        {
            i += 1;
            continue;
        }

        // 已知带单值的 PowerShell 通用参数
        if matches!(
            flag,
            "-ea" | "-wa" | "-infa" | "-ev" | "-wv" | "-ov" | "-ob" | "-pv"
        ) || pwsh_flag_matches(flag, "-errora", "-erroraction")
            || pwsh_flag_matches(flag, "-warninga", "-warningaction")
            || pwsh_flag_matches(flag, "-informationa", "-informationaction")
            || pwsh_flag_matches(flag, "-progressa", "-progressaction")
            || pwsh_flag_matches(flag, "-errorv", "-errorvariable")
            || pwsh_flag_matches(flag, "-warningv", "-warningvariable")
            || pwsh_flag_matches(flag, "-outv", "-outvariable")
            || pwsh_flag_matches(flag, "-outb", "-outbuffer")
            || pwsh_flag_matches(flag, "-pipelinev", "-pipelinevariable")
            || pwsh_flag_matches(flag, "-st", "-stream")
            || pwsh_flag_matches(flag, "-cr", "-credential")
        {
            if inline_val.is_none() && i + 1 < args.len() {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }

        // 无法识别且可能吞并路径值的开关：fail-closed
        parsed.has_unknown_flag = true;
        i += 1;
    }
    parsed
}

fn has_cmd_env_var(path: &str) -> bool {
    let bytes = path.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(rel_end) = bytes[i + 1..].iter().position(|&b| b == b'%')
        {
            let inner = &path[i + 1..i + 1 + rel_end];
            if !inner.is_empty() && !inner.chars().any(char::is_whitespace) {
                return true;
            }
            i += 1 + rel_end + 1;
            continue;
        }
        i += 1;
    }
    false
}

fn is_single_path_outside_or_dynamic(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    // 变量或命令替换
    if path.contains('$') || path.contains('`') || has_cmd_env_var(path) {
        return true;
    }
    // 根路径、UNC 路径、家目录
    if path.starts_with('/') || path.starts_with('\\') || path.starts_with('~') {
        return true;
    }
    // Windows 盘符路径（含绝对与盘符相对路径 C:foo）
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    // `..` 路径段
    path.split(['/', '\\']).any(|seg| seg == "..")
}

fn split_brace_parts(word: &str) -> Option<(&str, &str, &str)> {
    let open = word.find('{')?;
    let rel_close = word[open + 1..].rfind('}')?;
    let prefix = &word[..open];
    let inner = &word[open + 1..open + 1 + rel_close];
    let suffix = &word[open + 1 + rel_close + 1..];
    Some((prefix, inner, suffix))
}

/// 检测非 PowerShell 下是否包含有效花括号展开（`{...,...}` 或 `{... .. ...}`）。
fn is_brace_expansion(word: &str) -> bool {
    split_brace_parts(word).is_some_and(|(_, inner, _)| inner.contains(',') || inner.contains(".."))
}

/// 若路径含未引号花括号展开，拆解花括号内各分支并检查任一分支是否越界/动态（含嵌套花括号与多组相邻花括号如 `rm a/{.,}{.,.}/x`）。
fn brace_branches_outside_or_dynamic(word: &str) -> bool {
    if word.contains("}{") {
        return true;
    }
    let Some((prefix, inner, suffix)) = split_brace_parts(word) else {
        return false;
    };
    for branch in inner.split(',') {
        let cleaned = branch.replace(['{', '}'], "");
        let expanded = format!("{prefix}{cleaned}{suffix}");
        if is_single_path_outside_or_dynamic(&expanded) {
            return true;
        }
    }
    false
}

/// 按 ADR-0022 统一口径评估非递归删除命令的目标路径：
/// 优先级：越界/动态（`builtin:outside_delete`） > 批量（`builtin:batch_delete`） > 放行（`None`）。
fn classify_delete_paths(
    paths: &[String],
    segment: &Segment,
    shell: ShellKind,
    executable: &str,
    has_batch_filter: bool,
    has_unknown_flag: bool,
) -> Option<BuiltinAskMatch> {
    let mut is_outside = has_unknown_flag;
    let mut is_batch = has_batch_filter || segment.batch_driven;

    for path in paths {
        if is_single_path_outside_or_dynamic(path) {
            is_outside = true;
            continue;
        }
        let has_unquoted_brace = shell != ShellKind::Pwsh
            && segment.unquoted_brace_words.iter().any(|w| w == path)
            && is_brace_expansion(path);
        if has_unquoted_brace {
            if brace_branches_outside_or_dynamic(path) {
                is_outside = true;
            } else {
                is_batch = true;
            }
        }
        if path.contains('*') || path.contains('?') || path.contains('[') {
            is_batch = true;
        }
    }

    if is_outside {
        return Some(BuiltinAskMatch {
            rule: "越界或动态路径删除",
            grant_key: "builtin:outside_delete",
            executable: executable.to_string(),
            why: "删除目标包含工作区外路径、动态变量/命令替换或无法静态确认的开关，需审批小窗确认后执行。",
        });
    }
    if is_batch {
        return Some(BuiltinAskMatch {
            rule: "批量文件删除",
            grant_key: "builtin:batch_delete",
            executable: executable.to_string(),
            why: "该删除命令包含通配符、花括号展开、筛选参数或由 xargs / find -exec 批量驱动，需审批小窗确认后执行。",
        });
    }
    None
}

fn git_destructive_ask(args: &[String]) -> Option<BuiltinAskMatch> {
    // 跳过 git 全局参数（如 -C <dir>、-c key=val、--git-dir=...、--no-pager）定位真实子命令
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if matches!(a, "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace") {
            i += 2;
            continue;
        }
        if a.starts_with('-') {
            i += 1;
            continue;
        }
        break;
    }
    let sub = args.get(i)?.to_ascii_lowercase();
    let sub_args = &args[i + 1..];

    match sub.as_str() {
        "reset"
            if sub_args
                .iter()
                .take_while(|a| a.as_str() != "--")
                .any(|a| matches!(a.as_str(), "--hard" | "--merge")) =>
        {
            Some(BuiltinAskMatch {
                rule: "Git 重置工作区 (git reset --hard)",
                grant_key: "builtin:git_reset_hard",
                executable: "git".to_string(),
                why: "git reset --hard/--merge 会丢弃未提交的工作区与暂存区修改。",
            })
        }
        "clean" => {
            let pre_dd: Vec<&String> = sub_args.iter().take_while(|a| a.as_str() != "--").collect();
            let is_dry_run = pre_dd.iter().any(|a| {
                a.as_str() == "--dry-run"
                    || (a.starts_with('-') && !a.starts_with("--") && a[1..].contains('n'))
            });
            let has_force = pre_dd.iter().any(|a| {
                a.as_str() == "--force"
                    || (a.starts_with('-') && !a.starts_with("--") && a[1..].contains('f'))
            });
            if has_force && !is_dry_run {
                Some(BuiltinAskMatch {
                    rule: "Git 清理未跟踪文件 (git clean -f)",
                    grant_key: "builtin:git_clean",
                    executable: "git".to_string(),
                    why: "git clean -f 会永久删除工作区内未受版本控制的文件。",
                })
            } else {
                None
            }
        }
        "checkout" => {
            let has_dd = sub_args.iter().any(|a| a == "--");
            let has_force = sub_args
                .iter()
                .take_while(|a| a.as_str() != "--")
                .any(|a| a == "-f" || a == "--force");
            if has_dd || has_force {
                Some(BuiltinAskMatch {
                    rule: "Git 丢弃工作区修改 (git checkout --/-f)",
                    grant_key: "builtin:git_checkout_discard",
                    executable: "git".to_string(),
                    why: "git checkout -- / -f 会用版本库内容覆盖本地未提交的修改。",
                })
            } else {
                None
            }
        }
        "restore" => {
            let pre_dd: Vec<&String> = sub_args.iter().take_while(|a| a.as_str() != "--").collect();
            let has_staged = pre_dd
                .iter()
                .any(|a| a.as_str() == "--staged" || (a.starts_with('-') && !a.starts_with("--") && a[1..].contains('S')));
            let has_worktree = pre_dd
                .iter()
                .any(|a| a.as_str() == "--worktree" || (a.starts_with('-') && !a.starts_with("--") && a[1..].contains('W')));
            if !has_staged || has_worktree {
                Some(BuiltinAskMatch {
                    rule: "Git 还原丢弃工作区修改 (git restore)",
                    grant_key: "builtin:git_restore_worktree",
                    executable: "git".to_string(),
                    why: "git restore（未仅限 --staged）会覆盖并丢弃本地工作区未提交的修改。",
                })
            } else {
                None
            }
        }
        "push" => {
            let pre_dd: Vec<&String> = sub_args.iter().take_while(|a| a.as_str() != "--").collect();
            let has_force_flag = pre_dd.iter().any(|a| {
                a.as_str() == "--force"
                    || a.starts_with("--force-with-lease")
                    || a.as_str() == "--force-if-includes"
                    || (a.starts_with('-') && !a.starts_with("--") && a[1..].contains('f'))
            });
            let has_plus_refspec = sub_args
                .iter()
                .any(|a| a.starts_with('+') && a.len() > 1 && !a.starts_with("+-"));
            if has_force_flag || has_plus_refspec {
                Some(BuiltinAskMatch {
                    rule: "Git 强制推送 (git push --force)",
                    grant_key: "builtin:git_push_force",
                    executable: "git".to_string(),
                    why: "git push --force / +ref 会改写远端分支历史，可能导致协作者提交丢失。",
                })
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::{CommandPolicySpec, Decision, TargetPlatform, evaluate_for_platform};

    fn win_platform() -> TargetPlatform {
        TargetPlatform {
            is_windows: true,
            fold_case: true,
        }
    }

    fn linux_platform() -> TargetPlatform {
        TargetPlatform {
            is_windows: false,
            fold_case: false,
        }
    }

    fn assert_recursive_grant(
        cmd: &str,
        shell: &str,
        platform: TargetPlatform,
        expected_key: &str,
        expect_outside_reason: bool,
    ) {
        let dec = evaluate_for_platform(&CommandPolicySpec::default(), cmd, shell, platform);
        match dec {
            Decision::Ask { hits, reason, .. } => {
                assert!(
                    hits.iter().any(|h| h.grant_key == expected_key),
                    "命令 {cmd:?} ({shell}) 预期 grant_key={expected_key}，实际 hits={hits:?}"
                );
                if expect_outside_reason {
                    assert!(
                        reason.contains("递归删除且涉及工作区外部/动态路径"),
                        "越界递归删除理由应明确标注外部/动态路径: {reason}"
                    );
                }
            }
            other => panic!("命令 {cmd:?} ({shell}) 预期 Ask({expected_key})，实际 {other:?}"),
        }
    }

    #[test]
    fn recursive_delete_outside_or_dynamic_uses_isolated_outside_grant_keys() {
        // 工作区内递归删除仍归入常规递归 grant_key
        assert_recursive_grant("rm -rf ./dist", "git-bash", win_platform(), "builtin:rm_rf", false);
        assert_recursive_grant("rm -rf dist", "bash", linux_platform(), "builtin:rm_rf", false);
        assert_recursive_grant(
            "cmd /c rmdir /s /q build",
            "git-bash",
            win_platform(),
            "builtin:rmdir_recursive",
            false,
        );
        assert_recursive_grant(
            "cmd /c del /s /q tmp.log",
            "git-bash",
            win_platform(),
            "builtin:del_recursive",
            false,
        );
        assert_recursive_grant(
            "Remove-Item -Recurse -Force ./dist",
            "pwsh",
            win_platform(),
            "builtin:remove_item_recursive",
            false,
        );

        // 越界/动态递归删除绝不复用工作区内 grant_key
        for cmd in [
            "rm -rf /outside",
            "rm -rf ../../other",
            "rm -r ~/secrets",
            "rm -rf $TARGET_DIR",
            "rm -rf {../a,b}",
            "rm -rf ../*.txt",
        ] {
            assert_recursive_grant(cmd, "git-bash", win_platform(), "builtin:rm_rf_outside", true);
        }
        assert_recursive_grant(
            "rm -rf /outside",
            "bash",
            linux_platform(),
            "builtin:rm_rf_outside",
            true,
        );
        assert_recursive_grant(
            "rm -Recurse -Force ../other",
            "pwsh",
            win_platform(),
            "builtin:rm_rf_outside",
            true,
        );

        for cmd in [
            "cmd /c rmdir /s /q ../other",
            "cmd /c rd /s C:\\outside",
            "cmd /c rmdir /s %TEMP%\\dir",
        ] {
            assert_recursive_grant(
                cmd,
                "git-bash",
                win_platform(),
                "builtin:rmdir_recursive_outside",
                true,
            );
        }
        assert_recursive_grant(
            "rd -Recurse ../other",
            "pwsh",
            win_platform(),
            "builtin:rmdir_recursive_outside",
            true,
        );

        for cmd in [
            "cmd /c del /s /q ../other\\*.log",
            "cmd /c erase /s C:\\outside\\a.tmp",
            "cmd /c del /s %TEMP%\\*.tmp",
        ] {
            assert_recursive_grant(
                cmd,
                "git-bash",
                win_platform(),
                "builtin:del_recursive_outside",
                true,
            );
        }
        assert_recursive_grant(
            "del -Recurse ../other",
            "pwsh",
            win_platform(),
            "builtin:del_recursive_outside",
            true,
        );

        for cmd in [
            "Remove-Item -Recurse -Force ../other",
            "Remove-Item -Recurse C:\\outside",
            "Remove-Item -Recurse $dir",
            "ri -r -UnknownFlag ./dist",
        ] {
            assert_recursive_grant(
                cmd,
                "pwsh",
                win_platform(),
                "builtin:remove_item_recursive_outside",
                true,
            );
        }
    }
}
