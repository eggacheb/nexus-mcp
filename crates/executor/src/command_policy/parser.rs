use super::{MAX_WRAPPER_DEPTH, Segment, TargetPlatform};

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
                current.extend(&chars[i..next]);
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
                    } else if is_pwsh && !current.trim().is_empty() {
                        // pwsh 非段首括号子表达式（如 `echo (git push ...)` 或 `$x = (curl ...)`）：
                        // 括号内管道会直接执行，必须递归按命令段检查；外层用字面占位保留主命令匹配
                        if is_pwsh_var_assignment_prefix(&current) {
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
                        )?;
                        current.clear();
                        self.collect_segments(&body, depth + 1)?;
                    }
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
                '&' | '|' | ';' | '\n' if is_separator(&chars, i) => {
                    if !is_pwsh && case_depth > 0 && in_case_pattern && chars[i] == '|' {
                        // case 多分支模式 `a|b)` 中的 `|` 是模式分隔符，留在模式扫描态
                        current.push('|');
                        i += 1;
                    } else {
                        self.flush_segment_tracking_case(
                            &current,
                            depth,
                            &mut case_depth,
                            &mut in_case_pattern,
                        )?;
                        current.clear();
                        i = separator_end(&chars, i);
                    }
                }
                ch => {
                    current.push(ch);
                    i += 1;
                }
            }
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
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0usize;
        while i < chars.len() {
            if let Some(next) = self.step_quoted_or_substitution(&chars, i, depth)? {
                i = next;
            } else {
                i += 1;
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
        let words = if self.shell == ShellKind::Pwsh {
            split_pwsh_words(trimmed)?
        } else {
            shlex::split(trimmed).ok_or_else(|| "引号未闭合".to_string())?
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
        self.out.push(Segment::new(words));
        Ok(())
    }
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
    while j < chars.len() {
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

// ── 内置危险表 ───────────────────────────────────────────────────────────────

