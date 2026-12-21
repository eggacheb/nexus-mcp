use super::{MAX_WRAPPER_DEPTH, Segment, TargetPlatform, UninspectableKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShellKind {
    GitBash,
    Pwsh,
    Other,
}

impl ShellKind {
    pub(super) fn parse(raw: &str) -> Self {
        match raw {
            "git-bash" | "bash" | "zsh" => Self::GitBash,
            "pwsh" => Self::Pwsh,
            _ => Self::Other,
        }
    }
}

pub(super) struct SegmentCollector<'a> {
    pub(super) shell: ShellKind,
    pub(super) platform: TargetPlatform,
    pub(super) out: &'a mut Vec<Segment>,
}

impl<'a> SegmentCollector<'a> {
    /// 引号感知地把命令文本拆成简单命令段。
    /// `Err(reason)` 表示解析失败（引号/括号未闭合、动态命令名、嵌套过深），fail-closed。
    pub(super) fn collect_segments(&mut self, text: &str, depth: usize) -> Result<(), String> {
        if depth > MAX_WRAPPER_DEPTH {
            return Err("wrapper 或替换体嵌套过深（超过 8 层）".to_string());
        }
        let chars: Vec<char> = text.chars().collect();
        let mut current = String::new();
        let mut i = 0usize;
        let mut case_depth = 0usize;
        let mut in_case_pattern = false;
        let mut pending_heredocs: Vec<HeredocSpec> = Vec::new();
        let mut after_pwsh_call_op = false;
        let is_pwsh = self.shell == ShellKind::Pwsh;
        while i < chars.len() {
            if !is_pwsh
                && chars[i] == '#'
                && (i == 0
                    || chars[i - 1].is_whitespace()
                    || matches!(chars[i - 1], ';' | '&' | '|' | '('))
            {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            if let Some(next) = self.step_quoted_or_substitution(&chars, i, depth)? {
                if !is_pwsh
                    && chars[i] == '$'
                    && chars.get(i + 1) == Some(&'(')
                    && chars[i..next].contains(&'\n')
                {
                    current.push_str("$(__subst__)");
                } else {
                    current.extend(&chars[i..next]);
                }
                i = next;
                continue;
            }
            match chars[i] {
                '(' => {
                    let (body, end) =
                        extract_delimited(&chars, i + 1, '(', ')', "括号未闭合", is_pwsh)?;
                    if !is_pwsh && is_trailing_array_assignment(&current) {
                        // bash 数组赋值 VAR=(a b $(cmd))：元素本身不是命令，只递归扫描内部的命令替换
                        let before_last = current
                            .trim_end()
                            .rsplit_once(char::is_whitespace)
                            .map(|(head, _)| head)
                            .unwrap_or("");
                        self.flush_segment_tracking_case(
                            before_last,
                            depth,
                            &mut case_depth,
                            &mut in_case_pattern,
                        )?;
                        current.clear();
                        self.collect_substitutions(&body, depth + 1)?;
                    } else if is_pwsh && is_pwsh_condition_header(&current) {
                        // pwsh 控制流条件 `if ($true)` / `while ($x -lt 1)`：剥除控制流头，
                        // 先扫内部替换，若条件首词像命令字面量（如 `if (rm -Force x)`）也按命令段检查
                        current.clear();
                        self.collect_substitutions(&body, depth + 1)?;
                        if pwsh_condition_looks_like_command(&body) {
                            self.collect_segments(&body, depth + 1)?;
                        }
                    } else if is_pwsh && !after_pwsh_call_op && is_pwsh_method_call_prefix(&current) {
                        // pwsh .NET/COM 方法调用（如 `.CreateShortcut("...")`、`[IO.File]::Delete("...")`、`$obj.Run("...")`）：
                        // 括号内是方法参数表而非独立子命令；仍扫描参数中的 $(...) 与 {...} 脚本块，并将该调用标记为不可静态审计走审批小窗；
                        // 若前缀还包含命令词（如 `format c: /q a.b(1)` 或 `Remove-Item $obj.GetPath()`），保留前置命令以便继续过 builtin_deny/deny/allow/ask。
                        self.collect_substitutions(&body, depth + 1)?;
                        let (head, method_tok) = match current.rsplit_once(char::is_whitespace) {
                            Some((h, tok)) => (h.to_string(), tok.to_string()),
                            None => (String::new(), current.clone()),
                        };
                        let mut seg = Segment::new(vec![method_tok]);
                        seg.uninspectable_kind = UninspectableKind::PwshMethodCall;
                        seg.uninspectable_reason = Some(
                            "包含 PowerShell .NET/COM 方法调用，无法静态审计内部行为，需审批小窗确认后执行。"
                                .to_string(),
                        );
                        self.out.push(seg);
                        if head.trim().is_empty() || is_pwsh_var_assignment_prefix(&head) {
                            current.clear();
                        } else {
                            current = format!("{head} __subexpr__");
                        }
                    } else if is_pwsh && !current.trim().is_empty() {
                        // pwsh 非段首括号子表达式（如 `echo (git push ...)` 或 `$x = (curl ...)`）：
                        // 括号内管道会直接执行，必须递归按命令段检查；外层用字面占位保留主命令匹配
                        if is_pwsh_var_assignment_prefix(&current) {
                            current.clear();
                        } else {
                            current.push_str("__subexpr__");
                        }
                        self.collect_segments(&body, depth + 1)?;
                    } else if is_pwsh && after_pwsh_call_op && current.trim().is_empty() {
                        // `& (Get-Command rm)` / `& ("Remove" + "-Item")` 属于动态命令名调用，fail-closed 硬拒绝
                        return Err(
                            "PowerShell 动态调用表达式 `& (...)` 无法判定将要执行的命令"
                                .to_string(),
                        );
                    } else {
                        // git-bash 任意未引号 '('（子 shell / 函数头）与 pwsh 段首 '(...)'
                        self.flush_segment_tracking_case(
                            &current,
                            depth,
                            &mut case_depth,
                            &mut in_case_pattern,
                        )?;
                        current.clear();
                        self.collect_segments(&body, depth + 1)?;
                    }
                    after_pwsh_call_op = false;
                    i = end;
                }
                ')' if !is_pwsh && case_depth > 0 && in_case_pattern => {
                    self.collect_substitutions(&current, depth + 1)?;
                    current.clear();
                    in_case_pattern = false;
                    i += 1;
                }
                ')' => return Err("括号未闭合".to_string()),
                '{' if is_pwsh => {
                    // pwsh 脚本块 `{ ... }`（含 `if (...) { ... }`、`& { ... }`、`. { ... }`、`ForEach-Object { ... }`）
                    let before_block = strip_pwsh_block_prefix(&current);
                    self.flush_segment(before_block, depth)?;
                    current.clear();
                    after_pwsh_call_op = false;
                    let (body, end) =
                        extract_delimited(&chars, i + 1, '{', '}', "花括号未闭合", true)?;
                    self.collect_segments(&body, depth + 1)?;
                    i = end;
                }
                '}' if is_pwsh => {
                    return Err("花括号未闭合".to_string());
                }
                ';' if !is_pwsh
                    && case_depth > 0
                    && matches!(chars.get(i + 1), Some(&';') | Some(&'&')) =>
                {
                    let step = if chars.get(i + 1) == Some(&';') && chars.get(i + 2) == Some(&'&') {
                        3
                    } else {
                        2
                    };
                    self.flush_segment_tracking_case(
                        &current,
                        depth,
                        &mut case_depth,
                        &mut in_case_pattern,
                    )?;
                    current.clear();
                    in_case_pattern = true;
                    i += step;
                }
                '<' if !is_pwsh
                    && chars.get(i + 1) == Some(&'<')
                    && chars.get(i + 2) != Some(&'<') =>
                {
                    let (spec, end_idx) = parse_heredoc_spec(&chars, i)?;
                    current.push(' ');
                    pending_heredocs.push(spec);
                    i = end_idx;
                }
                '&' | '|' | ';' | '\n' if is_separator(&chars, i) => {
                    if !is_pwsh && case_depth > 0 && in_case_pattern && chars[i] == '|' {
                        // case 多分支模式 `a|b)` 中的 `|` 是模式分隔符，留在模式扫描态
                        current.push('|');
                        i += 1;
                    } else if !is_pwsh && chars[i] == '\n' && !pending_heredocs.is_empty() {
                        self.flush_segment_tracking_case(
                            &current,
                            depth,
                            &mut case_depth,
                            &mut in_case_pattern,
                        )?;
                        current.clear();
                        i += 1;
                        let specs = std::mem::take(&mut pending_heredocs);
                        for hd in specs {
                            let (body, next_i) = consume_heredoc_body(&chars, i, &hd)?;
                            i = next_i;
                            if !hd.quoted {
                                self.collect_heredoc_substitutions(&body, depth + 1)?;
                            }
                        }
                    } else {
                        let is_pwsh_single_amp = is_pwsh
                            && chars[i] == '&'
                            && chars.get(i + 1) != Some(&'&')
                            && (i == 0 || chars[i - 1] != '&');
                        self.flush_segment_tracking_case(
                            &current,
                            depth,
                            &mut case_depth,
                            &mut in_case_pattern,
                        )?;
                        current.clear();
                        after_pwsh_call_op = is_pwsh_single_amp;
                        i = separator_end(&chars, i);
                    }
                }
                ch => {
                    current.push(ch);
                    i += 1;
                }
            }
        }
        if let Some(hd) = pending_heredocs.first() {
            return Err(format!("heredoc 定界符未闭合（缺少结束行 {}）", hd.delimiter));
        }
        self.flush_segment_tracking_case(&current, depth, &mut case_depth, &mut in_case_pattern)?;
        Ok(())
    }

    fn flush_segment_tracking_case(
        &mut self,
        piece: &str,
        depth: usize,
        case_depth: &mut usize,
        in_case_pattern: &mut bool,
    ) -> Result<(), String> {
        if self.shell != ShellKind::Pwsh {
            let trimmed = piece.trim();
            if !trimmed.is_empty() {
                let first_tok = trimmed.split_whitespace().next().unwrap_or("");
                let last_tok = trimmed.split_whitespace().last().unwrap_or("");
                if first_tok == "case" && last_tok == "in" && trimmed.split_whitespace().count() >= 3
                {
                    *case_depth += 1;
                    *in_case_pattern = true;
                    self.collect_substitutions(trimmed, depth + 1)?;
                    return Ok(());
                }
                if first_tok == "esac" && *case_depth > 0 {
                    *case_depth -= 1;
                    *in_case_pattern = false;
                    let rest = trimmed.strip_prefix("esac").unwrap_or("").trim();
                    if rest.is_empty() {
                        return Ok(());
                    }
                    return self.flush_segment(rest, depth);
                }
            }
        }
        self.flush_segment(piece, depth)
    }

    /// 扫描非命令上下文（如数组字面量或纯变量条件括号）中潜藏的 `$(...)` / 反引号 / 进程替换。
    pub(super) fn collect_substitutions(&mut self, text: &str, depth: usize) -> Result<(), String> {
        if depth > MAX_WRAPPER_DEPTH {
            return Err("wrapper 或替换体嵌套过深（超过 8 层）".to_string());
        }
        let is_pwsh = self.shell == ShellKind::Pwsh;
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0usize;
        while i < chars.len() {
            if let Some(next) = self.step_quoted_or_substitution(&chars, i, depth)? {
                i = next;
            } else if is_pwsh && chars[i] == '{' {
                let (block, end) =
                    extract_delimited(&chars, i + 1, '{', '}', "花括号未闭合", true)?;
                self.collect_segments(&block, depth + 1)?;
                i = end;
            } else {
                i += 1;
            }
        }
        Ok(())
    }

    /// 扫描未加引号的 POSIX heredoc 正文：单/双引号在 heredoc 正文中不抑制 `$(...)` 与反引号展开。
    fn collect_heredoc_substitutions(&mut self, body: &str, depth: usize) -> Result<(), String> {
        if depth > MAX_WRAPPER_DEPTH {
            return Err("wrapper 或替换体嵌套过深（超过 8 层）".to_string());
        }
        let chars: Vec<char> = body.chars().collect();
        let mut i = 0usize;
        while i < chars.len() {
            match chars[i] {
                '\\' if i + 1 < chars.len() => i += 2,
                '$' if chars.get(i + 1) == Some(&'(') => {
                    let (inner, end) =
                        extract_delimited(&chars, i + 2, '(', ')', "括号未闭合", false)?;
                    self.collect_segments(&inner, depth + 1)?;
                    i = end;
                }
                '`' => {
                    let (inner, end) = extract_backtick(&chars, i + 1)?;
                    self.collect_segments(&inner, depth + 1)?;
                    i = end;
                }
                _ => i += 1,
            }
        }
        Ok(())
    }

    /// 共用词法步进：处理转义、单/双引号（含双引号内替换）以及未引号的 `$()` / 反引号 / `<()`。
    /// 命中时递归收集内部替换体并返回消费后的新下标；未命中返回 `Ok(None)`。
    fn step_quoted_or_substitution(
        &mut self,
        chars: &[char],
        i: usize,
        depth: usize,
    ) -> Result<Option<usize>, String> {
        let is_pwsh = self.shell == ShellKind::Pwsh;
        match chars[i] {
            '\'' => {
                let end = find_closing(chars, i + 1, '\'', is_pwsh)?;
                Ok(Some(end + 1))
            }
            '"' => {
                let mut j = i + 1;
                let mut closed = false;
                while j < chars.len() {
                    if is_pwsh {
                        match chars[j] {
                            '`' if j + 1 < chars.len() => j += 2,
                            '"' if chars.get(j + 1) == Some(&'"') => j += 2,
                            '"' => {
                                closed = true;
                                break;
                            }
                            '$' if j + 1 < chars.len() && chars[j + 1] == '(' => {
                                let (body, end) =
                                    extract_delimited(chars, j + 2, '(', ')', "括号未闭合", true)?;
                                self.collect_segments(&body, depth + 1)?;
                                j = end;
                            }
                            _ => j += 1,
                        }
                    } else {
                        match chars[j] {
                            '\\' if j + 1 < chars.len() => j += 2,
                            '"' => {
                                closed = true;
                                break;
                            }
                            '$' if j + 1 < chars.len() && chars[j + 1] == '(' => {
                                let (body, end) = extract_delimited(
                                    chars,
                                    j + 2,
                                    '(',
                                    ')',
                                    "括号未闭合",
                                    false,
                                )?;
                                self.collect_segments(&body, depth + 1)?;
                                j = end;
                            }
                            '`' => {
                                let (body, end) = extract_backtick(chars, j + 1)?;
                                self.collect_segments(&body, depth + 1)?;
                                j = end;
                            }
                            _ => j += 1,
                        }
                    }
                }
                if !closed {
                    return Err("引号未闭合".to_string());
                }
                Ok(Some(j + 1))
            }
            '`' if is_pwsh && i + 1 < chars.len() => Ok(Some(i + 2)),
            '\\' if !is_pwsh && i + 1 < chars.len() => Ok(Some(i + 2)),
            '$' if i + 1 < chars.len() && chars[i + 1] == '(' => {
                let (body, end) =
                    extract_delimited(chars, i + 2, '(', ')', "括号未闭合", is_pwsh)?;
                self.collect_segments(&body, depth + 1)?;
                Ok(Some(end))
            }
            '`' if !is_pwsh => {
                let (body, end) = extract_backtick(chars, i + 1)?;
                self.collect_segments(&body, depth + 1)?;
                Ok(Some(end))
            }
            '<' | '>' if !is_pwsh && i + 1 < chars.len() && chars[i + 1] == '(' => {
                let (body, end) = extract_delimited(chars, i + 2, '(', ')', "括号未闭合", false)?;
                self.collect_segments(&body, depth + 1)?;
                Ok(Some(end))
            }
            _ => Ok(None),
        }
    }

    /// 处理一个顶层片段：按 shell 分词 → wrapper/控制流前导词剥离 → 动态命令名/通配符检查 → 收集。
    fn flush_segment(&mut self, piece: &str, depth: usize) -> Result<(), String> {
        let trimmed = piece.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let (words, unquoted_brace_words) = if self.shell == ShellKind::Pwsh {
            (split_pwsh_words(trimmed)?, Vec::new())
        } else {
            let words = shlex::split(trimmed).ok_or_else(|| "引号未闭合".to_string())?;
            let brace_words = collect_unquoted_brace_words(trimmed);
            (words, brace_words)
        };
        if words.is_empty() {
            return Ok(());
        }
        let words = self.strip_wrappers(words, depth)?;

        // trap 的 action 是 shell 源码，递归检查后再继续判定剩余词
        if words.first().map(|w| w == "trap").unwrap_or(false) {
            let mut idx = 1;
            if words.get(idx).map(|w| w == "--").unwrap_or(false) {
                idx += 1;
            }
            if let Some(action) = words.get(idx).filter(|w| !w.starts_with('-')) {
                self.collect_segments(action, depth + 1)?;
            }
        }

        let Some(first) = words.first() else {
            return Ok(());
        };
        let is_posix_test_bracket =
            self.shell != ShellKind::Pwsh && matches!(first.as_str(), "[" | "[[");
        if first.contains('$')
            || first.contains('`')
            || first.contains('*')
            || first.contains('?')
            || (!is_posix_test_bracket && first.contains('['))
            || (self.shell != ShellKind::Pwsh && first.contains('{'))
        {
            return Err(format!(
                "命令名含变量、命令替换、花括号展开或通配符（{first}），无法判定将要执行什么"
            ));
        }
        let mut seg = Segment::new(words);
        seg.unquoted_brace_words = unquoted_brace_words;
        self.out.push(seg);
        Ok(())
    }
}

/// 扫描非 PowerShell 命令段，找出在词法层面包含未引号且未转义 `{` 与 `}` 的词（用于区分花括号展开与引号包裹的字面文件名）。
fn collect_unquoted_brace_words(input: &str) -> Vec<String> {
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < len {
        while i < len && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        let mut word = String::new();
        let mut has_unquoted_open = false;
        let mut has_unquoted_close = false;
        while i < len && !chars[i].is_whitespace() {
            match chars[i] {
                '\'' => {
                    i += 1;
                    while i < len && chars[i] != '\'' {
                        word.push(chars[i]);
                        i += 1;
                    }
                    if i < len {
                        i += 1;
                    }
                }
                '"' => {
                    i += 1;
                    while i < len && chars[i] != '"' {
                        if chars[i] == '\\'
                            && i + 1 < len
                            && matches!(chars[i + 1], '"' | '\\' | '$' | '`' | '\n')
                        {
                            word.push(chars[i + 1]);
                            i += 2;
                            continue;
                        }
                        word.push(chars[i]);
                        i += 1;
                    }
                    if i < len {
                        i += 1;
                    }
                }
                '\\' if i + 1 < len => {
                    word.push(chars[i + 1]);
                    i += 2;
                }
                ch => {
                    if ch == '{' {
                        has_unquoted_open = true;
                    } else if ch == '}' {
                        has_unquoted_close = true;
                    }
                    word.push(ch);
                    i += 1;
                }
            }
        }
        if has_unquoted_open && has_unquoted_close {
            out.push(word);
        }
    }
    out
}

/// 判断 `'('` 紧邻的前缀末尾是否是 `VAR=` 形态的数组赋值头。
fn is_trailing_array_assignment(prefix: &str) -> bool {
    if !prefix.ends_with('=') {
        return false;
    }
    let last_token = prefix.rsplit(char::is_whitespace).next().unwrap_or("");
    is_assignment(last_token)
}

/// 判断 pwsh 中紧邻 `'('` 之前的前缀是否为控制流条件头（如 `if` / `elseif` / `while` / `switch`）。
fn is_pwsh_condition_header(prefix: &str) -> bool {
    let mut tokens = prefix.split_whitespace().peekable();
    while let Some(&tok) = tokens.peek() {
        if tok.eq_ignore_ascii_case("else") || tok.eq_ignore_ascii_case("do") {
            tokens.next();
        } else {
            break;
        }
    }
    let rest: Vec<&str> = tokens.collect();
    matches!(rest.as_slice(), [kw] if matches!(
        kw.to_ascii_lowercase().as_str(),
        "if" | "elseif" | "while" | "until" | "switch" | "for" | "foreach"
    ))
}

/// 判断 pwsh 条件括号体是否以字面命令而非纯变量/字面量表达式开头（如 `if (rm -Force x)`）。
fn pwsh_condition_looks_like_command(body: &str) -> bool {
    let trimmed = body.trim_start().trim_start_matches('!').trim_start();
    let Some(first_ch) = trimmed.chars().next() else {
        return false;
    };
    !matches!(first_ch, '$' | '\'' | '"' | '(' | '@' | '[' | '-' | '0'..='9')
}

/// 判断 pwsh 中紧邻 `'('` 之前是否为 `$var =` 赋值前缀。
fn is_pwsh_var_assignment_prefix(prefix: &str) -> bool {
    let Some(lhs) = prefix.trim_end().strip_suffix('=') else {
        return false;
    };
    let lhs = lhs.trim();
    lhs.starts_with('$') && !lhs.chars().any(char::is_whitespace)
}

/// 判断 pwsh 中紧邻 `'('` 之前是否为 `.NET/COM` 方法调用前缀（如 `.CreateShortcut`、`[IO.File]::Delete`、`$obj.Run`）。
/// 调用方通过 `after_pwsh_call_op` 独立拦截 `& $cmd.Method(...)`，此处仅判定词法形态。
fn is_pwsh_method_call_prefix(prefix: &str) -> bool {
    if prefix.is_empty() || prefix.ends_with(char::is_whitespace) {
        return false;
    }
    let token = prefix
        .rsplit_once(char::is_whitespace)
        .map(|(_, tok)| tok)
        .unwrap_or(prefix);
    let method_name = if let Some((_, name)) = token.rsplit_once("::") {
        name
    } else if let Some((_, name)) = token.rsplit_once('.') {
        name
    } else {
        return false;
    };
    !method_name.is_empty()
        && method_name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && method_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// 剥离 pwsh `{ ... }` 脚本块之前的控制流关键字与 `.` 调用算子，保留真实前置命令（如 `ForEach-Object`）。
fn strip_pwsh_block_prefix(prefix: &str) -> &str {
    let mut rest = prefix.trim();
    loop {
        if let Some(after_dot) = rest.strip_prefix('.')
            && (after_dot.is_empty() || after_dot.starts_with(char::is_whitespace))
        {
            rest = after_dot.trim_start();
            continue;
        }
        let first_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let first = &rest[..first_end];
        if matches!(
            first.to_ascii_lowercase().as_str(),
            "else" | "try" | "finally" | "do" | "begin" | "process" | "end"
        ) {
            rest = rest[first_end..].trim_start();
        } else {
            break;
        }
    }
    rest
}

/// 判断 chars[i] 处的 `&`/`|`/`;`/`\n` 是否是命令分隔符：
/// `&&`/`||` 是；`&>`、`>&`、`|&` 的黏连形态不是纯分隔或按分隔处理（`|&` 切在 `|`）。
fn is_separator(chars: &[char], i: usize) -> bool {
    let c = chars[i];
    match c {
        ';' | '\n' => true,
        '&' => {
            let next = chars.get(i + 1).copied();
            let prev = if i > 0 { Some(chars[i - 1]) } else { None };
            // &> 与 >& 是重定向，不是分隔符
            next != Some('>') && prev != Some('>')
        }
        '|' => true,
        _ => false,
    }
}

/// 分隔符消费长度：`&&`/`||` 占两字符，其余一字符。
fn separator_end(chars: &[char], i: usize) -> usize {
    if matches!(chars[i], '&' | '|') && chars.get(i + 1) == Some(&chars[i]) {
        i + 2
    } else {
        i + 1
    }
}

/// PowerShell 词法分词器：反引号 `` ` `` 为转义符，`\` 保持字面字符，单引号支持 `''` 转义，双引号支持 `` ` `` 与 `""` 转义。
fn split_pwsh_words(input: &str) -> Result<Vec<String>, String> {
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut words = Vec::new();
    let mut i = 0usize;
    while i < len {
        while i < len && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        let mut buf = String::new();
        while i < len && !chars[i].is_whitespace() {
            match chars[i] {
                '\'' => {
                    i += 1;
                    let mut closed = false;
                    while i < len {
                        if chars[i] == '\'' {
                            if i + 1 < len && chars[i + 1] == '\'' {
                                buf.push('\'');
                                i += 2;
                                continue;
                            }
                            closed = true;
                            i += 1;
                            break;
                        }
                        buf.push(chars[i]);
                        i += 1;
                    }
                    if !closed {
                        return Err("引号未闭合".to_string());
                    }
                }
                '"' => {
                    i += 1;
                    let mut closed = false;
                    while i < len {
                        if chars[i] == '`' && i + 1 < len {
                            buf.push(chars[i + 1]);
                            i += 2;
                            continue;
                        }
                        if chars[i] == '"' {
                            if i + 1 < len && chars[i + 1] == '"' {
                                buf.push('"');
                                i += 2;
                                continue;
                            }
                            closed = true;
                            i += 1;
                            break;
                        }
                        buf.push(chars[i]);
                        i += 1;
                    }
                    if !closed {
                        return Err("引号未闭合".to_string());
                    }
                }
                '`' => {
                    if i + 1 < len {
                        buf.push(chars[i + 1]);
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                ch => {
                    buf.push(ch);
                    i += 1;
                }
            }
        }
        words.push(buf);
    }
    Ok(words)
}

/// 从 from 开始找配对的闭引号，找不到报未闭合。
fn find_closing(
    chars: &[char],
    from: usize,
    quote: char,
    is_pwsh: bool,
) -> Result<usize, String> {
    let mut j = from;
    while j < chars.len() {
        if is_pwsh {
            if quote == '\'' && chars[j] == '\'' {
                if chars.get(j + 1) == Some(&'\'') {
                    j += 2;
                    continue;
                }
                return Ok(j);
            }
            if quote == '"' {
                if chars[j] == '`' && j + 1 < chars.len() {
                    j += 2;
                    continue;
                }
                if chars[j] == '"' {
                    if chars.get(j + 1) == Some(&'"') {
                        j += 2;
                        continue;
                    }
                    return Ok(j);
                }
            }
        } else {
            if quote == '"' && chars[j] == '\\' {
                j += 2;
                continue;
            }
            if chars[j] == quote {
                return Ok(j);
            }
        }
        j += 1;
    }
    Err("引号未闭合".to_string())
}

/// 提取成对定界符体（`( ... )` 或 `{ ... }`）：配对扫描，跳过转义与引号内定界符。
/// 返回 (体文本, 右定界符之后的位置)。
fn extract_delimited(
    chars: &[char],
    from: usize,
    open: char,
    close: char,
    unclosed_reason: &'static str,
    is_pwsh: bool,
) -> Result<(String, usize), String> {
    let mut depth = 1usize;
    let mut j = from;
    let mut pending_heredocs: Vec<HeredocSpec> = Vec::new();
    while j < chars.len() {
        if !is_pwsh
            && chars[j] == '#'
            && (j == from
                || chars[j - 1].is_whitespace()
                || matches!(chars[j - 1], ';' | '&' | '|' | '('))
        {
            while j < chars.len() && chars[j] != '\n' {
                j += 1;
            }
            continue;
        }
        match chars[j] {
            '`' if is_pwsh && j + 1 < chars.len() => {
                j += 2;
            }
            '\\' if !is_pwsh && j + 1 < chars.len() => {
                j += 2;
            }
            '\'' => {
                let end = find_closing(chars, j + 1, '\'', is_pwsh)?;
                j = end + 1;
            }
            '"' => {
                let end = find_closing(chars, j + 1, '"', is_pwsh)?;
                j = end + 1;
            }
            '<' if !is_pwsh
                && chars.get(j + 1) == Some(&'<')
                && chars.get(j + 2) != Some(&'<') =>
            {
                let (spec, end_idx) = parse_heredoc_spec(chars, j)?;
                pending_heredocs.push(spec);
                j = end_idx;
            }
            '\n' if !is_pwsh && !pending_heredocs.is_empty() => {
                j += 1;
                let specs = std::mem::take(&mut pending_heredocs);
                for hd in specs {
                    let (_, next_j) = consume_heredoc_body(chars, j, &hd)?;
                    j = next_j;
                }
            }
            ch if ch == open => {
                depth += 1;
                j += 1;
            }
            ch if ch == close => {
                depth -= 1;
                if depth == 0 {
                    return Ok((chars[from..j].iter().collect(), j + 1));
                }
                j += 1;
            }
            _ => j += 1,
        }
    }
    Err(unclosed_reason.to_string())
}

/// 提取反引号替换体。返回 (体文本, 反引号之后的位置)。
fn extract_backtick(chars: &[char], from: usize) -> Result<(String, usize), String> {
    let mut j = from;
    while j < chars.len() {
        if chars[j] == '\\' && j + 1 < chars.len() {
            j += 2;
            continue;
        }
        if chars[j] == '`' {
            return Ok((chars[from..j].iter().collect(), j + 1));
        }
        j += 1;
    }
    Err("反引号未闭合".to_string())
}

/// 剥离前导 `VAR=value` 赋值。
pub(super) fn strip_assignments(mut words: Vec<String>) -> Vec<String> {
    while let Some(first) = words.first() {
        if is_assignment(first) {
            words.remove(0);
        } else {
            break;
        }
    }
    words
}

pub(super) fn is_assignment(word: &str) -> bool {
    let Some(eq) = word.find('=') else {
        return false;
    };
    let name = &word[..eq];
    !name.is_empty()
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[derive(Debug, Clone)]
struct HeredocSpec {
    delimiter: String,
    quoted: bool,
    strip_tabs: bool,
}

/// 解析 POSIX `<<` / `<<-` 后的定界符及其引号状态，返回 `(spec, 消费后的下标)`。
fn parse_heredoc_spec(chars: &[char], start: usize) -> Result<(HeredocSpec, usize), String> {
    let mut j = start + 2;
    let strip_tabs = if chars.get(j) == Some(&'-') {
        j += 1;
        true
    } else {
        false
    };
    while j < chars.len() && matches!(chars[j], ' ' | '\t') {
        j += 1;
    }
    let mut delimiter = String::new();
    let mut quoted = false;
    while j < chars.len() {
        let ch = chars[j];
        if ch.is_whitespace() || matches!(ch, ';' | '&' | '|' | '(' | ')' | '<' | '>') {
            break;
        }
        match ch {
            '\'' => {
                quoted = true;
                let end = find_closing(chars, j + 1, '\'', false)?;
                delimiter.extend(&chars[j + 1..end]);
                j = end + 1;
            }
            '"' => {
                quoted = true;
                let end = find_closing(chars, j + 1, '"', false)?;
                delimiter.extend(&chars[j + 1..end]);
                j = end + 1;
            }
            '\\' if j + 1 < chars.len() => {
                quoted = true;
                delimiter.push(chars[j + 1]);
                j += 2;
            }
            _ => {
                delimiter.push(ch);
                j += 1;
            }
        }
    }
    if delimiter.is_empty() {
        return Err("heredoc 缺少有效的定界符".to_string());
    }
    Ok((
        HeredocSpec {
            delimiter,
            quoted,
            strip_tabs,
        },
        j,
    ))
}

/// 从换行后的 `from` 位置消费 heredoc 正文直到独立闭合定界符行；未闭合返回 `Err`。
fn consume_heredoc_body(
    chars: &[char],
    from: usize,
    spec: &HeredocSpec,
) -> Result<(String, usize), String> {
    let mut i = from;
    let mut body = String::new();
    while i < chars.len() {
        let line_start = i;
        while i < chars.len() && chars[i] != '\n' {
            i += 1;
        }
        let mut line_end = i;
        if line_end > line_start && chars[line_end - 1] == '\r' {
            line_end -= 1;
        }
        let line: String = chars[line_start..line_end].iter().collect();
        let next_i = if i < chars.len() && chars[i] == '\n' {
            i + 1
        } else {
            i
        };
        let candidate = if spec.strip_tabs {
            line.trim_start_matches('\t')
        } else {
            line.as_str()
        };
        if candidate == spec.delimiter {
            return Ok((body, next_i));
        }
        body.push_str(&line);
        body.push('\n');
        i = next_i;
    }
    Err(format!(
        "heredoc 定界符未闭合（缺少结束行 {}）",
        spec.delimiter
    ))
}

