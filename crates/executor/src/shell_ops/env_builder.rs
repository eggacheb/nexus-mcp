//! Shell 环境变量、登录 PATH 探测、PowerShell 包装与退出信号格式化。

use std::ffi::{OsStr, OsString};
#[cfg(unix)]
use std::io::Read;
use std::path::Path;
use std::process::Command;
#[cfg(unix)]
use std::process::Stdio;
#[cfg(unix)]
use std::thread;
#[cfg(unix)]
use std::time::{Duration, Instant};

use crate::output_store;

/// 跳过 PowerShell 脚本前导空白与注释（`#` 单行注释与 `<# ... #>` 块注释）。
fn skip_pwsh_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    let len = bytes.len();
    loop {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < len && bytes[i] == b'#' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < len && bytes[i] == b'<' && bytes[i + 1] == b'#' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'#' && bytes[i + 1] == b'>') {
                i += 1;
            }
            i = if i + 1 < len { i + 2 } else { len };
            continue;
        }
        break;
    }
    i
}

/// 跳过成对定界符（`(...)` 或 `[...]`），正确处理单/双引号与反引号转义。
fn skip_pwsh_delimited(bytes: &[u8], start: usize, open: u8, close: u8) -> Option<usize> {
    if bytes.get(start) != Some(&open) {
        return None;
    }
    let len = bytes.len();
    let mut i = start + 1;
    let mut depth = 1usize;
    while i < len && depth > 0 {
        match bytes[i] {
            b'\'' => {
                i += 1;
                while i < len {
                    if bytes[i] == b'\'' {
                        if i + 1 < len && bytes[i + 1] == b'\'' {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'"' => {
                i += 1;
                while i < len {
                    if bytes[i] == b'`' && i + 1 < len {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'"' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b if b == open => {
                depth += 1;
                i += 1;
            }
            b if b == close => {
                depth -= 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    (depth == 0).then_some(i)
}

/// 匹配不区分大小写的 PowerShell 关键字（后面不能紧跟字母/数字/`_`/`-`）。
fn match_pwsh_keyword(bytes: &[u8], i: usize, keyword: &str) -> Option<usize> {
    let end = i + keyword.len();
    if end > bytes.len() || !bytes[i..end].eq_ignore_ascii_case(keyword.as_bytes()) {
        return None;
    }
    if let Some(&next) = bytes.get(end)
        && (next.is_ascii_alphanumeric() || next == b'_' || next == b'-')
    {
        return None;
    }
    Some(end)
}

/// 检测 PowerShell 脚本是否包含顶层命名块（`begin`/`process`/`end`/`clean`/`dynamicparam` 后接 `{`）。
/// 拼接前跳过前导注释（`#` / `<# ... #>`）与 `using`/`[...]`/`param(...)` 声明。
pub(crate) fn has_pwsh_named_block(script: &str) -> bool {
    let bytes = script.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    loop {
        i = skip_pwsh_ws_and_comments(bytes, i);
        if i >= len {
            return false;
        }
        if let Some(after_using) = match_pwsh_keyword(bytes, i, "using") {
            let mut j = after_using;
            while j < len && bytes[j] != b'\n' && bytes[j] != b';' {
                j += 1;
            }
            if j < len {
                j += 1;
            }
            i = j;
            continue;
        }
        if bytes[i] == b'[' {
            let Some(after_attr) = skip_pwsh_delimited(bytes, i, b'[', b']') else {
                return false;
            };
            i = after_attr;
            continue;
        }
        if let Some(after_param) = match_pwsh_keyword(bytes, i, "param") {
            let paren_pos = skip_pwsh_ws_and_comments(bytes, after_param);
            if let Some(after_paren) = skip_pwsh_delimited(bytes, paren_pos, b'(', b')') {
                i = skip_pwsh_ws_and_comments(bytes, after_paren);
                if i < len && bytes[i] == b';' {
                    i += 1;
                }
                continue;
            }
        }
        break;
    }

    for kw in ["begin", "process", "end", "clean", "dynamicparam"] {
        if let Some(after_kw) = match_pwsh_keyword(bytes, i, kw) {
            let brace_pos = skip_pwsh_ws_and_comments(bytes, after_kw);
            if bytes.get(brace_pos) == Some(&b'{') {
                return true;
            }
        }
    }
    false
}

/// 包装 `pwsh -Command` 脚本：强制 UTF-8 输出并在尾部透传原生命令的非零退出码；
/// 若脚本包含顶层命名块则原样透传，避免破坏 PowerShell 语法。
pub(crate) fn wrap_pwsh_command(command_line: &str) -> String {
    if has_pwsh_named_block(command_line) {
        return command_line.to_string();
    }
    format!(
        "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8\n{command_line}\nif ($?) {{ exit 0 }}; if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}; exit 1"
    )
}

/// Unix/macOS 补齐保底 PATH：合并登录 Shell 探测结果（若有）、当前 PATH 与 Homebrew/用户常见工具目录，去重保序。
#[cfg(any(unix, test))]
pub(crate) fn augment_unix_path(
    base_path: Option<&str>,
    home: Option<&str>,
    login_shell_path: Option<&str>,
) -> String {
    let mut entries: Vec<String> = Vec::new();
    let mut push_unique = |segment: &str| {
        let trimmed = segment.trim();
        if !trimmed.is_empty() && !entries.iter().any(|item| item == trimmed) {
            entries.push(trimmed.to_string());
        }
    };
    if let Some(probed) = login_shell_path {
        for seg in probed.split(':') {
            push_unique(seg);
        }
    }
    if let Some(base) = base_path {
        for seg in base.split(':') {
            push_unique(seg);
        }
    }
    push_unique("/opt/homebrew/bin");
    push_unique("/usr/local/bin");
    if let Some(home_dir) = home.map(str::trim).filter(|h| !h.is_empty()) {
        let trimmed_home = home_dir.trim_end_matches('/');
        push_unique(&format!("{trimmed_home}/.cargo/bin"));
        push_unique(&format!("{trimmed_home}/.local/bin"));
    }
    entries.join(":")
}

/// 判断 Unix/macOS 宿主 locale 是否已包含 UTF-8；未设 UTF-8 时兜底 `en_US.UTF-8`（绝不使用 macOS 不存在的 `C.UTF-8`）。
pub(crate) fn unix_utf8_lang_fallback(
    lang: Option<&str>,
    lc_ctype: Option<&str>,
    lc_all: Option<&str>,
) -> Option<&'static str> {
    let has_utf8 = [lc_all, lc_ctype, lang].into_iter().flatten().any(|val| {
        let lower = val.to_ascii_lowercase();
        lower.contains("utf-8") || lower.contains("utf8")
    });
    if has_utf8 {
        None
    } else {
        Some("en_US.UTF-8")
    }
}

/// Unix/macOS 启动期短超时（1.5s）探测一次登录 Shell 的 PATH（跳过 fish/nu），超时或失败安全回退到保底 PATH。
#[cfg(unix)]
fn resolved_unix_path() -> &'static str {
    use std::sync::OnceLock;

    static CACHED_PATH: OnceLock<String> = OnceLock::new();
    CACHED_PATH.get_or_init(|| {
        let base_path = std::env::var("PATH").ok();
        let home = std::env::var("HOME").ok();
        let probed = probe_login_shell_path();
        augment_unix_path(base_path.as_deref(), home.as_deref(), probed.as_deref())
    })
}

#[cfg(unix)]
fn probe_login_shell_path() -> Option<String> {
    const PROBE_TIMEOUT_MS: u64 = 1_500;
    let candidate = std::env::var("SHELL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| {
            let base = Path::new(s)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            matches!(base, "zsh" | "bash") && Path::new(s).exists()
        })
        .or_else(|| {
            ["/bin/zsh", "/bin/bash"]
                .into_iter()
                .find(|p| Path::new(p).exists())
                .map(String::from)
        })?;

    let mut probe_cmd = Command::new(&candidate);
    probe_cmd
        .args([
            "-lc",
            "printf '__NEXUS_PATH_START__%s__NEXUS_PATH_END__' \"$PATH\"",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    strip_nexus_env_vars_from_keys(&mut probe_cmd, std::env::vars_os().map(|(k, _)| k));
    let mut child = probe_cmd.spawn().ok()?;

    let reader = child.stdout.take().map(|mut stdout| {
        thread::spawn(move || {
            let mut buf = String::new();
            let _ = stdout.read_to_string(&mut buf);
            buf
        })
    });

    let deadline = Instant::now() + Duration::from_millis(PROBE_TIMEOUT_MS);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let out = reader.and_then(|h| h.join().ok()).unwrap_or_default();
                return extract_probed_path(&out);
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
}

/// 从登录 shell 输出中提取哨兵标记之间的 PATH，避免 ~/.zprofile 等打印欢迎语污染 PATH。
#[cfg(any(unix, test))]
pub(crate) fn extract_probed_path(raw: &str) -> Option<String> {
    const START: &str = "__NEXUS_PATH_START__";
    const END: &str = "__NEXUS_PATH_END__";
    let start = raw.find(START)? + START.len();
    let rest = &raw[start..];
    let end = rest.find(END)?;
    let trimmed = rest[..end].trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn is_allowed_shell_basename(kind: &str, base: &str) -> Result<bool, String> {
    let normalized = if cfg!(windows) {
        let lower = base.to_ascii_lowercase();
        lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
    } else {
        base.to_string()
    };
    let allowed = match kind {
        "git-bash" | "bash" => matches!(normalized.as_str(), "bash" | "git-bash" | "sh"),
        "zsh" => matches!(normalized.as_str(), "zsh"),
        "pwsh" => matches!(normalized.as_str(), "pwsh" | "powershell"),
        "cmd" => matches!(normalized.as_str(), "cmd"),
        other => return Err(format!("不支持的 shell kind: {other}")),
    };
    Ok(allowed)
}

/// 校验 `program` 的可执行文件名（及磁盘存在时的 canonical 目标名）是否匹配 `kind` 对应的 Shell 白名单，防止通过恶意 `shell.program` 或符号链接执行任意程序。
fn validate_shell_program<'a>(kind: &str, program: &'a str) -> Result<&'a str, String> {
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return Err("shell program 不能为空".into());
    }
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or("");
    if !is_allowed_shell_basename(kind, base)? {
        return Err(format!(
            "shell program 不在 {kind} 允许列表内，拒绝执行: {program}"
        ));
    }
    if (trimmed.contains('/') || trimmed.contains('\\')) && Path::new(trimmed).exists() {
        let canon = std::fs::canonicalize(trimmed)
            .map_err(|err| format!("无法解析 shell program 真实路径 ({trimmed}): {err}"))?;
        let canon_base = canon.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !is_allowed_shell_basename(kind, canon_base)? {
            return Err(format!(
                "shell program 真实目标不在 {kind} 允许列表内，拒绝执行: {program}"
            ));
        }
    }
    Ok(trimmed)
}

/// 允许透传给 shell 子进程的 `NEXUS_*` 环境变量显式安全白名单。
const SAFE_NEXUS_ENV_ALLOWLIST: &[&str] = &[IN_EXECUTOR_ENV];

/// 无论父进程是否设置，均显式登记移除的敏感 `NEXUS_*` 内部环境变量键名。
const ALWAYS_STRIPPED_NEXUS_ENV_KEYS: &[&str] = &[
    output_store::OUTPUT_DIR_ENV,
    "NEXUS_MCP_TOKEN",
    "NEXUS_REMOTE_ADMIN_TOKEN",
    "NEXUS_ADMIN_PASSWORD",
    "NEXUS_ADMIN_PASSWORD_HASH",
    "NEXUS_NODE_TOKEN",
    "NEXUS_PANEL_TOKEN",
];

/// 判断环境变量键名是否以 `NEXUS_` 开头（ASCII 不区分大小写，兼容 Windows 环境变量大小写不敏感）。
fn is_nexus_prefixed_env_key(key: &OsStr) -> bool {
    let lossy = key.to_string_lossy();
    lossy.len() >= 6 && lossy.as_bytes()[..6].eq_ignore_ascii_case(b"NEXUS_")
}

/// 判断环境变量键名是否在显式安全白名单内（Windows 不区分大小写，Unix 精确区分大小写）。
fn is_safe_nexus_env_key(key: &OsStr) -> bool {
    let lossy = key.to_string_lossy();
    SAFE_NEXUS_ENV_ALLOWLIST.iter().any(|allowed| {
        if cfg!(windows) {
            lossy.eq_ignore_ascii_case(allowed)
        } else {
            lossy == *allowed
        }
    })
}

/// 剥离所有未在安全白名单内的 `NEXUS_*` 环境变量（先显式移除已知敏感键以保留规范大小写，再遍历继承键全量清理）。
fn strip_nexus_env_vars_from_keys<I>(command: &mut Command, inherited_keys: I)
where
    I: IntoIterator<Item = OsString>,
{
    for &key in ALWAYS_STRIPPED_NEXUS_ENV_KEYS {
        command.env_remove(key);
    }
    for key in inherited_keys {
        if is_nexus_prefixed_env_key(&key) && !is_safe_nexus_env_key(&key) {
            command.env_remove(key);
        }
    }
}

/// bash 与 job_start 共用：校验 command/shell kind 并组装 Command（cwd 已由 resolve_work_dir 验根并还原为真实目录）。
pub(crate) fn build_shell_command(
    kind: &str,
    program: &str,
    command_line: &str,
    cwd: &Path,
) -> Result<Command, String> {
    build_shell_command_with_env_keys(
        kind,
        program,
        command_line,
        cwd,
        std::env::vars_os().map(|(k, _)| k),
    )
}

fn build_shell_command_with_env_keys<I>(
    kind: &str,
    program: &str,
    command_line: &str,
    cwd: &Path,
    inherited_keys: I,
) -> Result<Command, String>
where
    I: IntoIterator<Item = OsString>,
{
    if command_line.trim().is_empty() {
        return Err("command 不能为空".into());
    }
    let trimmed_program = validate_shell_program(kind, program)?;
    let mut command = Command::new(trimmed_program);
    match kind {
        "git-bash" => {
            command.arg("-c").arg(command_line);
            command
                .env("LANG", "zh_CN.UTF-8")
                .env("LC_ALL", "C.UTF-8");
        }
        "zsh" | "bash" => {
            command.arg("-c").arg(command_line);
            let lang = std::env::var("LANG").ok();
            let lc_ctype = std::env::var("LC_CTYPE").ok();
            let lc_all = std::env::var("LC_ALL").ok();
            if let Some(fallback) =
                unix_utf8_lang_fallback(lang.as_deref(), lc_ctype.as_deref(), lc_all.as_deref())
            {
                command.env("LANG", fallback);
            }
            #[cfg(unix)]
            {
                command.env("PATH", resolved_unix_path());
            }
        }
        "pwsh" => {
            command
                .arg("-NoProfile")
                .arg("-NonInteractive")
                .arg("-Command")
                .arg(wrap_pwsh_command(command_line));
        }
        other => return Err(format!("不支持的 shell kind: {other}")),
    }
    strip_nexus_env_vars_from_keys(&mut command, inherited_keys);
    command
        .env("NO_COLOR", "1")
        .env("PAGER", "cat")
        .env("GIT_PAGER", "cat")
        .env("GH_PAGER", "cat")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("TERM", "dumb")
        .env("COLORTERM", "")
        .env(IN_EXECUTOR_ENV, "1");
    command.current_dir(cwd);
    Ok(command)
}

/// 标记当前 shell 子进程由 nexus-executor 派生（供热切换脚本识别 Windows Job Object 边界）。
pub const IN_EXECUTOR_ENV: &str = "NEXUS_IN_EXECUTOR";

/// 将 Unix 信号编号格式化为 `128 + sig (SIGNAME)` 形态，便于模型直接判断 OOM/SIGKILL/SIGTERM 等异常退出。
#[cfg(any(unix, test))]
pub(crate) fn format_signal_reason(sig: i32) -> String {
    let name = match sig {
        1 => Some("SIGHUP"),
        2 => Some("SIGINT"),
        3 => Some("SIGQUIT"),
        4 => Some("SIGILL"),
        6 => Some("SIGABRT"),
        8 => Some("SIGFPE"),
        9 => Some("SIGKILL"),
        11 => Some("SIGSEGV"),
        13 => Some("SIGPIPE"),
        14 => Some("SIGALRM"),
        15 => Some("SIGTERM"),
        _ => None,
    };
    let code = 128i32.saturating_add(sig);
    match name {
        Some(name) => format!("{code} ({name})"),
        None => format!("{code} (SIG{sig})"),
    }
}

/// 当子进程无正常退出码（被信号终止）时生成终止原因；Unix 平台透出 `128 + sig (SIGNAME)`。
pub(crate) fn format_exit_termination(status: &std::process::ExitStatus) -> Option<String> {
    if status.code().is_some() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return Some(format_signal_reason(sig));
        }
    }
    Some("terminated".to_string())
}

#[cfg(test)]
mod tests {
    use super::{
        ALWAYS_STRIPPED_NEXUS_ENV_KEYS, IN_EXECUTOR_ENV, build_shell_command,
        build_shell_command_with_env_keys,
    };
    use crate::output_store;
    use std::ffi::{OsStr, OsString};

    #[test]
    fn build_shell_command_marks_in_executor_and_strips_output_dir() {
        let cwd = std::env::temp_dir();
        let cmd = build_shell_command("bash", "bash", "echo hi", &cwd).expect("build cmd");
        let envs: Vec<(&OsStr, Option<&OsStr>)> = cmd.get_envs().collect();
        assert!(
            envs.iter()
                .any(|(k, v)| *k == OsStr::new(IN_EXECUTOR_ENV) && *v == Some(OsStr::new("1"))),
            "应注入 {IN_EXECUTOR_ENV}=1 哨兵"
        );
        assert!(
            envs.iter()
                .any(|(k, v)| *k == OsStr::new(output_store::OUTPUT_DIR_ENV) && v.is_none()),
            "应继续剔除内部输出目录变量"
        );
    }

    #[test]
    fn build_shell_command_strips_all_sensitive_nexus_env_vars_case_insensitively() {
        let cwd = std::env::temp_dir();
        let inherited = [
            "NEXUS_MCP_TOKEN",
            "nexus_remote_admin_token",
            "Nexus_Admin_Password",
            "NEXUS_ADMIN_PASSWORD_HASH",
            "NEXUS_NODE_TOKEN",
            "nexus_panel_token",
            "NEXUS_OUTPUT_DIR",
            "NEXUS_CUSTOM_SECRET",
            "nexus_future_internal_flag",
            IN_EXECUTOR_ENV,
            "PATH",
            "HOME",
            "MY_NEXUS_APP_ENV",
        ]
        .into_iter()
        .map(OsString::from);

        let cmd = build_shell_command_with_env_keys("bash", "bash", "echo hi", &cwd, inherited)
            .expect("build cmd");
        let envs: Vec<(&OsStr, Option<&OsStr>)> = cmd.get_envs().collect();

        for must_strip in ALWAYS_STRIPPED_NEXUS_ENV_KEYS.iter().copied().chain([
            "NEXUS_CUSTOM_SECRET",
            "nexus_future_internal_flag",
        ]) {
            assert!(
                envs.iter()
                    .any(|(k, v)| k.to_string_lossy().eq_ignore_ascii_case(must_strip) && v.is_none()),
                "敏感内部环境变量 {must_strip} 必须被剥离"
            );
        }

        assert!(
            envs.iter()
                .any(|(k, v)| *k == OsStr::new(IN_EXECUTOR_ENV) && *v == Some(OsStr::new("1"))),
            "白名单哨兵 {IN_EXECUTOR_ENV} 必须保留并设为 1"
        );

        for keep in ["HOME", "MY_NEXUS_APP_ENV"] {
            assert!(
                !envs
                    .iter()
                    .any(|(k, v)| k.to_string_lossy().eq_ignore_ascii_case(keep) && v.is_none()),
                "非 NEXUS_ 前缀环境变量 {keep} 不应被误移除"
            );
        }
    }
}
