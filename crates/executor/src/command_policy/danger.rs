//! 内置硬拦截（`builtin_deny`）与内置客户端弹窗授权（`builtin_ask`）规则集。

use super::parser::ShellKind;
use super::{TargetPlatform, executable_lookup_key_for_platform};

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

/// 第二层：内置高危操作客户端弹窗授权表（`rm` / `del` / `Remove-Item` / `rmdir` / 破坏性 `git` / 强杀进程）。
pub(super) fn builtin_ask(
    words: &[String],
    shell: ShellKind,
    platform: TargetPlatform,
) -> Option<BuiltinAskMatch> {
    let first = words.first()?;
    let exec = executable_lookup_key_for_platform(first, platform.is_windows, platform.fold_case)
        .unwrap_or_else(|| first.clone());
    let lower = exec.to_ascii_lowercase();
    let args = &words[1..];

    match lower.as_str() {
        "rm" => {
            let has_rec = rm_has_flag(args, &['r', 'R'], "--recursive")
                || (shell == ShellKind::Pwsh
                    && args.iter().any(|a| {
                        let l = a.to_ascii_lowercase();
                        l == "-r" || (l.starts_with("-rec") && "-recurse".starts_with(&l))
                    }));
            let has_force = rm_has_flag(args, &['f'], "--force")
                || (shell == ShellKind::Pwsh
                    && args.iter().any(|a| {
                        let l = a.to_ascii_lowercase();
                        l == "-fo" || (l.starts_with("-for") && "-force".starts_with(&l))
                    }));
            if has_rec && has_force {
                Some(BuiltinAskMatch {
                    rule: "递归强制删除 (rm -rf)",
                    grant_key: "builtin:rm_rf",
                    executable: "rm".to_string(),
                    why: "rm 同时携带递归与强制标记，将无确认删除目标目录树或文件。",
                })
            } else if has_rec {
                Some(BuiltinAskMatch {
                    rule: "递归目录删除 (rm -r)",
                    grant_key: "builtin:rm_rf",
                    executable: "rm".to_string(),
                    why: "rm 携带递归标记，将删除整棵目录树及其子文件。",
                })
            } else {
                Some(BuiltinAskMatch {
                    rule: "文件/目录删除 (rm)",
                    grant_key: "builtin:rm",
                    executable: "rm".to_string(),
                    why: "rm 将直接删除工作区文件或目录，需在客户端确认后执行。",
                })
            }
        }
        "rmdir" | "rd" => {
            let is_rec = args.iter().any(|a| {
                let l = a.to_ascii_lowercase();
                l == "/s" || l == "-s" || l.starts_with("/s/")
            });
            if is_rec {
                Some(BuiltinAskMatch {
                    rule: "递归删除目录树 (rmdir /s)",
                    grant_key: "builtin:rmdir_recursive",
                    executable: lower,
                    why: "rmdir / rd 携带 /s 将递归删除整棵目录树及其中所有文件。",
                })
            } else {
                Some(BuiltinAskMatch {
                    rule: "目录删除 (rmdir/rd)",
                    grant_key: "builtin:rmdir",
                    executable: lower,
                    why: "rmdir / rd 将删除目标目录。",
                })
            }
        }
        "unlink" | "shred" => Some(BuiltinAskMatch {
            rule: "文件删除/粉碎 (unlink/shred)",
            grant_key: "builtin:unlink",
            executable: lower,
            why: "该命令将直接移除或覆写磁盘文件，需确认后执行。",
        }),
        "del" | "erase" => Some(BuiltinAskMatch {
            rule: "文件删除 (del/erase)",
            grant_key: "builtin:del",
            executable: lower,
            why: "del / erase 将删除目标文件，需确认后执行。",
        }),
        "remove-item" | "ri" => {
            let is_rec = args.iter().any(|a| {
                let l = a.to_ascii_lowercase();
                l == "-r" || (l.starts_with("-rec") && "-recurse".starts_with(&l))
            });
            if is_rec {
                Some(BuiltinAskMatch {
                    rule: "PowerShell 递归删除 (Remove-Item -Recurse)",
                    grant_key: "builtin:remove_item_recursive",
                    executable: "remove-item".to_string(),
                    why: "Remove-Item 携带 -Recurse 将递归删除整棵目录树。",
                })
            } else {
                Some(BuiltinAskMatch {
                    rule: "PowerShell 删除项 (Remove-Item)",
                    grant_key: "builtin:remove_item",
                    executable: "remove-item".to_string(),
                    why: "Remove-Item 将删除目标文件或目录，需在客户端确认后执行。",
                })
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
