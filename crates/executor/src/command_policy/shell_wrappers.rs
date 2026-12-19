//! 嵌套 Shell 与命令执行器包装穿透：`bash -c`、`pwsh -Command`、`cmd /c`、`xargs`、`find -exec`。

use super::parser::{SegmentCollector, ShellKind};
use super::{MAX_WRAPPER_DEPTH, Segment, TargetPlatform, executable_lookup_key_for_platform};

pub(super) fn expand_nested_segments(
    initial: Vec<Segment>,
    outer_shell: ShellKind,
    platform: TargetPlatform,
) -> Result<Vec<Segment>, String> {
    let mut out = Vec::with_capacity(initial.len());
    for seg in initial {
        expand_one_segment(seg, outer_shell, platform, 1, &mut out)?;
    }
    Ok(out)
}

fn unwrap_and_expand_child_words(
    raw_words: Vec<String>,
    outer_shell: ShellKind,
    platform: TargetPlatform,
    depth: usize,
    context_label: &str,
    out: &mut Vec<Segment>,
) -> Result<(), String> {
    let mut wrapper_extras = Vec::new();
    let stripped = {
        let collector = SegmentCollector {
            shell: outer_shell,
            platform,
            out: &mut wrapper_extras,
        };
        collector.strip_wrappers(raw_words, depth + 1)?
    };
    for extra in wrapper_extras {
        expand_one_segment(extra, outer_shell, platform, depth + 1, out)?;
    }
    if let Some(head) = stripped.first() {
        if head.contains('$')
            || head.contains('`')
            || head.contains('%')
            || head.contains('*')
            || head.contains('?')
            || head.contains('[')
            || (outer_shell != ShellKind::Pwsh && head.contains('{'))
        {
            return Err(format!(
                "{context_label} 目标命令含动态展开或通配符（{head}），无法安全判定将要执行什么"
            ));
        }
        expand_one_segment(
            Segment::new(stripped),
            outer_shell,
            platform,
            depth + 1,
            out,
        )?;
    }
    Ok(())
}

#[allow(clippy::only_used_in_recursion)]
fn expand_one_segment(
    mut seg: Segment,
    outer_shell: ShellKind,
    platform: TargetPlatform,
    depth: usize,
    out: &mut Vec<Segment>,
) -> Result<(), String> {
    if depth > MAX_WRAPPER_DEPTH {
        return Err("wrapper 或子 shell 嵌套过深（超过 8 层）".to_string());
    }
    let Some(first) = seg.words.first() else {
        return Ok(());
    };
    let exec = executable_lookup_key_for_platform(first, platform.is_windows, platform.fold_case)
        .unwrap_or_else(|| first.clone());
    let exec_lower = exec.to_ascii_lowercase();

    match exec_lower.as_str() {
        "bash" | "sh" | "zsh" | "dash" | "ksh" => {
            let (script_opt, has_rcfile) = extract_posix_c_script(&seg.words[1..])?;
            if has_rcfile {
                seg.uninspectable_reason = Some(format!(
                    "{exec_lower} 携带 --rcfile/--init-file 启动脚本参数，无法静态审计初始化文件内容，需客户端确认后执行。"
                ));
            }
            if let Some(script) = script_opt {
                out.push(seg);
                let mut inner = Vec::new();
                let mut collector = SegmentCollector {
                    shell: ShellKind::GitBash,
                    platform,
                    out: &mut inner,
                };
                collector.collect_segments(&script, depth)?;
                for child in inner {
                    expand_one_segment(child, ShellKind::GitBash, platform, depth + 1, out)?;
                }
                return Ok(());
            }
            if seg.uninspectable_reason.is_none() {
                seg.uninspectable_reason = Some(format!(
                    "{exec_lower} 未携带 -c 显式脚本参数（可能从 stdin/heredoc 或脚本文件读取命令），无法静态审计内部操作，需客户端确认后执行。"
                ));
            }
        }
        "pwsh" | "powershell" => {
            if let Some(script) = extract_pwsh_script(&seg.words[1..])? {
                out.push(seg);
                let mut inner = Vec::new();
                let mut collector = SegmentCollector {
                    shell: ShellKind::Pwsh,
                    platform,
                    out: &mut inner,
                };
                collector.collect_segments(&script, depth)?;
                for child in inner {
                    expand_one_segment(child, ShellKind::Pwsh, platform, depth + 1, out)?;
                }
                return Ok(());
            }
            seg.uninspectable_reason = Some(format!(
                "{exec_lower} 未携带 -Command 显式脚本参数（可能从 stdin 或 -File 脚本文件读取命令），无法静态审计内部操作，需客户端确认后执行。"
            ));
        }
        "cmd" => {
            if let Some(children) = extract_cmd_segments(&seg.words[1..])? {
                out.push(seg);
                for child in children {
                    unwrap_and_expand_child_words(
                        child.words,
                        outer_shell,
                        platform,
                        depth,
                        "cmd",
                        out,
                    )?;
                }
                return Ok(());
            }
            seg.uninspectable_reason = Some(
                "cmd 未携带 /c 或 /k 显式命令参数（可能从 stdin/管道读取命令），无法静态审计内部操作，需客户端确认后执行。"
                    .to_string(),
            );
        }
        "xargs" => {
            if let Some(child_words) = extract_xargs_command(&seg.words[1..])? {
                out.push(seg);
                unwrap_and_expand_child_words(
                    child_words,
                    outer_shell,
                    platform,
                    depth,
                    "xargs",
                    out,
                )?;
                return Ok(());
            }
        }
        "find" => {
            let exec_children = extract_find_exec_commands(&seg.words[1..])?;
            out.push(seg);
            for child_words in exec_children {
                unwrap_and_expand_child_words(
                    child_words,
                    outer_shell,
                    platform,
                    depth,
                    "find -exec",
                    out,
                )?;
            }
            return Ok(());
        }
        _ => {}
    }

    out.push(seg);
    Ok(())
}

fn is_known_posix_noarg_short_flag(ch: char) -> bool {
    matches!(
        ch,
        'a' | 'b'
            | 'c'
            | 'e'
            | 'f'
            | 'h'
            | 'i'
            | 'k'
            | 'l'
            | 'm'
            | 'n'
            | 'p'
            | 'r'
            | 's'
            | 't'
            | 'u'
            | 'v'
            | 'x'
            | 'B'
            | 'C'
            | 'H'
            | 'P'
            | 'T'
    )
}

fn extract_posix_c_script(args: &[String]) -> Result<(Option<String>, bool), String> {
    let mut i = 0usize;
    let mut has_c = false;
    let mut has_s = false;
    let mut has_rcfile = false;
    let mut inline_command: Option<String> = None;

    while i < args.len() {
        let arg = &args[i];
        if arg == "--" || arg == "-" {
            if has_c {
                let Some(script) = args.get(i + 1) else {
                    return Err("shell -c 缺少脚本参数".to_string());
                };
                return Ok((Some(script.clone()), has_rcfile));
            }
            return Ok((inline_command, has_rcfile));
        }
        if arg == "--command" {
            if has_c || inline_command.is_some() {
                return Err("shell 重复指定 -c/--command，无法可靠静态判定".to_string());
            }
            let Some(script) = args.get(i + 1) else {
                return Err("shell --command 缺少脚本参数".to_string());
            };
            inline_command = Some(script.clone());
            i += 2;
            continue;
        }
        if let Some(inline_cmd) = arg.strip_prefix("--command=") {
            if has_c || inline_command.is_some() {
                return Err("shell 重复指定 -c/--command，无法可靠静态判定".to_string());
            }
            inline_command = Some(inline_cmd.to_string());
            i += 1;
            continue;
        }
        if matches!(arg.as_str(), "--rcfile" | "--init-file") {
            if i + 1 >= args.len() {
                return Err(format!("shell {arg} 缺少文件参数"));
            }
            has_rcfile = true;
            i += 2;
            continue;
        }
        if arg.starts_with("--") {
            if arg.starts_with("--rcfile=") || arg.starts_with("--init-file=") {
                has_rcfile = true;
                i += 1;
                continue;
            }
            if matches!(
                arg.as_str(),
                "--norc"
                    | "--noprofile"
                    | "--posix"
                    | "--login"
                    | "--restricted"
                    | "--verbose"
                    | "--noediting"
                    | "--debugger"
                    | "--dump-strings"
            ) {
                i += 1;
                continue;
            }
            return Err(format!("shell 参数 {arg} 无法静态判定，拒绝执行"));
        }
        if let Some(plus_short) = arg.strip_prefix('+')
            && !plus_short.is_empty()
        {
            let mut needs_opt_arg = false;
            for (byte_idx, ch) in plus_short.char_indices() {
                if ch == 'o' || ch == 'O' {
                    if !plus_short[byte_idx + ch.len_utf8()..].is_empty() {
                        return Err(format!("shell 参数 {arg} 含黏连选项值，无法静态判定"));
                    }
                    if i + 1 >= args.len() {
                        return Err(format!("shell {arg} 缺少选项名参数"));
                    }
                    needs_opt_arg = true;
                    break;
                }
                if !is_known_posix_noarg_short_flag(ch) || ch == 'c' {
                    return Err(format!("shell 参数 {arg} 无法静态判定，拒绝执行"));
                }
            }
            i += if needs_opt_arg { 2 } else { 1 };
            continue;
        }
        if let Some(short) = arg.strip_prefix('-')
            && !short.starts_with('-')
            && !short.is_empty()
        {
            let mut needs_opt_arg = false;
            for (byte_idx, ch) in short.char_indices() {
                if ch == 'o' || ch == 'O' {
                    if !short[byte_idx + ch.len_utf8()..].is_empty() {
                        return Err(format!("shell 参数 {arg} 含黏连选项值，无法静态判定"));
                    }
                    if i + 1 >= args.len() {
                        return Err(format!("shell {arg} 缺少选项名参数"));
                    }
                    needs_opt_arg = true;
                    break;
                }
                if !is_known_posix_noarg_short_flag(ch) {
                    return Err(format!("shell 短参数 {arg} 含未知开关 -{ch}，无法静态判定"));
                }
                if ch == 'c' {
                    if inline_command.is_some() {
                        return Err("shell 同时指定 --command 与 -c，无法可靠静态判定".to_string());
                    }
                    has_c = true;
                }
                if ch == 's' {
                    has_s = true;
                }
            }
            if has_c && has_s {
                return Err("shell 同时指定 -c 与 -s，无法可靠静态判定".to_string());
            }
            i += if needs_opt_arg { 2 } else { 1 };
            continue;
        }

        // 遇到第一个非选项操作数：若此前出现过 -c，该操作数即为真实脚本文本
        if has_c {
            return Ok((Some(arg.clone()), has_rcfile));
        }
        break;
    }

    if has_c {
        return Err("shell -c 缺少脚本参数".to_string());
    }
    Ok((inline_command, has_rcfile))
}

fn is_pwsh_prefix_of(flag: &str, min_prefix: &str, full: &str) -> bool {
    flag.starts_with(min_prefix) && full.starts_with(flag)
}

fn extract_pwsh_script(args: &[String]) -> Result<Option<String>, String> {
    let mut i = 0usize;
    while i < args.len() {
        let lower = args[i].to_ascii_lowercase();
        let norm = lower
            .strip_prefix('/')
            .map(|s| format!("-{s}"))
            .unwrap_or(lower);
        let flag = norm.as_str();

        if matches!(flag, "-e" | "-ec" | "-ea")
            || is_pwsh_prefix_of(flag, "-en", "-encodedcommand")
            || is_pwsh_prefix_of(flag, "-en", "-encodedarguments")
        {
            return Err("PowerShell -EncodedCommand 编码参数无法静态审计".to_string());
        }
        if flag == "-c" || is_pwsh_prefix_of(flag, "-co", "-command") {
            if i + 1 >= args.len() {
                return Err("PowerShell -Command 缺少脚本参数".to_string());
            }
            let script = if args.len() == i + 2 {
                args[i + 1].clone()
            } else {
                args[i + 1..].join(" ")
            };
            return Ok(Some(script));
        }
        if flag == "-f" || is_pwsh_prefix_of(flag, "-fi", "-file") {
            return Ok(None);
        }
        if matches!(flag, "-ep" | "-w" | "-wd" | "-if" | "-of" | "-cn")
            || is_pwsh_prefix_of(flag, "-ex", "-executionpolicy")
            || is_pwsh_prefix_of(flag, "-wi", "-windowstyle")
            || is_pwsh_prefix_of(flag, "-in", "-inputformat")
            || is_pwsh_prefix_of(flag, "-ou", "-outputformat")
            || is_pwsh_prefix_of(flag, "-con", "-configurationname")
            || is_pwsh_prefix_of(flag, "-wo", "-workingdirectory")
            || is_pwsh_prefix_of(flag, "-se", "-settingsfile")
        {
            if i + 1 >= args.len() {
                return Err(format!("PowerShell 参数 {flag} 缺少取值"));
            }
            i += 2;
            continue;
        }
        if matches!(flag, "-sta" | "-mta" | "-login" | "-l")
            || is_pwsh_prefix_of(flag, "-nol", "-nologo")
            || is_pwsh_prefix_of(flag, "-nop", "-noprofile")
            || is_pwsh_prefix_of(flag, "-noni", "-noninteractive")
            || is_pwsh_prefix_of(flag, "-noe", "-noexit")
        {
            i += 1;
            continue;
        }
        if flag.starts_with('-') {
            return Err(format!("PowerShell 参数 {flag} 无法静态判定，拒绝执行"));
        }
        return Ok(Some(args[i..].join(" ")));
    }
    Ok(None)
}

fn extract_cmd_segments(args: &[String]) -> Result<Option<Vec<Segment>>, String> {
    let mut i = 0usize;
    let mut attached_first: Option<String> = None;
    let mut found_exec = false;

    while i < args.len() {
        let raw = &args[i];
        let lower = raw.to_ascii_lowercase();
        if matches!(lower.as_str(), "/c" | "/r" | "/k" | "-c" | "-r" | "-k") {
            found_exec = true;
            i += 1;
            break;
        }
        if lower.starts_with('/') || lower.starts_with('-') {
            // 处理黏连开关，如 `/s/c`、`/d/c`、`/c"del a.txt"` 或 `/kdel`
            if let Some(pos) = lower
                .rfind("/c")
                .or_else(|| lower.rfind("/r"))
                .or_else(|| lower.rfind("/k"))
            {
                let prefix = &lower[..pos];
                let valid_prefix = prefix.is_empty()
                    || prefix
                        .split('/')
                        .filter(|s| !s.is_empty())
                        .all(|sw| matches!(sw, "d" | "e:on" | "e:off" | "f:on" | "f:off" | "q" | "s" | "u" | "v:off"));
                if lower.contains("/v:on") {
                    return Err("cmd /V:ON 延迟变量展开无法安全静态审计".to_string());
                }
                if valid_prefix {
                    found_exec = true;
                    let after = raw[pos + 2..].trim();
                    if !after.is_empty() {
                        attached_first = Some(after.to_string());
                    }
                    i += 1;
                    break;
                }
            }
            if lower == "/v:on" || lower == "-v:on" {
                return Err("cmd /V:ON 延迟变量展开无法安全静态审计".to_string());
            }
            if matches!(
                lower.as_str(),
                "/d" | "/q" | "/s" | "/u" | "/a" | "/e:on" | "/e:off" | "/f:on" | "/f:off" | "/v:off"
            ) {
                i += 1;
                continue;
            }
            return Err(format!("cmd 参数 {raw} 无法静态判定，拒绝执行"));
        }
        return Ok(None);
    }

    if !found_exec {
        return Ok(None);
    }
    let mut rest_vec: Vec<String> = Vec::new();
    if let Some(att) = attached_first {
        rest_vec.push(att);
    }
    rest_vec.extend_from_slice(&args[i..]);
    if rest_vec.is_empty() {
        return Ok(None);
    }
    if rest_vec.iter().any(|s| s.contains('^')) {
        return Err("cmd 子命令包含 ^ 转义符，无法安全静态审计".to_string());
    }
    if rest_vec.iter().any(|s| s.contains("\"\"") || s.contains("\\\"")) {
        return Err("cmd 子命令包含复杂引号嵌套，无法安全静态解析".to_string());
    }

    let raw_tokens: Vec<String> = match rest_vec.as_slice() {
        [only] => {
            let trimmed = only.trim();
            let unquoted = if trimmed.len() >= 2
                && trimmed.starts_with('"')
                && trimmed.ends_with('"')
                && !trimmed[1..trimmed.len() - 1].contains('"')
            {
                &trimmed[1..trimmed.len() - 1]
            } else {
                trimmed
            };
            shlex::split(unquoted).ok_or_else(|| "cmd 子命令引号未闭合或嵌套过深".to_string())?
        }
        many => many.to_vec(),
    };
    let tokens: Vec<String> = raw_tokens
        .iter()
        .flat_map(|t| split_embedded_cmd_operators(t))
        .collect();
    const SEPS: [&str; 4] = ["&", "&&", "|", "||"];
    let mut out = Vec::new();
    for piece in tokens.split(|t| SEPS.contains(&t.as_str())) {
        let mut words: Vec<String> = Vec::new();
        for tok in piece {
            let trimmed = tok.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.chars().any(char::is_whitespace) {
                let resplit = shlex::split(trimmed)
                    .ok_or_else(|| "cmd 子命令拆分后含未闭合引号，无法安全静态解析".to_string())?;
                words.extend(resplit.into_iter().filter(|w| !w.is_empty()));
            } else {
                words.push(trimmed.to_string());
            }
        }
        while let Some(first) = words.first_mut() {
            let cleaned = first.trim_start_matches(['@', '(']).to_string();
            if cleaned.is_empty() {
                words.remove(0);
            } else {
                *first = cleaned;
                break;
            }
        }
        if let Some(last) = words.last_mut() {
            let cleaned = last.trim_end_matches(')').to_string();
            if cleaned.is_empty() {
                words.pop();
            } else {
                *last = cleaned;
            }
        }
        if let Some(first) = words.first() {
            if first.contains('%') || first.contains('$') || first.contains('!') {
                return Err(format!(
                    "cmd 子命令含动态变量展开（{first}），无法安全判定将要执行什么"
                ));
            }
            out.push(Segment::new(words));
        }
    }
    Ok(Some(out))
}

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
                parts.push(format!("{ch}{ch}"));
                i += 2;
            } else {
                parts.push(ch.to_string());
                i += 1;
            }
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

fn extract_xargs_command(args: &[String]) -> Result<Option<Vec<String>>, String> {
    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            i += 1;
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            break;
        }
        if arg.starts_with("--") {
            if arg.contains('=') {
                i += 1;
                continue;
            }
            // 注意：GNU xargs 的 --replace / --eof / --max-lines 仅接受内联 `=` 可选参数，不得吞掉后续独立词（否则会跳过真实子命令）
            if matches!(
                arg.as_str(),
                "--max-args"
                    | "--max-procs"
                    | "--max-chars"
                    | "--delimiter"
                    | "--arg-file"
                    | "--process-slot-var"
            ) {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        let short = &arg[1..];
        let mut advance = 1usize;
        for (byte_idx, ch) in short.char_indices() {
            if matches!(
                ch,
                'n' | 'L' | 'I' | 'J' | 'P' | 's' | 'd' | 'a' | 'E' | 'R' | 'S'
            ) {
                let attached = &short[byte_idx + ch.len_utf8()..];
                if attached.is_empty() {
                    advance = 2;
                }
                break;
            }
            if ch == 'l' {
                let attached = &short[byte_idx + ch.len_utf8()..];
                if attached.is_empty()
                    && args
                        .get(i + 1)
                        .is_some_and(|next| !next.is_empty() && next.bytes().all(|b| b.is_ascii_digit()))
                {
                    advance = 2;
                }
                break;
            }
        }
        i += advance;
    }
    if i >= args.len() {
        return Ok(None);
    }
    Ok(Some(args[i..].to_vec()))
}

fn extract_find_exec_commands(args: &[String]) -> Result<Vec<Vec<String>>, String> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        if matches!(
            args[i].as_str(),
            "-exec" | "-execdir" | "-ok" | "-okdir"
        ) {
            i += 1;
            let start = i;
            while i < args.len() && !matches!(args[i].as_str(), ";" | "+") {
                i += 1;
            }
            if i > start {
                out.push(args[start..i].to_vec());
            }
        }
        i += 1;
    }
    Ok(out)
}
