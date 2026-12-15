use super::executable_lookup_key;
use super::parser::ShellKind;

/// cmd.exe / pwsh 显式包裹的规则在任何 shell 下都生效。
pub(super) fn builtin_danger(words: &[String], shell: ShellKind) -> Option<(&'static str, &'static str, &'static str)> {
    let first = words.first()?;
    let exec = executable_lookup_key(first).unwrap_or_else(|| first.clone());
    match exec.as_str() {
        "rm" if shell == ShellKind::GitBash
            && rm_has_flag(&words[1..], &['r', 'R'], "--recursive")
            && rm_has_flag(&words[1..], &['f'], "--force") => {
            Some((
                "递归强制删除",
                "rm 同时带递归与强制标记，会不可恢复地删除整棵目录树，且不经过任何确认。",
                "改为逐个文件或子目录删除（不带 -f），或分步执行；确需整体清空目录树时，请让用户本人在沙箱外手动执行。",
            ))
        }
        "format" => Some((
            "磁盘格式化",
            "format 会格式化磁盘卷，数据不可恢复。",
            "沙箱内没有合法的格式化场景；如确需操作磁盘，请让用户本人手动执行。",
        )),
        "diskpart" => Some((
            "磁盘分区操作",
            "diskpart 可以清空/重写磁盘分区（clean 等），数据不可恢复。",
            "沙箱内没有合法的分区操作场景；如确需操作磁盘，请让用户本人手动执行。",
        )),
        "reg" if words.get(1).map(|w| w.eq_ignore_ascii_case("delete")).unwrap_or(false) => Some((
            "注册表批量删除",
            "reg delete 会不可恢复地删除注册表键值，且注册表位于沙箱之外。",
            "如确需清理注册表项，请让用户本人手动执行。",
        )),
        "cmd" => {
            let (rule, why, alt) = cmd_internal_danger(words)?;
            Some((rule, why, alt))
        }
        "pwsh" | "powershell" => {
            let (rule, why, alt) = powershell_wrapper_danger(words)?;
            Some((rule, why, alt))
        }
        _ if shell == ShellKind::Pwsh => {
            let (rule, why, alt) = powershell_force_delete(words)?;
            Some((rule, why, alt))
        }
        _ => None,
    }
}

/// rm 参数扫描（照 codex rm_args_include_force_option 的形态扩展）：
/// 扫描 `--` 之前的全部参数，组合短 flag（如 -rf）与长选项都识别。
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

/// cmd /c 内部的删除类规则（照 codex is_dangerous_cmd 的结构）。
pub(super) fn cmd_internal_danger(words: &[String]) -> Option<(&'static str, &'static str, &'static str)> {
    let mut iter = words[1..].iter();
    for arg in iter.by_ref() {
        let lower = arg.to_ascii_lowercase();
        match lower.as_str() {
            "/c" | "/r" | "-c" => break,
            _ if lower.starts_with('/') => continue,
            // /c 之前的未知 token：结构不明，放弃判定
            _ => return None,
        }
    }
    let rest: Vec<String> = iter.cloned().collect();
    if rest.is_empty() {
        return None;
    }
    let mut tokens: Vec<String> = match rest.as_slice() {
        [only] => shlex::split(only).unwrap_or_else(|| vec![only.clone()]),
        _ => rest.clone(),
    };
    tokens = tokens.iter().flat_map(|t| split_embedded_cmd_operators(t)).collect();

    const SEPARATORS: [&str; 4] = ["&", "&&", "|", "||"];
    for segment in tokens.split(|t| SEPARATORS.contains(&t.as_str())) {
        let Some(cmd) = segment.first() else {
            continue;
        };
        let Some(exec) = executable_lookup_key(cmd) else {
            continue;
        };
        let has_flag = |flag: &str| segment[1..].iter().any(|a| a.eq_ignore_ascii_case(flag));
        if matches!(exec.as_str(), "del" | "erase") && has_flag("/f") {
            return Some((
                "强制删除文件",
                "cmd del/erase 带 /f 会无确认强制删除文件。",
                "去掉 /f 改为常规删除，或逐个文件处理；确需批量强制删除请让用户本人执行。",
            ));
        }
        if matches!(exec.as_str(), "rd" | "rmdir") && has_flag("/s") && has_flag("/q") {
            return Some((
                "递归删除目录",
                "cmd rd/rmdir 带 /s /q 会无确认递归删除整棵目录树。",
                "逐层删除子项，或去掉 /s /q；确需整体删除目录树请让用户本人执行。",
            ));
        }
    }
    None
}

/// 切分黏连在 token 里的 CMD 运算符，如 `echo hi&del` → ["echo hi", "&", "del"]
/// （照 codex split_embedded_cmd_operators）。
fn split_embedded_cmd_operators(token: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let chars: Vec<char> = token.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '&' || ch == '|' {
            if i > start {
                parts.push(chars[start..i].iter().collect());
            }
            if chars.get(i + 1) == Some(&ch) {
                i += 1;
            }
            parts.push(ch.to_string());
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }
    if start < chars.len() {
        parts.push(chars[start..].iter().collect());
    }
    parts.retain(|s| !s.trim().is_empty());
    parts
}

/// 显式包一层 pwsh/powershell 时检查 -Command 的脚本内容
/// （照 codex parse_powershell_invocation 的形状做简化：取 -Command/-c 的下一个词）。
pub(super) fn powershell_wrapper_danger(words: &[String]) -> Option<(&'static str, &'static str, &'static str)> {
    for (index, arg) in words[1..].iter().enumerate() {
        let lower = arg.to_ascii_lowercase();
        if matches!(lower.as_str(), "-command" | "/command" | "-c") {
            let script = words.get(index + 2)?;
            let tokens = shlex::split(script).unwrap_or_else(|| vec![script.clone()]);
            return powershell_force_delete(&tokens);
        }
    }
    None
}

const DELETE_CMDLETS: [&str; 7] = ["remove-item", "ri", "rm", "del", "erase", "rd", "rmdir"];

/// PowerShell 强制删除判定（照 codex has_force_delete_cmdlet 的分段启发式）：
/// 按硬分隔符（; | & 换行 tab）切段，段内按软分隔符（{}()[]）切原子，
/// 同一段内同时出现删除 cmdlet 与 -Force 才拦。
pub(super) fn powershell_force_delete(words: &[String]) -> Option<(&'static str, &'static str, &'static str)> {
    const HARD_SEPARATORS: [char; 6] = [';', '|', '&', '\n', '\r', '\t'];
    const SOFT_SEPARATORS: [char; 6] = ['{', '}', '(', ')', '[', ']'];

    let tokens: Vec<String> = words
        .iter()
        .map(|t| t.trim_matches('\'').trim_matches('"').to_ascii_lowercase())
        .collect();

    let mut segments: Vec<Vec<String>> = vec![Vec::new()];
    for token in tokens {
        let mut current = String::new();
        for ch in token.chars() {
            if HARD_SEPARATORS.contains(&ch) {
                let piece = current.trim().to_string();
                if let Some(last) = segments.last_mut()
                    && !piece.is_empty()
                {
                    last.push(piece);
                }
                current.clear();
                if let Some(last) = segments.last()
                    && !last.is_empty()
                {
                    segments.push(Vec::new());
                }
            } else {
                current.push(ch);
            }
        }
        let piece = current.trim().to_string();
        if let Some(last) = segments.last_mut()
            && !piece.is_empty()
        {
            last.push(piece);
        }
    }

    for segment in segments {
        let atoms = segment.iter().flat_map(|token| {
            token
                .split(SOFT_SEPARATORS)
                .map(str::trim)
                .filter(|atom| !atom.is_empty())
        });
        let mut has_delete = false;
        let mut has_force = false;
        for atom in atoms {
            if DELETE_CMDLETS.contains(&atom) {
                has_delete = true;
            }
            if atom == "-force" || atom.starts_with("-force:") {
                has_force = true;
            }
        }
        if has_delete && has_force {
            return Some((
                "PowerShell 强制删除",
                "Remove-Item 系 cmdlet（含别名 rm/ri/del/rd）带 -Force 会无确认强制删除，配合 -Recurse 时整棵目录树不可恢复。",
                "去掉 -Force/-Recurse 改为逐项删除；确需强制递归删除请让用户本人在沙箱外手动执行。",
            ));
        }
    }
    None
}

// ── 判定主流程 ───────────────────────────────────────────────────────────────
