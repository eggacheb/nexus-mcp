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
                '@' if is_pwsh && chars.get(i + 1) == Some(&'(') => {
                    let (body, end) =
                        extract_delimited(&chars, i + 2, '(', ')', "括号未闭合", true)?;
                    let rest_after_assign = peek_pwsh_assignments_rest(&current);
                    if (after_pwsh_call_op && current.trim().is_empty())
                        || rest_after_assign.trim() == "."
                    {
                        return Err(
                            "PowerShell 动态调用表达式 `& @(...)` 或 `. @(...)` 无法判定将要执行的命令"
                                .to_string(),
                        );
                    } else if !current.trim().is_empty() {
                        if !after_pwsh_call_op
                            && self.try_consume_pure_pwsh_assignment_prefix(&current)
                        {
                            current.clear();
                        } else {
                            current.push_str("__subexpr__");
                        }
                        self.collect_segments(&body, depth + 1)?;
                    } else {
                        self.collect_segments(&body, depth + 1)?;
                    }
                    after_pwsh_call_op = false;
                    i = end;
                }
                '(' => {
                    let (body, end) =
                        extract_delimited(&chars, i + 1, '(', ')', "括号未闭合", is_pwsh)?;
                    let pwsh_rest_after_assign = if is_pwsh && !after_pwsh_call_op {
                        peek_pwsh_assignments_rest(&current)
                    } else {
                        current.as_str()
                    };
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
                            false,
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
                    } else if is_pwsh
                        && !after_pwsh_call_op
                        && pwsh_rest_after_assign.trim() != "."
                        && split_pwsh_method_call_prefix(pwsh_rest_after_assign).is_some()
                    {
                        // pwsh .NET/COM 方法调用（如 `.CreateShortcut("...")`、`[IO.File]::Delete("...")`、`$obj.Run("...")`）：
                        // 括号内是方法参数表而非独立子命令；仍扫描参数中的 $(...)、@(...) 与 {...} 脚本块，并将该调用标记为不可静态审计走审批小窗；
                        // 若前缀包含赋值左值或命令词，先剥离左值（校验搜索路径环境变量篡改）并保留前置命令以便继续过 builtin_deny/deny/allow/ask。
                        self.collect_substitutions(&body, depth + 1)?;
                        let stripped = self.strip_pwsh_leading_assignments(&current);
                        let (head, method_tok) = split_pwsh_method_call_prefix(stripped.rest)
                            .map(|(h, m)| (h.to_string(), m.to_string()))
                            .unwrap_or_else(|| (String::new(), stripped.rest.to_string()));
                        self.push_pwsh_method_call(method_tok, false);
                        if head.trim().is_empty() {
                            current.clear();
                        } else {
                            current = format!("{head} __subexpr__");
                        }
                    } else if is_pwsh
                        && ((after_pwsh_call_op && current.trim().is_empty())
                            || pwsh_rest_after_assign.trim() == ".")
                    {
                        // `& (Get-Command rm)` / `. ("a.ps1")` 属于动态命令名调用，fail-closed 硬拒绝
                        return Err(
                            "PowerShell 动态调用表达式 `& (...)` 或 `. (...)` 无法判定将要执行的命令"
                                .to_string(),
                        );
                    } else if is_pwsh && !current.trim().is_empty() {
                        // pwsh 非段首括号子表达式（如 `echo (git push ...)` 或 `$x = (curl ...)`）：
                        // 括号内管道会直接执行，必须递归按命令段检查；外层用字面占位保留主命令匹配
                        if !after_pwsh_call_op
                            && self.try_consume_pure_pwsh_assignment_prefix(&current)
                        {
                            current.clear();
                        } else {
                            current.push_str("__subexpr__");
                        }
                        self.collect_segments(&body, depth + 1)?;
                    } else {
                        // git-bash 任意未引号 '('（子 shell / 函数头）与 pwsh 段首 '(...)'
                        self.flush_segment_tracking_case(
                            &current,
                            depth,
                            &mut case_depth,
                            &mut in_case_pattern,
                            after_pwsh_call_op,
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
                    if !after_pwsh_call_op
                        && self.try_consume_pure_pwsh_assignment_prefix(before_block)
                    {
                        current.clear();
                    } else {
                        self.flush_segment(before_block, depth, after_pwsh_call_op)?;
                        current.clear();
                    }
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
                        false,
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
                            false,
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
                        if is_pwsh_single_amp
                            && !after_pwsh_call_op
                            && self.try_consume_pure_pwsh_assignment_prefix(&current)
                        {
                            current.clear();
                        } else {
                            self.flush_segment_tracking_case(
                                &current,
                                depth,
                                &mut case_depth,
                                &mut in_case_pattern,
                                after_pwsh_call_op,
                            )?;
                            current.clear();
                        }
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
        self.flush_segment_tracking_case(
            &current,
            depth,
            &mut case_depth,
            &mut in_case_pattern,
            after_pwsh_call_op,
        )?;
        Ok(())
    }

    fn flush_segment_tracking_case(
        &mut self,
        piece: &str,
        depth: usize,
        case_depth: &mut usize,
        in_case_pattern: &mut bool,
        after_pwsh_call_op: bool,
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
                    return self.flush_segment(rest, depth, false);
                }
            }
        }
        self.flush_segment(piece, depth, after_pwsh_call_op)
    }

    /// 扫描非命令上下文（如数组字面量或纯变量条件括号）中潜藏的 `$(...)` / 反引号 / 进程替换，
    /// 并在 PowerShell 下同步捕获未加引号 `[...]::...` 静态成员访问、搜索路径环境变量赋值与 `@(...)` 数组子表达式。
    pub(super) fn collect_substitutions(&mut self, text: &str, depth: usize) -> Result<(), String> {
        if depth > MAX_WRAPPER_DEPTH {
            return Err("wrapper 或替换体嵌套过深（超过 8 层）".to_string());
        }
        let is_pwsh = self.shell == ShellKind::Pwsh;
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0usize;
        while i < chars.len() {
            if is_pwsh && chars[i] == '$' && chars.get(i + 1) != Some(&'(') {
                let (hijack_ident, next_i) = scan_pwsh_subst_var_token(&chars, i)?;
                if let Some(ident) = hijack_ident {
                    self.push_pwsh_env_hijack(&ident);
                }
                i = next_i;
            } else if is_pwsh && chars[i] == '@' && chars.get(i + 1) == Some(&'(') {
                let (arr_body, end) =
                    extract_delimited(&chars, i + 2, '(', ')', "括号未闭合", true)?;
                self.collect_segments(&arr_body, depth + 1)?;
                i = end;
            } else if is_pwsh
                && chars[i] == '['
                && let Some((member_tok, next_i)) = try_match_pwsh_static_member(&chars, i)?
            {
                self.push_pwsh_method_call(member_tok, true);
                i = next_i;
            } else if let Some(next) = self.step_quoted_or_substitution(&chars, i, depth)? {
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
            '$' if is_pwsh && i + 1 < chars.len() && chars[i + 1] == '{' => {
                let (_, end) = extract_pwsh_braced_var(chars, i + 2)?;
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

    fn push_pwsh_method_call(&mut self, member_tok: String, static_member: bool) {
        let mut seg = Segment::new(vec![member_tok]);
        seg.uninspectable_kind = UninspectableKind::PwshMethodCall;
        seg.uninspectable_reason = Some(if static_member {
            "包含 PowerShell .NET 静态类型成员访问，无法静态审计内部行为，需审批小窗确认后执行。"
                .to_string()
        } else {
            "包含 PowerShell .NET/COM 方法调用，无法静态审计内部行为，需审批小窗确认后执行。"
                .to_string()
        });
        self.out.push(seg);
    }

    fn push_pwsh_env_hijack(&mut self, env_ident: &str) {
        let mut seg = Segment::new(vec![format!("$env:{env_ident}")]);
        seg.uninspectable_kind = UninspectableKind::PwshEnvHijack;
        seg.uninspectable_reason = Some(format!(
            "修改 PowerShell 可执行搜索路径环境变量（env:{env_ident}）可能劫持后续命令或模块解析，需审批小窗确认后执行。"
        ));
        self.out.push(seg);
    }

    fn strip_pwsh_leading_assignments<'s>(&mut self, input: &'s str) -> PwshAssignmentStrip<'s> {
        let (rest, stripped_count, hijacks) = parse_pwsh_leading_assignments(input);
        for ident in hijacks {
            self.push_pwsh_env_hijack(&ident);
        }
        PwshAssignmentStrip {
            rest,
            stripped_count,
        }
    }

    fn try_consume_pure_pwsh_assignment_prefix(&mut self, input: &str) -> bool {
        let (rest, stripped_count, hijacks) = parse_pwsh_leading_assignments(input);
        if stripped_count > 0 && rest.trim().is_empty() {
            for ident in hijacks {
                self.push_pwsh_env_hijack(&ident);
            }
            true
        } else {
            false
        }
    }

    fn scan_all_unquoted_pwsh_static_members(&mut self, input: &str) -> Result<(), String> {
        let chars: Vec<char> = input.chars().collect();
        let mut i = 0usize;
        while i < chars.len() {
            match chars[i] {
                '\'' => {
                    let end = find_closing(&chars, i + 1, '\'', true)?;
                    i = end + 1;
                }
                '"' => {
                    let end = find_closing(&chars, i + 1, '"', true)?;
                    i = end + 1;
                }
                '`' if i + 1 < chars.len() => {
                    i += 2;
                }
                '[' => {
                    if let Some((member_tok, next_i)) = try_match_pwsh_static_member(&chars, i)? {
                        self.push_pwsh_method_call(member_tok, true);
                        i = next_i;
                    } else {
                        i += 1;
                    }
                }
                _ => i += 1,
            }
        }
        Ok(())
    }

    /// 处理一个顶层片段：按 shell 分词 → wrapper/控制流前导词剥离 → 动态命令名/通配符检查 → 收集。
    fn flush_segment(
        &mut self,
        piece: &str,
        depth: usize,
        after_pwsh_call_op: bool,
    ) -> Result<(), String> {
        let trimmed = piece.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        if self.shell == ShellKind::Pwsh {
            return self.flush_pwsh_segment(trimmed, depth, after_pwsh_call_op);
        }
        let words = shlex::split(trimmed).ok_or_else(|| "引号未闭合".to_string())?;
        let unquoted_brace_words = collect_unquoted_brace_words(trimmed);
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
        let is_posix_test_bracket = matches!(first.as_str(), "[" | "[[");
        if first.contains('$')
            || first.contains('`')
            || first.contains('*')
            || first.contains('?')
            || (!is_posix_test_bracket && first.contains('['))
            || first.contains('{')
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

    fn flush_pwsh_segment(
        &mut self,
        trimmed: &str,
        depth: usize,
        after_pwsh_call_op: bool,
    ) -> Result<(), String> {
        let mut rest = trimmed;
        if !after_pwsh_call_op {
            rest = strip_pwsh_keyword_only_prefix(rest);
            if rest.is_empty() {
                return Ok(());
            }
            let stripped = self.strip_pwsh_leading_assignments(rest);
            if stripped.stripped_count > 0 {
                if stripped.rest.is_empty() {
                    return Err("PowerShell 赋值语句缺少右值表达式".to_string());
                }
                rest = stripped.rest;
            }
            while let Some((member_tok, next_byte)) = try_match_pwsh_static_member_str(rest)? {
                self.push_pwsh_method_call(member_tok, true);
                let after_member = rest[next_byte..].trim_start();
                if after_member.is_empty() {
                    return Ok(());
                }
                if let Some(rhs) = strip_leading_pwsh_assign_op(after_member) {
                    let rhs = rhs.trim_start();
                    if rhs.is_empty() {
                        return Err("PowerShell 静态属性赋值缺少右值表达式".to_string());
                    }
                    let s2 = self.strip_pwsh_leading_assignments(rhs);
                    if s2.stripped_count > 0 {
                        if s2.rest.is_empty() {
                            return Err("PowerShell 赋值语句缺少右值表达式".to_string());
                        }
                        rest = s2.rest;
                    } else {
                        rest = rhs;
                    }
                    continue;
                }
                self.scan_all_unquoted_pwsh_static_members(after_member)?;
                return Ok(());
            }
        }

        self.scan_all_unquoted_pwsh_static_members(rest)?;
        let tokens = split_pwsh_tokens(rest)?;
        if tokens.is_empty() {
            return Ok(());
        }

        let is_dot_call = !tokens[0].pure_quoted && tokens[0].text == ".";
        if is_dot_call
            && let Some(target) = tokens.get(1)
            && (target.text.contains('$')
                || target.text.contains('`')
                || target.text.contains('*')
                || target.text.contains('?')
                || target.text.contains('['))
        {
            return Err(format!(
                "PowerShell 点源调用目标含变量或通配符（{}），无法判定将要执行什么",
                target.text
            ));
        }

        if !after_pwsh_call_op && !is_dot_call && is_pwsh_pure_value_expression(rest)? {
            return Ok(());
        }

        let words: Vec<String> = tokens.into_iter().map(|t| t.text).collect();
        let words = self.strip_wrappers(words, depth)?;
        let Some(first) = words.first() else {
            return Ok(());
        };
        if first.contains('$')
            || first.contains('`')
            || first.contains('*')
            || first.contains('?')
            || first.contains('[')
        {
            return Err(format!(
                "命令名含变量、命令替换或通配符（{first}），无法判定将要执行什么"
            ));
        }
        self.out.push(Segment::new(words));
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

struct PwshAssignmentStrip<'s> {
    rest: &'s str,
    stripped_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PwshWord {
    text: String,
    pure_quoted: bool,
    has_unquoted_backtick: bool,
}

fn validate_safe_pwsh_var_body(body: &str) -> Option<(Option<&str>, &str)> {
    if body.is_empty() {
        return None;
    }
    if let Some((scope, ident)) = body.split_once(':') {
        let valid_scope = scope.eq_ignore_ascii_case("env")
            || scope.eq_ignore_ascii_case("script")
            || scope.eq_ignore_ascii_case("global")
            || scope.eq_ignore_ascii_case("local")
            || scope.eq_ignore_ascii_case("private");
        if !valid_scope
            || ident.is_empty()
            || !ident.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return None;
        }
        Some((Some(scope), ident))
    } else {
        if !body.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
        Some((None, body))
    }
}

fn is_high_risk_pwsh_env_body(body: &str) -> Option<String> {
    let (Some(scope), ident) = validate_safe_pwsh_var_body(body)? else {
        return None;
    };
    if scope.eq_ignore_ascii_case("env")
        && (ident.eq_ignore_ascii_case("PATH")
            || ident.eq_ignore_ascii_case("PATHEXT")
            || ident.eq_ignore_ascii_case("PSModulePath"))
    {
        Some(ident.to_string())
    } else {
        None
    }
}

fn strip_leading_pwsh_assign_op(s: &str) -> Option<&str> {
    let ws = s.trim_start();
    if let Some(after_plus_eq) = ws.strip_prefix("+=") {
        if after_plus_eq.starts_with('=') {
            return None;
        }
        Some(after_plus_eq)
    } else if let Some(after_eq) = ws.strip_prefix('=') {
        if after_eq.starts_with('=') {
            return None;
        }
        Some(after_eq)
    } else {
        None
    }
}

fn parse_one_pwsh_scalar_assignment(input: &str) -> Option<(&str, Option<String>)> {
    let cur = input.trim_start();
    if !cur.starts_with('$') || cur.starts_with("$(") {
        return None;
    }
    let (var_body, after_var) = if let Some(after_open) = cur.strip_prefix("${") {
        let close_idx = after_open.find('}')?;
        let inner = &after_open[..close_idx];
        if inner.chars().any(|c| {
            c.is_whitespace() || matches!(c, '$' | '(' | ')' | '`' | '[' | ']' | '\'' | '"')
        }) {
            return None;
        }
        (inner, &after_open[close_idx + 1..])
    } else {
        let after_dollar = &cur[1..];
        let end_idx = after_dollar
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == ':'))
            .unwrap_or(after_dollar.len());
        if end_idx == 0 {
            return None;
        }
        let tail = &after_dollar[end_idx..];
        if let Some(next_ch) = tail.chars().next()
            && !next_ch.is_whitespace()
            && next_ch != '='
            && next_ch != '+'
        {
            return None;
        }
        (&after_dollar[..end_idx], tail)
    };
    validate_safe_pwsh_var_body(var_body)?;
    let after_op = strip_leading_pwsh_assign_op(after_var)?;
    let hijack = is_high_risk_pwsh_env_body(var_body);
    Some((after_op.trim_start(), hijack))
}

fn parse_pwsh_leading_assignments(input: &str) -> (&str, usize, Vec<String>) {
    let mut cur = input.trim_start();
    let mut count = 0usize;
    let mut hijacks = Vec::new();
    while let Some((next_cur, hijack)) = parse_one_pwsh_scalar_assignment(cur) {
        if let Some(h) = hijack {
            hijacks.push(h);
        }
        cur = next_cur;
        count += 1;
    }
    (cur, count, hijacks)
}

fn peek_pwsh_assignments_rest(input: &str) -> &str {
    parse_pwsh_leading_assignments(input).0
}

fn extract_pwsh_braced_var(chars: &[char], from: usize) -> Result<(String, usize), String> {
    let mut j = from;
    let mut out = String::new();
    while j < chars.len() {
        if chars[j] == '`' && j + 1 < chars.len() {
            out.push(chars[j]);
            out.push(chars[j + 1]);
            j += 2;
            continue;
        }
        if chars[j] == '}' {
            return Ok((out, j + 1));
        }
        out.push(chars[j]);
        j += 1;
    }
    Err("花括号变量未闭合".to_string())
}

fn unescape_pwsh_backticks(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '`' && i + 1 < chars.len() {
            out.push(chars[i + 1]);
            i += 2;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn scan_pwsh_subst_var_token(
    chars: &[char],
    start: usize,
) -> Result<(Option<String>, usize), String> {
    debug_assert_eq!(chars[start], '$');
    let (unescaped_body, end_var) = if chars.get(start + 1) == Some(&'{') {
        let (raw_inner, end_idx) = extract_pwsh_braced_var(chars, start + 2)?;
        (unescape_pwsh_backticks(&raw_inner), end_idx)
    } else {
        let mut j = start + 1;
        let mut body = String::new();
        while j < chars.len() {
            if chars[j] == '`' && j + 1 < chars.len() {
                body.push(chars[j + 1]);
                j += 2;
            } else if chars[j].is_ascii_alphanumeric() || chars[j] == '_' || chars[j] == ':' {
                body.push(chars[j]);
                j += 1;
            } else {
                break;
            }
        }
        if j == start + 1 {
            return Ok((None, start + 1));
        }
        (body, j)
    };

    let mut k = end_var;
    while k < chars.len() && chars[k].is_whitespace() && chars[k] != '\n' {
        k += 1;
    }
    let is_assign = if chars.get(k) == Some(&'+') && chars.get(k + 1) == Some(&'=') {
        chars.get(k + 2) != Some(&'=')
    } else if chars.get(k) == Some(&'=') {
        chars.get(k + 1) != Some(&'=')
    } else {
        false
    };
    if is_assign && let Some(ident) = is_high_risk_pwsh_env_body(&unescaped_body) {
        return Ok((Some(ident), end_var));
    }
    Ok((None, end_var))
}

fn try_match_pwsh_static_member(
    chars: &[char],
    start: usize,
) -> Result<Option<(String, usize)>, String> {
    if chars.get(start) != Some(&'[') {
        return Ok(None);
    }
    let mut j = start + 1;
    let mut bdepth = 1usize;
    while j < chars.len() && bdepth > 0 {
        match chars[j] {
            '\'' => {
                let end = find_closing(chars, j + 1, '\'', true)?;
                j = end + 1;
            }
            '"' => {
                let end = find_closing(chars, j + 1, '"', true)?;
                j = end + 1;
            }
            '`' if j + 1 < chars.len() => {
                j += 2;
            }
            '[' => {
                bdepth += 1;
                j += 1;
            }
            ']' => {
                bdepth -= 1;
                j += 1;
            }
            _ => j += 1,
        }
    }
    if bdepth != 0 {
        return Ok(None);
    }
    let mut m = j;
    while m < chars.len() && chars[m].is_whitespace() && chars[m] != '\n' {
        m += 1;
    }
    if chars.get(m) != Some(&':') || chars.get(m + 1) != Some(&':') {
        return Ok(None);
    }
    let mut n = m + 2;
    while n < chars.len() && chars[n].is_whitespace() && chars[n] != '\n' {
        n += 1;
    }
    if let Some(&ch) = chars.get(n) {
        if ch == '\'' || ch == '"' {
            let end = find_closing(chars, n + 1, ch, true)?;
            n = end + 1;
        } else if ch == '$' {
            n += 1;
            if chars.get(n) == Some(&'{') {
                let (_, end) = extract_pwsh_braced_var(chars, n + 1)?;
                n = end;
            } else {
                while n < chars.len() && (chars[n].is_ascii_alphanumeric() || chars[n] == '_') {
                    n += 1;
                }
            }
        } else {
            while n < chars.len() {
                if chars[n] == '`' && n + 1 < chars.len() {
                    n += 2;
                } else if chars[n].is_ascii_alphanumeric() || chars[n] == '_' {
                    n += 1;
                } else {
                    break;
                }
            }
        }
    }
    let raw_tok: String = chars[start..n].iter().collect();
    Ok(Some((raw_tok, n)))
}

fn try_match_pwsh_static_member_str(s: &str) -> Result<Option<(String, usize)>, String> {
    let trimmed = s.trim_start();
    if !trimmed.starts_with('[') {
        return Ok(None);
    }
    let lead_bytes = s.len() - trimmed.len();
    let chars: Vec<char> = trimmed.chars().collect();
    let Some((tok, next_char_idx)) = try_match_pwsh_static_member(&chars, 0)? else {
        return Ok(None);
    };
    let consumed_bytes: usize = chars[..next_char_idx].iter().map(|c| c.len_utf8()).sum();
    Ok(Some((tok, lead_bytes + consumed_bytes)))
}

/// 判断并拆分 pwsh 中紧邻 `'('` 之前的 `.NET/COM` 方法调用前缀（如 `.CreateShortcut`、`[IO.File]::Delete`、`[List[string]]::new`、`$obj.Run`）。
/// 调用方通过 `after_pwsh_call_op` 独立拦截 `& $cmd.Method(...)`。
fn split_pwsh_method_call_prefix(prefix: &str) -> Option<(&str, &str)> {
    if prefix.is_empty() || prefix.ends_with(char::is_whitespace) {
        return None;
    }
    // 1. 优先扫描未加引号的 `[...]::Member` 静态类型方法前缀（支持泛型类型参数内含空格或逗号）
    let chars: Vec<char> = prefix.chars().collect();
    let mut i = 0usize;
    let mut byte_pos = 0usize;
    while i < chars.len() {
        match chars[i] {
            '\'' => {
                let end = find_closing(&chars, i + 1, '\'', true).ok()?;
                byte_pos += chars[i..=end].iter().map(|c| c.len_utf8()).sum::<usize>();
                i = end + 1;
            }
            '"' => {
                let end = find_closing(&chars, i + 1, '"', true).ok()?;
                byte_pos += chars[i..=end].iter().map(|c| c.len_utf8()).sum::<usize>();
                i = end + 1;
            }
            '`' if i + 1 < chars.len() => {
                byte_pos += chars[i].len_utf8() + chars[i + 1].len_utf8();
                i += 2;
            }
            '[' => {
                if let Ok(Some((_, end_char))) = try_match_pwsh_static_member(&chars, i)
                    && end_char == chars.len()
                {
                    let head = prefix[..byte_pos].trim_end();
                    let method_tok = &prefix[byte_pos..];
                    return Some((head, method_tok));
                }
                byte_pos += chars[i].len_utf8();
                i += 1;
            }
            _ => {
                byte_pos += chars[i].len_utf8();
                i += 1;
            }
        }
    }

    // 2. 实例或 COM 方法调用 `obj.Method` / `.Method`
    let (head, token) = match prefix.rsplit_once(char::is_whitespace) {
        Some((h, tok)) => (h, tok),
        None => ("", prefix),
    };
    let (_, method_name) = token.rsplit_once('.')?;
    let valid_method = !method_name.is_empty()
        && method_name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && method_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_');
    valid_method.then_some((head, token))
}

fn strip_pwsh_keyword_only_prefix(input: &str) -> &str {
    let mut rest = input.trim();
    loop {
        let first_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let first = &rest[..first_end];
        if matches!(
            first.to_ascii_lowercase().as_str(),
            "else" | "try" | "finally" | "do"
        ) {
            rest = rest[first_end..].trim_start();
        } else {
            break;
        }
    }
    rest
}

/// 剥离 pwsh `{ ... }` 脚本块之前的控制流关键字与纯 `. { ... }` 点源块算子，保留真实前置命令（如 `ForEach-Object` 或 `. "a.ps1"`）。
fn strip_pwsh_block_prefix(prefix: &str) -> &str {
    let mut rest = prefix.trim();
    loop {
        if rest == "." {
            return "";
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

/// PowerShell 词法分词器：保留每个词元的引号包裹与未引号反引号标记，反引号 `` ` `` 为转义符，`\` 保持字面字符。
fn split_pwsh_tokens(input: &str) -> Result<Vec<PwshWord>, String> {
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
        // 识别紧邻引号或变量的段首 `.` 点源运算符（如 `."a.ps1"`、`.$script`）
        if words.is_empty()
            && chars[i] == '.'
            && matches!(chars.get(i + 1), Some(&'\'') | Some(&'"') | Some(&'$'))
        {
            words.push(PwshWord {
                text: ".".to_string(),
                pure_quoted: false,
                has_unquoted_backtick: false,
            });
            i += 1;
            continue;
        }
        let mut buf = String::new();
        let mut quoted_spans = 0usize;
        let mut saw_unquoted_char = false;
        let mut has_unquoted_backtick = false;
        while i < len && !chars[i].is_whitespace() {
            match chars[i] {
                '\'' => {
                    quoted_spans += 1;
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
                    quoted_spans += 1;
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
                    saw_unquoted_char = true;
                    has_unquoted_backtick = true;
                    if i + 1 < len {
                        buf.push(chars[i + 1]);
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                '$' if chars.get(i + 1) == Some(&'{') => {
                    saw_unquoted_char = true;
                    let (inner, end) = extract_pwsh_braced_var(&chars, i + 2)?;
                    buf.push_str("${");
                    buf.push_str(&inner);
                    buf.push('}');
                    i = end;
                }
                ch => {
                    saw_unquoted_char = true;
                    buf.push(ch);
                    i += 1;
                }
            }
        }
        words.push(PwshWord {
            text: buf,
            pure_quoted: quoted_spans > 0 && !saw_unquoted_char,
            has_unquoted_backtick,
        });
    }
    Ok(words)
}

fn is_pwsh_number_literal(s: &str) -> bool {
    let s = s.strip_prefix(['+', '-']).unwrap_or(s);
    if s.is_empty() {
        return false;
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit());
    }
    let mut saw_digit = false;
    let mut saw_dot = false;
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            saw_digit = true;
        } else if ch == '.' && !saw_dot {
            saw_dot = true;
        } else {
            return false;
        }
    }
    saw_digit
}

fn is_safe_pwsh_variable_str(s: &str) -> bool {
    if let Some(after_open) = s.strip_prefix("${")
        && let Some(inner) = after_open.strip_suffix('}')
    {
        if inner.chars().any(|c| {
            c.is_whitespace() || matches!(c, '$' | '(' | ')' | '`' | '[' | ']' | '\'' | '"')
        }) {
            return false;
        }
        return validate_safe_pwsh_var_body(inner).is_some();
    }
    if let Some(body) = s.strip_prefix('$') {
        return validate_safe_pwsh_var_body(body).is_some();
    }
    false
}

fn split_pwsh_unquoted_commas(input: &str) -> Result<Vec<&str>, String> {
    let chars: Vec<char> = input.chars().collect();
    let mut parts = Vec::new();
    let mut start_byte = 0usize;
    let mut cur_byte = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        match chars[i] {
            '\'' => {
                let end = find_closing(&chars, i + 1, '\'', true)?;
                cur_byte += chars[i..=end].iter().map(|c| c.len_utf8()).sum::<usize>();
                i = end + 1;
            }
            '"' => {
                let end = find_closing(&chars, i + 1, '"', true)?;
                cur_byte += chars[i..=end].iter().map(|c| c.len_utf8()).sum::<usize>();
                i = end + 1;
            }
            '`' if i + 1 < chars.len() => {
                cur_byte += chars[i].len_utf8() + chars[i + 1].len_utf8();
                i += 2;
            }
            '$' if chars.get(i + 1) == Some(&'{') => {
                let (_, end) = extract_pwsh_braced_var(&chars, i + 2)?;
                cur_byte += chars[i..end].iter().map(|c| c.len_utf8()).sum::<usize>();
                i = end;
            }
            ',' => {
                parts.push(&input[start_byte..cur_byte]);
                cur_byte += 1;
                start_byte = cur_byte;
                i += 1;
            }
            _ => {
                cur_byte += chars[i].len_utf8();
                i += 1;
            }
        }
    }
    parts.push(&input[start_byte..]);
    Ok(parts)
}

fn is_pwsh_pure_value_expression(rest: &str) -> Result<bool, String> {
    let items = split_pwsh_unquoted_commas(rest)?;
    if items.is_empty() {
        return Ok(false);
    }
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        let toks = split_pwsh_tokens(trimmed)?;
        if toks.len() != 1 {
            return Ok(false);
        }
        let tok = &toks[0];
        let is_val = tok.pure_quoted
            || (!tok.has_unquoted_backtick && is_pwsh_number_literal(&tok.text))
            || (!tok.has_unquoted_backtick && is_safe_pwsh_variable_str(&tok.text));
        if !is_val {
            return Ok(false);
        }
    }
    Ok(true)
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

