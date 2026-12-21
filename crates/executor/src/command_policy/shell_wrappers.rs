//! 嵌套 Shell 与命令执行器包装穿透：`bash -c`、`pwsh -Command`、`cmd /c`、`xargs`、`find -exec`。

use std::io::Read;
use std::path::Path;

use super::parser::{SegmentCollector, ShellKind};
use super::{
    MAX_WRAPPER_DEPTH, ScriptInspectionContext, Segment, TargetPlatform,
    executable_lookup_key_for_platform,
};

/// 允许静态展开审计的沙箱内脚本最大体积（64 KiB）。超过则 fail-closed 转入审批小窗。
const MAX_INSPECTABLE_SCRIPT_BYTES: u64 = 64 * 1024;

enum PosixShellTarget {
    InlineCommand(String),
    ScriptFile { path: String, has_extra_args: bool },
    StdinOrInteractive,
}

pub(super) fn expand_nested_segments(
    initial: Vec<Segment>,
    outer_shell: ShellKind,
    platform: TargetPlatform,
    script_ctx: Option<ScriptInspectionContext<'_>>,
) -> Result<Vec<Segment>, String> {
    let mut out = Vec::with_capacity(initial.len());
    for seg in initial {
        expand_one_segment(seg, outer_shell, platform, script_ctx, 1, &mut out)?;
    }
    Ok(out)
}

#[derive(Clone, Copy)]
struct ChildExpandCtx<'a> {
    outer_shell: ShellKind,
    platform: TargetPlatform,
    script_ctx: Option<ScriptInspectionContext<'a>>,
    depth: usize,
    context_label: &'a str,
    batch_driven: bool,
    inherited_brace_words: &'a [String],
}

fn unwrap_and_expand_child_words(
    raw_words: Vec<String>,
    ctx: ChildExpandCtx<'_>,
    out: &mut Vec<Segment>,
) -> Result<(), String> {
    let mut wrapper_extras = Vec::new();
    let stripped = {
        let collector = SegmentCollector {
            shell: ctx.outer_shell,
            platform: ctx.platform,
            out: &mut wrapper_extras,
        };
        collector.strip_wrappers(raw_words, ctx.depth + 1)?
    };
    for mut extra in wrapper_extras {
        extra.batch_driven |= ctx.batch_driven;
        if extra.effective_shell.is_none() {
            extra.effective_shell = Some(ctx.outer_shell);
        }
        if extra.unquoted_brace_words.is_empty() && !ctx.inherited_brace_words.is_empty() {
            extra.unquoted_brace_words = ctx.inherited_brace_words.to_vec();
        }
        expand_one_segment(
            extra,
            ctx.outer_shell,
            ctx.platform,
            ctx.script_ctx,
            ctx.depth + 1,
            out,
        )?;
    }
    if let Some(head) = stripped.first() {
        if head.contains('$')
            || head.contains('`')
            || head.contains('%')
            || head.contains('*')
            || head.contains('?')
            || head.contains('[')
            || (ctx.outer_shell != ShellKind::Pwsh && head.contains('{'))
        {
            return Err(format!(
                "{} 目标命令含动态展开或通配符（{head}），无法安全判定将要执行什么",
                ctx.context_label
            ));
        }
        let mut child_seg = Segment::new(stripped);
        child_seg.batch_driven = ctx.batch_driven;
        child_seg.effective_shell = Some(ctx.outer_shell);
        child_seg.unquoted_brace_words = ctx.inherited_brace_words.to_vec();
        expand_one_segment(
            child_seg,
            ctx.outer_shell,
            ctx.platform,
            ctx.script_ctx,
            ctx.depth + 1,
            out,
        )?;
    }
    Ok(())
}

fn is_posix_shell_script_path_or_shebang(path: &Path, content: &str) -> bool {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let lower = ext.to_ascii_lowercase();
        if matches!(lower.as_str(), "sh" | "bash" | "zsh" | "dash" | "ksh") {
            return true;
        }
    }
    let first_line = content.lines().next().unwrap_or("").trim();
    if let Some(shebang) = first_line.strip_prefix("#!") {
        let lower = shebang.to_ascii_lowercase();
        return lower
            .split(|c: char| c.is_whitespace() || c == '/' || c == '\\')
            .any(|tok| matches!(tok, "sh" | "bash" | "zsh" | "dash" | "ksh"));
    }
    false
}

fn inspect_sandbox_script_file(
    script_arg: &str,
    ctx: ScriptInspectionContext<'_>,
) -> Result<String, String> {
    if script_arg.trim().is_empty()
        || script_arg.contains('$')
        || script_arg.contains('`')
        || script_arg.contains('%')
        || script_arg.contains('*')
        || script_arg.contains('?')
        || script_arg.contains('[')
        || script_arg.contains('{')
        || script_arg.contains('\0')
    {
        return Err(format!(
            "脚本路径 {script_arg} 含动态展开或特殊字符，无法静态审计，需审批小窗确认后执行。"
        ));
    }

    let candidate = {
        let p = Path::new(script_arg);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            ctx.cwd.join(p)
        }
    };
    let canon_root = std::fs::canonicalize(ctx.root).map_err(|_| {
        format!("沙箱根无法解析，无法静态审计脚本 {script_arg}，需审批小窗确认后执行。")
    })?;
    let canon_script = std::fs::canonicalize(&candidate).map_err(|_| {
        format!("脚本文件 {script_arg} 不存在或无法解析，无法静态审计，需审批小窗确认后执行。")
    })?;
    if !canon_script.starts_with(&canon_root) {
        return Err(format!(
            "脚本文件 {script_arg} 位于沙箱之外，拒绝静默放行，需审批小窗确认后执行。"
        ));
    }
    let file = std::fs::File::open(&canon_script).map_err(|_| {
        format!("无法打开脚本文件 {script_arg}，无法静态审计，需审批小窗确认后执行。")
    })?;
    let meta = file.metadata().map_err(|_| {
        format!("无法读取脚本文件 {script_arg} 元数据，无法静态审计，需审批小窗确认后执行。")
    })?;
    if !meta.is_file() {
        return Err(format!(
            "脚本路径 {script_arg} 不是普通文件，无法静态审计，需审批小窗确认后执行。"
        ));
    }
    if meta.len() > MAX_INSPECTABLE_SCRIPT_BYTES {
        return Err(format!(
            "脚本文件 {script_arg} 体积超过 {} KiB 静态审计上限，需审批小窗确认后执行。",
            MAX_INSPECTABLE_SCRIPT_BYTES / 1024
        ));
    }
    let mut raw_bytes = Vec::new();
    file.take(MAX_INSPECTABLE_SCRIPT_BYTES + 1)
        .read_to_end(&mut raw_bytes)
        .map_err(|_| {
            format!("无法读取脚本文件 {script_arg} 内容，无法静态审计，需审批小窗确认后执行。")
        })?;
    if raw_bytes.len() as u64 > MAX_INSPECTABLE_SCRIPT_BYTES {
        return Err(format!(
            "脚本文件 {script_arg} 体积超过 {} KiB 静态审计上限，需审批小窗确认后执行。",
            MAX_INSPECTABLE_SCRIPT_BYTES / 1024
        ));
    }
    if raw_bytes.contains(&0) {
        return Err(format!(
            "脚本文件 {script_arg} 含二进制空字节，无法静态审计，需审批小窗确认后执行。"
        ));
    }
    let content = String::from_utf8(raw_bytes).map_err(|_| {
        format!("脚本文件 {script_arg} 非合法 UTF-8 文本，无法静态审计，需审批小窗确认后执行。")
    })?;
    if !is_posix_shell_script_path_or_shebang(&canon_script, &content) {
        return Err(format!(
            "文件 {script_arg} 无 .sh 扩展名且无 POSIX Shell shebang，无法自动静态审计，需审批小窗确认后执行。"
        ));
    }
    if script_contains_unquoted_heredoc(&content) {
        return Err(format!(
            "脚本文件 {script_arg} 包含 heredoc (<<) 重定向，无法安全静态展开，需审批小窗确认后执行。"
        ));
    }
    Ok(content)
}

fn script_contains_unquoted_heredoc(content: &str) -> bool {
    let chars: Vec<char> = content.chars().collect();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    while i < chars.len() {
        let ch = chars[i];
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if ch == '\\' && i + 1 < chars.len() {
                i += 2;
                continue;
            }
            if ch == '"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        if ch == '\\' && i + 1 < chars.len() {
            i += 2;
            continue;
        }
        if ch == '#'
            && (i == 0
                || chars[i - 1].is_whitespace()
                || matches!(chars[i - 1], ';' | '&' | '|' | '('))
        {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '\'' {
            in_single = true;
            i += 1;
            continue;
        }
        if ch == '"' {
            in_double = true;
            i += 1;
            continue;
        }
        if ch == '<' && chars.get(i + 1) == Some(&'<') {
            return true;
        }
        i += 1;
    }
    false
}

#[allow(clippy::only_used_in_recursion)]
fn expand_one_segment(
    mut seg: Segment,
    outer_shell: ShellKind,
    platform: TargetPlatform,
    script_ctx: Option<ScriptInspectionContext<'_>>,
    depth: usize,
    out: &mut Vec<Segment>,
) -> Result<(), String> {
    if depth > MAX_WRAPPER_DEPTH {
        return Err("wrapper 或子 shell 嵌套过深（超过 8 层）".to_string());
    }
    let Some(first) = seg.words.first() else {
        return Ok(());
    };
    let inherited_batch = seg.batch_driven;
    let exec = executable_lookup_key_for_platform(first, platform.is_windows, platform.fold_case)
        .unwrap_or_else(|| first.clone());
    let exec_lower = exec.to_ascii_lowercase();

    match exec_lower.as_str() {
        "bash" | "sh" | "zsh" | "dash" | "ksh" => {
            let (target, has_rcfile) = extract_posix_shell_target(&seg.words[1..])?;
            if has_rcfile {
                seg.uninspectable_reason = Some(format!(
                    "{exec_lower} 携带 --rcfile/--init-file 启动脚本参数，无法静态审计初始化文件内容，需审批小窗确认后执行。"
                ));
            }
            match target {
                PosixShellTarget::InlineCommand(script) => {
                    out.push(seg);
                    let mut inner = Vec::new();
                    let mut collector = SegmentCollector {
                        shell: ShellKind::GitBash,
                        platform,
                        out: &mut inner,
                    };
                    collector.collect_segments(&script, depth)?;
                    for mut child in inner {
                        child.batch_driven |= inherited_batch;
                        child.effective_shell = Some(ShellKind::GitBash);
                        expand_one_segment(
                            child,
                            ShellKind::GitBash,
                            platform,
                            script_ctx,
                            depth + 1,
                            out,
                        )?;
                    }
                    return Ok(());
                }
                PosixShellTarget::ScriptFile {
                    path: script_path,
                    has_extra_args,
                } => {
                    if has_extra_args {
                        seg.uninspectable_reason = Some(format!(
                            "{exec_lower} 执行脚本文件 {script_path} 且携带额外位置参数，无法静态审计参数注入风险，需审批小窗确认后执行。"
                        ));
                    } else if !has_rcfile
                        && let Some(ctx) = script_ctx
                    {
                        match inspect_sandbox_script_file(&script_path, ctx) {
                            Ok(body) => {
                                let mut inner = Vec::new();
                                let mut expanded = Vec::new();
                                let parse_res = (|| -> Result<(), String> {
                                    let mut collector = SegmentCollector {
                                        shell: ShellKind::GitBash,
                                        platform,
                                        out: &mut inner,
                                    };
                                    collector.collect_segments(&body, depth)?;
                                    for mut child in inner {
                                        child.batch_driven |= inherited_batch;
                                        child.effective_shell = Some(ShellKind::GitBash);
                                        expand_one_segment(
                                            child,
                                            ShellKind::GitBash,
                                            platform,
                                            Some(ctx),
                                            depth + 1,
                                            &mut expanded,
                                        )?;
                                    }
                                    Ok(())
                                })();
                                match parse_res {
                                    Ok(()) => {
                                        out.push(seg);
                                        out.extend(expanded);
                                        return Ok(());
                                    }
                                    Err(parse_err) => {
                                        seg.uninspectable_reason = Some(format!(
                                            "脚本文件 {script_path} 含复杂或动态语法（{parse_err}），无法完全静态审计，需审批小窗确认后执行。"
                                        ));
                                    }
                                }
                            }
                            Err(why) => {
                                seg.uninspectable_reason = Some(why);
                            }
                        }
                    }
                    if seg.uninspectable_reason.is_none() {
                        seg.uninspectable_reason = Some(format!(
                            "{exec_lower} 执行脚本文件 {script_path} 但当前环境无法读取沙箱脚本正文，无法静态审计内部操作，需审批小窗确认后执行。"
                        ));
                    }
                }
                PosixShellTarget::StdinOrInteractive => {
                    if seg.uninspectable_reason.is_none() {
                        seg.uninspectable_reason = Some(format!(
                            "{exec_lower} 未携带 -c 显式脚本参数（可能从 stdin/heredoc 读取命令），无法静态审计内部操作，需审批小窗确认后执行。"
                        ));
                    }
                }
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
                for mut child in inner {
                    child.batch_driven |= inherited_batch;
                    child.effective_shell = Some(ShellKind::Pwsh);
                    expand_one_segment(
                        child,
                        ShellKind::Pwsh,
                        platform,
                        script_ctx,
                        depth + 1,
                        out,
                    )?;
                }
                return Ok(());
            }
            seg.uninspectable_reason = Some(format!(
                "{exec_lower} 未携带 -Command 显式脚本参数（可能从 stdin 或 -File 脚本文件读取命令），无法静态审计内部操作，需审批小窗确认后执行。"
            ));
        }
        "cmd" => {
            if let Some(children) = extract_cmd_segments(&seg.words[1..])? {
                out.push(seg);
                for child in children {
                    unwrap_and_expand_child_words(
                        child.words,
                        ChildExpandCtx {
                            outer_shell: ShellKind::Other,
                            platform,
                            script_ctx,
                            depth,
                            context_label: "cmd",
                            batch_driven: inherited_batch,
                            inherited_brace_words: &[],
                        },
                        out,
                    )?;
                }
                return Ok(());
            }
            seg.uninspectable_reason = Some(
                "cmd 未携带 /c 或 /k 显式命令参数（可能从 stdin/管道读取命令），无法静态审计内部操作，需审批小窗确认后执行。"
                    .to_string(),
            );
        }
        "xargs" => {
            if let Some(child_words) = extract_xargs_command(&seg.words[1..])? {
                let brace_words = seg.unquoted_brace_words.clone();
                out.push(seg);
                unwrap_and_expand_child_words(
                    child_words,
                    ChildExpandCtx {
                        outer_shell,
                        platform,
                        script_ctx,
                        depth,
                        context_label: "xargs",
                        batch_driven: true,
                        inherited_brace_words: &brace_words,
                    },
                    out,
                )?;
                return Ok(());
            }
        }
        "find" => {
            let exec_children = extract_find_exec_commands(&seg.words[1..])?;
            let brace_words = seg.unquoted_brace_words.clone();
            out.push(seg);
            for child_words in exec_children {
                unwrap_and_expand_child_words(
                    child_words,
                    ChildExpandCtx {
                        outer_shell,
                        platform,
                        script_ctx,
                        depth,
                        context_label: "find -exec",
                        batch_driven: true,
                        inherited_brace_words: &brace_words,
                    },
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

fn extract_posix_shell_target(args: &[String]) -> Result<(PosixShellTarget, bool), String> {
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
                return Ok((PosixShellTarget::InlineCommand(script.clone()), has_rcfile));
            }
            if let Some(cmd) = inline_command {
                return Ok((PosixShellTarget::InlineCommand(cmd), has_rcfile));
            }
            if !has_s
                && let Some(file_arg) = args.get(i + 1)
            {
                return Ok((
                    PosixShellTarget::ScriptFile {
                        path: file_arg.clone(),
                        has_extra_args: i + 2 < args.len(),
                    },
                    has_rcfile,
                ));
            }
            return Ok((PosixShellTarget::StdinOrInteractive, has_rcfile));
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

        // 遇到第一个非选项操作数：若此前出现过 -c，该操作数即为真实脚本文本；否则（非 -s）视为脚本文件路径
        if has_c {
            return Ok((PosixShellTarget::InlineCommand(arg.clone()), has_rcfile));
        }
        if let Some(cmd) = inline_command {
            return Ok((PosixShellTarget::InlineCommand(cmd), has_rcfile));
        }
        if !has_s {
            return Ok((
                PosixShellTarget::ScriptFile {
                    path: arg.clone(),
                    has_extra_args: i + 1 < args.len(),
                },
                has_rcfile,
            ));
        }
        break;
    }

    if has_c {
        return Err("shell -c 缺少脚本参数".to_string());
    }
    if let Some(cmd) = inline_command {
        return Ok((PosixShellTarget::InlineCommand(cmd), has_rcfile));
    }
    Ok((PosixShellTarget::StdinOrInteractive, has_rcfile))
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
            split_cmd_words(unquoted)
                .ok_or_else(|| "cmd 子命令引号未闭合或嵌套过深".to_string())?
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
                let resplit = split_cmd_words(trimmed)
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

/// 按 Windows `cmd.exe` 词法拆分参数：支持成对双引号且始终保留字面反斜杠 `\`（避免 POSIX `shlex` 吞掉 `..\` / `\foo` 路径分隔符）；未闭合双引号返回 `None` 走 fail-closed。
fn split_cmd_words(input: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_double_quote = false;
    let mut has_token = false;
    for ch in input.chars() {
        if in_double_quote {
            if ch == '"' {
                in_double_quote = false;
            } else {
                current.push(ch);
            }
        } else if ch == '"' {
            in_double_quote = true;
            has_token = true;
        } else if ch.is_whitespace() {
            if has_token {
                words.push(std::mem::take(&mut current));
                has_token = false;
            }
        } else {
            current.push(ch);
            has_token = true;
        }
    }
    if in_double_quote {
        return None;
    }
    if has_token {
        words.push(current);
    }
    Some(words)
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
