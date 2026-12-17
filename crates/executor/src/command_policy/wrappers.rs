use super::{MAX_WRAPPER_DEPTH, executable_lookup_key_for_platform};
use super::parser::{SegmentCollector, ShellKind, is_assignment, strip_assignments};

impl<'a> SegmentCollector<'a> {
    /// 剥离 sudo / env / nohup / nice / timeout / stdbuf / setsid / busybox wrapper 及各 shell 的花括号组与控制流前导关键字（深度计数防炸）。
    pub(super) fn strip_wrappers(&self, words: Vec<String>, depth: usize) -> Result<Vec<String>, String> {
        if depth > MAX_WRAPPER_DEPTH {
            return Err("wrapper 嵌套过深（超过 8 层）".to_string());
        }
        let mut words = strip_assignments(words);
        if self.shell == ShellKind::Pwsh {
            loop {
                let Some(head) = words.first().map(String::as_str) else {
                    return Ok(words);
                };
                if head.eq_ignore_ascii_case("else")
                    || head.eq_ignore_ascii_case("try")
                    || head.eq_ignore_ascii_case("finally")
                    || head.eq_ignore_ascii_case("do")
                {
                    words.remove(0);
                } else {
                    break;
                }
            }
        } else {
            // 花括号组与控制流关键字不消耗 wrapper 递归预算，循环剥离紧随其后的真实子命令
            loop {
                while matches!(words.last().map(String::as_str), Some("}")) && words.len() == 1 {
                    words.pop();
                }
                let Some(head) = words.first().map(String::as_str) else {
                    return Ok(words);
                };
                match head {
                    "}" | "fi" | "done" | "esac" if words.len() == 1 => {
                        words.clear();
                        return Ok(words);
                    }
                    "{" | "then" | "else" | "do" | "if" | "elif" | "while" | "until" | "!" => {
                        words.remove(0);
                        words = strip_assignments(words);
                    }
                    "time" => {
                        words.remove(0);
                        while matches!(words.first().map(String::as_str), Some("-p" | "--")) {
                            words.remove(0);
                        }
                        words = strip_assignments(words);
                    }
                    _ => break,
                }
            }
        }
        let Some(first) = words.first().cloned() else {
            return Ok(words);
        };
        let normalized_first = executable_lookup_key_for_platform(
            &first,
            self.platform.is_windows,
            self.platform.fold_case,
        );
        match normalized_first.as_deref() {
            Some("sudo") => {
                let mut rest = words[1..].to_vec();
                while let Some(arg) = rest.first().cloned() {
                    if arg == "--" {
                        rest.remove(0);
                        break;
                    }
                    if let Some(short_flags) = arg.strip_prefix('-') {
                        if arg.contains('$') || arg.contains('`') {
                            return Err(format!("sudo 选项含动态展开（{arg}），无法判定将要执行什么"));
                        }
                        if matches!(
                            arg.as_str(),
                            "--user"
                                | "--group"
                                | "--chdir"
                                | "--close-from"
                                | "--host"
                                | "--prompt"
                                | "--role"
                                | "--type"
                                | "--command-timeout"
                        ) {
                            rest.remove(0);
                            if rest.is_empty() {
                                return Ok(words);
                            }
                            rest.remove(0);
                        } else if arg.starts_with("--") {
                            if matches!(
                                arg.split('=').next().unwrap_or(""),
                                "--user"
                                    | "--group"
                                    | "--chdir"
                                    | "--close-from"
                                    | "--host"
                                    | "--prompt"
                                    | "--role"
                                    | "--type"
                                    | "--command-timeout"
                                    | "--non-interactive"
                                    | "--preserve-env"
                                    | "--set-home"
                                    | "--reset-timestamp"
                                    | "--background"
                                    | "--bell"
                                    | "--stdin"
                            ) {
                                rest.remove(0);
                            } else if matches!(arg.as_str(), "--version" | "--list") {
                                return Ok(words);
                            } else if matches!(arg.as_str(), "--login" | "--shell") {
                                if rest.len() == 1 {
                                    return Ok(words);
                                }
                                return Err(format!("sudo {arg} 带后续命令参数，无法安全判定将要执行什么"));
                            } else {
                                return Err(format!("无法安全解析 sudo 选项（{arg}）"));
                            }
                        } else {
                            // 逐字符解析 POSIX 短选项簇（如 -nu root）
                            let chars: Vec<char> = short_flags.chars().collect();
                            if chars.is_empty() {
                                return Err(format!("无法安全解析 sudo 选项（{arg}）"));
                            }
                            let mut consumes_next = false;
                            let mut keep_original = false;
                            let mut shell_flag = false;
                            for (i, ch) in chars.iter().enumerate() {
                                match ch {
                                    'u' | 'g' | 'C' | 'D' | 'R' | 'h' | 'p' | 'r' | 't' | 'T' => {
                                        if i + 1 == chars.len() {
                                            consumes_next = true;
                                        }
                                        break;
                                    }
                                    'n' | 'E' | 'H' | 'A' | 'b' | 'B' | 'k' | 'K' | 'P' | 'S' => {}
                                    'v' | 'V' | 'l' => {
                                        keep_original = true;
                                        break;
                                    }
                                    'i' | 's' => {
                                        shell_flag = true;
                                        break;
                                    }
                                    _ => return Err(format!("无法安全解析 sudo 选项（{arg}）")),
                                }
                            }
                            if shell_flag {
                                if rest.len() == 1 {
                                    return Ok(words);
                                }
                                return Err(format!("sudo {arg} 带后续命令参数，无法安全判定将要执行什么"));
                            }
                            if keep_original {
                                return Ok(words);
                            }
                            rest.remove(0);
                            if consumes_next {
                                if rest.is_empty() {
                                    return Ok(words);
                                }
                                rest.remove(0);
                            }
                        }
                    } else if is_assignment(&arg) {
                        rest.remove(0);
                    } else {
                        break;
                    }
                }
                if rest.is_empty() {
                    return Ok(words);
                }
                self.strip_wrappers(rest, depth + 1)
            }
            Some("env") => {
                let mut rest = words[1..].to_vec();
                while let Some(arg) = rest.first().cloned() {
                    if arg == "--" {
                        rest.remove(0);
                        break;
                    }
                    if arg == "-" {
                        rest.remove(0);
                    } else if let Some(short_flags) = arg.strip_prefix('-') {
                        if arg.contains('$') || arg.contains('`') {
                            return Err(format!("env 选项含动态展开（{arg}），无法判定将要执行什么"));
                        }
                        if matches!(arg.as_str(), "--unset" | "--chdir") {
                            rest.remove(0);
                            if rest.is_empty() {
                                return Ok(words);
                            }
                            rest.remove(0);
                        } else if arg.starts_with("--") {
                            if matches!(arg.as_str(), "--version" | "--help") {
                                return Ok(words);
                            }
                            if matches!(
                                arg.split('=').next().unwrap_or(""),
                                "--ignore-environment" | "--null" | "--unset" | "--chdir"
                            ) {
                                rest.remove(0);
                            } else {
                                return Err(format!("无法安全解析 env 选项（{arg}）"));
                            }
                        } else {
                            let chars: Vec<char> = short_flags.chars().collect();
                            let mut consumes_next = false;
                            for (i, ch) in chars.iter().enumerate() {
                                match ch {
                                    'u' | 'C' | 'P' => {
                                        if i + 1 == chars.len() {
                                            consumes_next = true;
                                        }
                                        break;
                                    }
                                    'i' | '0' => {}
                                    _ => return Err(format!("无法安全解析 env 选项（{arg}）")),
                                }
                            }
                            rest.remove(0);
                            if consumes_next {
                                if rest.is_empty() {
                                    return Ok(words);
                                }
                                rest.remove(0);
                            }
                        }
                    } else if is_assignment(&arg) {
                        rest.remove(0);
                    } else {
                        break;
                    }
                }
                if rest.is_empty() {
                    return Ok(words);
                }
                self.strip_wrappers(rest, depth + 1)
            }
            Some("command") => {
                let mut rest = words[1..].to_vec();
                while let Some(arg) = rest.first().cloned() {
                    if arg == "--" {
                        rest.remove(0);
                        break;
                    }
                    if let Some(short_flags) = arg.strip_prefix('-') {
                        if short_flags.is_empty() {
                            return Err(format!("无法安全解析 command 选项（{arg}）"));
                        }
                        let mut is_query = false;
                        for ch in short_flags.chars() {
                            match ch {
                                'p' => {}
                                'v' | 'V' => is_query = true,
                                _ => return Err(format!("无法安全解析 command 选项（{arg}）")),
                            }
                        }
                        if is_query {
                            return Ok(words);
                        }
                        rest.remove(0);
                    } else {
                        break;
                    }
                }
                if rest.is_empty() {
                    return Ok(words);
                }
                self.strip_wrappers(rest, depth + 1)
            }
            Some("exec") => {
                let mut rest = words[1..].to_vec();
                while let Some(arg) = rest.first().cloned() {
                    if arg == "--" {
                        rest.remove(0);
                        break;
                    }
                    if let Some(short_flags) = arg.strip_prefix('-') {
                        if arg.contains('$') || arg.contains('`') {
                            return Err(format!("exec 选项含动态展开（{arg}），无法判定将要执行什么"));
                        }
                        let chars: Vec<char> = short_flags.chars().collect();
                        if chars.is_empty() {
                            return Err(format!("无法安全解析 exec 选项（{arg}）"));
                        }
                        let mut consumes_next = false;
                        for (i, ch) in chars.iter().enumerate() {
                            match ch {
                                'a' => {
                                    if i + 1 == chars.len() {
                                        consumes_next = true;
                                    }
                                    break;
                                }
                                'c' | 'l' => {}
                                _ => return Err(format!("无法安全解析 exec 选项（{arg}）")),
                            }
                        }
                        rest.remove(0);
                        if consumes_next {
                            if rest.is_empty() {
                                return Ok(words);
                            }
                            rest.remove(0);
                        }
                    } else {
                        break;
                    }
                }
                if rest.is_empty() {
                    return Ok(words);
                }
                self.strip_wrappers(rest, depth + 1)
            }
            Some("builtin") => {
                let mut rest = words[1..].to_vec();
                if matches!(rest.first().map(String::as_str), Some("--")) {
                    rest.remove(0);
                }
                if rest.is_empty() {
                    return Ok(words);
                }
                self.strip_wrappers(rest, depth + 1)
            }
            Some("nohup") => {
                let mut rest = words[1..].to_vec();
                if let Some(arg) = rest.first().cloned() {
                    if arg == "--" {
                        rest.remove(0);
                    } else if matches!(arg.as_str(), "--help" | "--version") {
                        return Ok(words);
                    } else if arg.starts_with('-') {
                        return Err(format!("无法安全解析 nohup 选项（{arg}）"));
                    }
                }
                if rest.is_empty() {
                    return Ok(words);
                }
                self.strip_wrappers(rest, depth + 1)
            }
            Some("nice") => {
                let mut rest = words[1..].to_vec();
                while let Some(arg) = rest.first().cloned() {
                    if arg == "--" {
                        rest.remove(0);
                        break;
                    }
                    if matches!(arg.as_str(), "--help" | "--version") {
                        return Ok(words);
                    }
                    if arg == "-n" || arg == "--adjustment" {
                        rest.remove(0);
                        if rest.is_empty() {
                            return Ok(words);
                        }
                        rest.remove(0);
                    } else if arg.starts_with("--adjustment=") {
                        rest.remove(0);
                    } else if let Some(short) = arg.strip_prefix('-') {
                        if let Some(after_n) = short.strip_prefix('n')
                            && !after_n.is_empty()
                        {
                            rest.remove(0);
                        } else if !short.is_empty()
                            && short
                                .strip_prefix(['+', '-'])
                                .unwrap_or(short)
                                .bytes()
                                .all(|b| b.is_ascii_digit())
                        {
                            // 兼容旧式 `nice -10 cmd` / `nice --10 cmd`
                            rest.remove(0);
                        } else {
                            return Err(format!("无法安全解析 nice 选项（{arg}）"));
                        }
                    } else {
                        break;
                    }
                }
                if rest.is_empty() {
                    return Ok(words);
                }
                self.strip_wrappers(rest, depth + 1)
            }
            Some("timeout") => {
                let mut rest = words[1..].to_vec();
                while let Some(arg) = rest.first().cloned() {
                    if arg == "--" {
                        rest.remove(0);
                        break;
                    }
                    if matches!(arg.as_str(), "--help" | "--version") {
                        return Ok(words);
                    }
                    if matches!(arg.as_str(), "--kill-after" | "--signal") {
                        rest.remove(0);
                        if rest.is_empty() {
                            return Ok(words);
                        }
                        rest.remove(0);
                    } else if arg.starts_with("--kill-after=")
                        || arg.starts_with("--signal=")
                        || matches!(
                            arg.as_str(),
                            "--preserve-status" | "--foreground" | "--verbose"
                        )
                    {
                        rest.remove(0);
                    } else if let Some(short) = arg.strip_prefix('-') {
                        if short.is_empty() || arg.starts_with("--") {
                            return Err(format!("无法安全解析 timeout 选项（{arg}）"));
                        }
                        let chars: Vec<char> = short.chars().collect();
                        let mut consumes_next = false;
                        for (i, ch) in chars.iter().enumerate() {
                            match ch {
                                'k' | 's' => {
                                    if i + 1 == chars.len() {
                                        consumes_next = true;
                                    }
                                    break;
                                }
                                'v' => {}
                                _ => return Err(format!("无法安全解析 timeout 选项（{arg}）")),
                            }
                        }
                        rest.remove(0);
                        if consumes_next {
                            if rest.is_empty() {
                                return Ok(words);
                            }
                            rest.remove(0);
                        }
                    } else {
                        break;
                    }
                }
                // 首个位置参数为 DURATION，跳过后进入真实命令
                if rest.len() <= 1 {
                    return Ok(words);
                }
                rest.remove(0);
                self.strip_wrappers(rest, depth + 1)
            }
            Some("stdbuf") => {
                let mut rest = words[1..].to_vec();
                while let Some(arg) = rest.first().cloned() {
                    if arg == "--" {
                        rest.remove(0);
                        break;
                    }
                    if matches!(arg.as_str(), "--help" | "--version") {
                        return Ok(words);
                    }
                    if matches!(arg.as_str(), "--input" | "--output" | "--error") {
                        rest.remove(0);
                        if rest.is_empty() {
                            return Ok(words);
                        }
                        rest.remove(0);
                    } else if arg.starts_with("--input=")
                        || arg.starts_with("--output=")
                        || arg.starts_with("--error=")
                    {
                        rest.remove(0);
                    } else if let Some(short) = arg.strip_prefix('-') {
                        if short.is_empty() || arg.starts_with("--") {
                            return Err(format!("无法安全解析 stdbuf 选项（{arg}）"));
                        }
                        let chars: Vec<char> = short.chars().collect();
                        let consumes_next = match chars[0] {
                            'i' | 'o' | 'e' => chars.len() == 1,
                            _ => return Err(format!("无法安全解析 stdbuf 选项（{arg}）")),
                        };
                        rest.remove(0);
                        if consumes_next {
                            if rest.is_empty() {
                                return Ok(words);
                            }
                            rest.remove(0);
                        }
                    } else {
                        break;
                    }
                }
                if rest.is_empty() {
                    return Ok(words);
                }
                self.strip_wrappers(rest, depth + 1)
            }
            Some("setsid") => {
                let mut rest = words[1..].to_vec();
                while let Some(arg) = rest.first().cloned() {
                    if arg == "--" {
                        rest.remove(0);
                        break;
                    }
                    if matches!(arg.as_str(), "-h" | "--help" | "-V" | "--version") {
                        return Ok(words);
                    }
                    if matches!(arg.as_str(), "--ctty" | "--fork" | "--wait") {
                        rest.remove(0);
                    } else if let Some(short) = arg.strip_prefix('-') {
                        if short.is_empty() || arg.starts_with("--") {
                            return Err(format!("无法安全解析 setsid 选项（{arg}）"));
                        }
                        for ch in short.chars() {
                            if !matches!(ch, 'c' | 'f' | 'w') {
                                return Err(format!("无法安全解析 setsid 选项（{arg}）"));
                            }
                        }
                        rest.remove(0);
                    } else {
                        break;
                    }
                }
                if rest.is_empty() {
                    return Ok(words);
                }
                self.strip_wrappers(rest, depth + 1)
            }
            Some("busybox") => {
                let mut rest = words[1..].to_vec();
                if matches!(rest.first().map(String::as_str), Some("--")) {
                    rest.remove(0);
                }
                let Some(applet) = rest.first().map(String::as_str) else {
                    return Ok(words);
                };
                if matches!(
                    applet,
                    "--help" | "--list" | "--list-full" | "--list-modules"
                ) {
                    return Ok(words);
                }
                if applet.starts_with('-') {
                    return Err(format!("无法安全解析 busybox 选项（{applet}）"));
                }
                self.strip_wrappers(rest, depth + 1)
            }
            _ => Ok(words),
        }
    }
}
