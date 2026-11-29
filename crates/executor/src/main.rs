//! nexus-mcp 执行器：唯一的命令执行层。
//!
//! 协议：stdin 收单行 JSON 请求，stdout 回单行 JSON 响应，一行一个请求。
//! 请求带自增 id（由协议层 TS 侧分配），响应原样带回 id。

mod command_policy;
mod edit_match;
mod file_lock;
mod glob_search;
mod grep_search;
mod head_tail_buffer;
mod jobs;
mod output_store;
mod ripgrep;
mod sandbox;
mod string;
mod suggest;
#[cfg(unix)]
mod unix_job;
#[cfg(windows)]
mod win_job;

use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, Read, Write, stdin, stdout};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

#[cfg(test)]
use head_tail_buffer::{HeadTailBuffer, format_output_omission_marker};
use output_store::OutputSink;
use sandbox::{
    ReadTarget, list_sandbox_dir_entries, open_read_target, open_within_sandbox, resolve_work_dir,
    resolve_write_target,
};
#[cfg(test)]
use string::{aligned_tail, truncated_prefix};
use string::take_chars_and_bytes;

use edit_match::{
    CRLF, Match, find_occurrences, match_view, miss_hint, region_replacement,
};

const MAX_TIMEOUT_MS: u64 = 600_000;
const POLL_INTERVAL_MS: u64 = 10;
/// bash 主进程退出后等待 stdout/stderr 读取线程排空的共享宽限期（防孙进程继承管道句柄卡死）
const BASH_READER_GRACE_MS: u64 = 1_000;
/// 协议层关闭 stdin 或父进程退出时由读线程置位，让阻塞中的同步 bash 立即感知并树杀收尾
static STDIN_CLOSED: AtomicBool = AtomicBool::new(false);
/// read 单次返回行数上限，与工具 schema 的 limit 上限一致（防御性重复）
const MAX_READ_LINES: u64 = 2_000;
/// read 目录模式未传 limit 时的默认返回项数
const DEFAULT_READ_DIR_LIMIT: u64 = 200;
/// read 正 offset 超出文件末尾时自动回退读取的末尾最大行数
const BEYOND_EOF_FALLBACK_LINES: u64 = 100;
/// read 单行自身超过 max_output_bytes 时位于首行的字符摘录上限
const SINGLE_LINE_EXCERPT_CHARS: usize = 2_000;
/// read 的 max_output_bytes 缺省值，与配置 maxOutputBytes 的默认值一致
const DEFAULT_READ_MAX_OUTPUT_BYTES: u64 = 64 * 1024;

#[derive(Deserialize)]
pub struct ShellSpec {
    pub kind: String,
    pub program: String,
}

/// bash 请求体。op 分发在 handle_request 里完成，这里只管 bash 自己的字段。
/// policy 是命令闸门配置（config.json 的 commandPolicy），缺省时仅内置危险表生效。
#[derive(Deserialize)]
struct BashRequest {
    id: u64,
    command: String,
    root: String,
    #[serde(default)]
    cwd: String,
    timeout_ms: u64,
    max_output_bytes: usize,
    shell: ShellSpec,
    #[serde(default)]
    policy: Option<command_policy::CommandPolicySpec>,
    #[serde(default)]
    kill_on_timeout: bool,
}

/// read 请求体。path 由协议层解析成根目录内的绝对路径，root 是沙箱根；
/// 执行器仍做权威校验（词法 + 真实路径两道），不信任协议层的解析结果。
#[derive(Deserialize)]
struct ReadRequest {
    id: u64,
    path: String,
    root: String,
    offset: Option<i64>,
    limit: Option<u64>,
    #[serde(default = "default_read_max_output_bytes")]
    max_output_bytes: u64,
}

fn default_read_max_output_bytes() -> u64 {
    DEFAULT_READ_MAX_OUTPUT_BYTES
}

/// write 请求体。整文件覆盖写，内容按原样字节落盘（保留传入的换行风格）。
#[derive(Deserialize)]
struct WriteRequest {
    id: u64,
    path: String,
    root: String,
    content: String,
}

/// edit 请求体。old_string → new_string 精确替换；匹配与行尾保真算法见 edit_match。
#[derive(Deserialize)]
struct EditRequest {
    id: u64,
    path: String,
    root: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

fn error_response(id: Option<u64>, message: impl Into<String>) -> Value {
    json!({ "id": id, "ok": false, "error": message.into() })
}

/// 处理一行请求，返回要写回的响应。独立成纯函数方便测试。
/// 先宽松解析拿 id/op：ping 是状态握手，不需要完整字段；
/// 各 op 再做严格反序列化，字段缺失在响应里给出可读错误。
fn handle_request(line: &str) -> Value {
    let parsed: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(err) => return error_response(None, format!("请求解析失败: {err}")),
    };
    let id = parsed.get("id").and_then(Value::as_u64);
    match parsed.get("op").and_then(Value::as_str) {
        Some("ping") => json!({ "id": id, "ok": true, "pong": true }),
        Some("bash") => match serde_json::from_value::<BashRequest>(parsed) {
            Ok(request) => run_bash(&request),
            Err(err) => error_response(id, format!("bash 请求字段有误: {err}")),
        },
        Some("read") => match serde_json::from_value::<ReadRequest>(parsed) {
            Ok(request) => run_read(&request),
            Err(err) => error_response(id, format!("read 请求字段有误: {err}")),
        },
        Some("write") => match serde_json::from_value::<WriteRequest>(parsed) {
            Ok(request) => run_write(&request),
            Err(err) => error_response(id, format!("write 请求字段有误: {err}")),
        },
        Some("edit") => match serde_json::from_value::<EditRequest>(parsed) {
            Ok(request) => run_edit(&request),
            Err(err) => error_response(id, format!("edit 请求字段有误: {err}")),
        },
        Some("glob") => match serde_json::from_value::<glob_search::GlobRequest>(parsed) {
            Ok(request) => glob_search::run_glob(&request),
            Err(err) => error_response(id, format!("glob 请求字段有误: {err}")),
        },
        Some("grep") => match serde_json::from_value::<grep_search::GrepRequest>(parsed) {
            Ok(request) => grep_search::run_grep(&request),
            Err(err) => error_response(id, format!("grep 请求字段有误: {err}")),
        },
        Some("job_start") => match serde_json::from_value::<jobs::JobStartRequest>(parsed) {
            Ok(request) => jobs::registry()
                .lock()
                .expect("任务注册表锁不应中毒")
                .start(&request),
            Err(err) => error_response(id, format!("job_start 请求字段有误: {err}")),
        },
        Some("job_output") => match serde_json::from_value::<jobs::JobOutputRequest>(parsed) {
            Ok(request) => jobs::handle_output(&request),
            Err(err) => error_response(id, format!("job_output 请求字段有误: {err}")),
        },
        Some("job_kill") => match serde_json::from_value::<jobs::JobKillRequest>(parsed) {
            Ok(request) => jobs::registry()
                .lock()
                .expect("任务注册表锁不应中毒")
                .kill(&request),
            Err(err) => error_response(id, format!("job_kill 请求字段有误: {err}")),
        },
        _ => error_response(id, "未知 op 或缺少 op"),
    }
}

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
fn has_pwsh_named_block(script: &str) -> bool {
    let bytes = script.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    loop {
        i = skip_pwsh_ws_and_comments(bytes, i);
        if i >= len {
            return false;
        }
        // 前导 `using namespace/module/assembly ...`（以换行或 `;` 结束）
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
        // 前导特性 `[CmdletBinding()]` 等
        if bytes[i] == b'[' {
            let Some(after_attr) = skip_pwsh_delimited(bytes, i, b'[', b']') else {
                return false;
            };
            i = after_attr;
            continue;
        }
        // 前导 `param(...)`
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
fn wrap_pwsh_command(command_line: &str) -> String {
    if has_pwsh_named_block(command_line) {
        return command_line.to_string();
    }
    format!(
        "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8\n{command_line}\nif ($?) {{ exit 0 }}; if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}; exit 1"
    )
}

/// Unix/macOS 补齐保底 PATH：合并登录 Shell 探测结果（若有）、当前 PATH 与 Homebrew/用户常见工具目录，去重保序。
#[cfg_attr(not(unix), allow(dead_code))]
fn augment_unix_path(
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
fn unix_utf8_lang_fallback(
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

    let mut child = Command::new(&candidate)
        .args([
            "-lc",
            "printf '__NEXUS_PATH_START__%s__NEXUS_PATH_END__' \"$PATH\"",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    // 并发排空 stdout，避免 ~/.zprofile 输出超过管道缓冲导致子进程写阻塞到超时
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

/// bash 与 job_start 共用：校验 command/shell kind 并组装 Command（cwd 已由 resolve_work_dir 验根并还原为真实目录）。
fn build_shell_command(
    kind: &str,
    program: &str,
    command_line: &str,
    cwd: &Path,
) -> Result<Command, String> {
    if command_line.trim().is_empty() {
        return Err("command 不能为空".into());
    }
    let mut command = Command::new(program);
    match kind {
        // Git Bash（Windows）：非登录模式，避免 profile 脚本改掉环境变量；不硬编码 MSYS_NO_PATHCONV，
        // 使跨盘符 npm/npx/pnpm 开箱即用
        "git-bash" => {
            command.arg("-c").arg(command_line);
            command
                .env("LANG", "zh_CN.UTF-8")
                .env("LC_ALL", "C.UTF-8");
        }
        // macOS / Unix POSIX Shell：使用 -c 避免 /usr/libexec/path_helper 重排用户 PATH；
        // 严禁注入 macOS 不存在的 LC_ALL=C.UTF-8，仅在宿主无 UTF-8 locale 时兜底 LANG=en_US.UTF-8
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
        // PowerShell 7：强制控制台输出编码为 UTF-8 并透传原生退出码（含顶层命名块时原样透传）
        "pwsh" => {
            command
                .arg("-NoProfile")
                .arg("-NonInteractive")
                .arg("-Command")
                .arg(wrap_pwsh_command(command_line));
        }
        other => return Err(format!("不支持的 shell kind: {other}")),
    }
    // 面向模型消费的非 TTY 管道默认关闭 ANSI 彩色转义与交互分页器，减少噪声与假死；
    // 同时剥离执行器内部环境变量，避免泄漏进子命令（如嵌套测试）
    command
        .env("NO_COLOR", "1")
        .env("PAGER", "cat")
        .env("GIT_PAGER", "cat")
        .env("GH_PAGER", "cat")
        .env("TERM", "dumb")
        .env("COLORTERM", "")
        .env_remove(output_store::OUTPUT_DIR_ENV);
    command.current_dir(cwd);
    Ok(command)
}

fn run_bash(request: &BashRequest) -> Value {
    let max_bytes = request.max_output_bytes.max(1);
    let timeout_ms = request.timeout_ms.clamp(1, MAX_TIMEOUT_MS);

    // 命令闸门：内置危险表 + 白/黑名单，拒绝发生在 spawn 之前
    if let Some(response) = command_policy::gate(
        request.policy.as_ref(),
        &request.command,
        &request.shell.kind,
        Some(request.id),
    ) {
        return response;
    }

    let work_dir = match resolve_work_dir(&request.root, &request.cwd, Some(request.id)) {
        Ok(dir) => dir,
        Err(response) => return response,
    };

    let mut command = match build_shell_command(
        &request.shell.kind,
        &request.shell.program,
        &request.command,
        &work_dir,
    ) {
        Ok(command) => command,
        Err(message) => return error_response(Some(request.id), message),
    };

    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, job_guard) = match jobs::spawn_job_child(command) {
        Ok(pair) => pair,
        Err(err) => {
            return error_response(Some(request.id), format!("启动 {} 失败: {err}", request.shell.program));
        }
    };

    let started_at = Instant::now();
    let stdout_stream = child.stdout.take().expect("stdout 已声明为 piped");
    let stderr_stream = child.stderr.take().expect("stderr 已声明为 piped");
    let sink = Arc::new(Mutex::new(OutputSink::new(
        max_bytes,
        output_store::configured_output_dir().as_deref(),
    )));
    let (stdout_tx, stdout_rx) = mpsc::channel();
    let (stderr_tx, stderr_rx) = mpsc::channel();
    drain_stream(stdout_stream, Arc::clone(&sink), Some(stdout_tx));
    drain_stream(stderr_stream, Arc::clone(&sink), Some(stderr_tx));

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut timed_out = false;
    let mut terminated_reason: Option<&'static str> = None;
    let mut active_child = Some((child, job_guard));
    let mut reader_done = Some(vec![stdout_rx, stderr_rx]);

    loop {
        let wait_result = active_child
            .as_mut()
            .expect("active_child checked Some")
            .0
            .try_wait();
        match wait_result {
            Ok(Some(_)) => break,
            Ok(None) => {
                if STDIN_CLOSED.load(Ordering::Acquire) {
                    terminated_reason = Some("executor_restarted");
                    if let Some((ref mut c, ref g)) = active_child {
                        terminate_bash_child(c, g);
                    }
                    break;
                }
                if Instant::now() >= deadline {
                    if !request.kill_on_timeout {
                        let (c, g) = active_child.take().expect("active_child checked Some");
                        let done = reader_done.take().expect("reader_done checked Some");
                        match jobs::registry()
                            .lock()
                            .expect("任务注册表锁不应中毒")
                            .promote_running_bash(started_at, Arc::clone(&sink), c, done, g)
                        {
                            Ok(job_id) => {
                                let preview = sink
                                    .lock()
                                    .expect("输出缓冲锁不应中毒")
                                    .render_preview();
                                let elapsed_ms = started_at.elapsed().as_millis() as u64;
                                return json!({
                                    "id": request.id,
                                    "ok": true,
                                    "promoted_to_job": true,
                                    "job_id": job_id,
                                    "status": "running",
                                    "exit_code": Value::Null,
                                    "elapsed_ms": elapsed_ms,
                                    "output": preview,
                                });
                            }
                            Err((mut c, g)) => {
                                timed_out = true;
                                terminated_reason = Some("timeout_job_limit");
                                terminate_bash_child(&mut c, &g);
                                active_child = Some((c, g));
                                break;
                            }
                        }
                    }
                    timed_out = true;
                    terminated_reason = Some("timeout");
                    if let Some((ref mut c, ref g)) = active_child {
                        terminate_bash_child(c, g);
                    }
                    break;
                }
                thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
            }
            Err(err) => return error_response(Some(request.id), format!("等待子进程失败: {err}")),
        }
    }
    let (mut child, _job_guard) = active_child.expect("active_child must be Some on exit");
    let status = match child.wait() {
        Ok(status) => status,
        Err(err) => return error_response(Some(request.id), format!("回收子进程失败: {err}")),
    };
    if !STDIN_CLOSED.load(Ordering::Acquire)
        && let Some(done) = reader_done.take()
    {
        wait_readers_with_grace(done, BASH_READER_GRACE_MS);
    }

    let elapsed_ms = started_at.elapsed().as_millis() as u64;
    let aborted = timed_out || terminated_reason.is_some();
    let (output, should_archive, total_bytes, spill_capped) = {
        let mut guard = sink.lock().expect("输出缓冲锁不应中毒");
        let preview = guard.render_preview();
        let archive = !aborted && guard.is_preview_truncated() && guard.has_spill_file();
        let total = guard.total_observed_bytes();
        let capped = guard.cap_reached();
        if !archive {
            guard.remove_spill_file();
        }
        (preview, archive, total, capped)
    };
    if let Some(reason) = terminated_reason {
        json!({
            "id": request.id,
            "ok": true,
            "timed_out": timed_out,
            "terminated_reason": reason,
            "exit_code": Value::Null,
            "elapsed_ms": elapsed_ms,
            "output": output,
        })
    } else if should_archive {
        let exit_code = status.code();
        let exit_reason = if exit_code.is_none() {
            Some("terminated")
        } else {
            None
        };
        let job_id = jobs::registry()
            .lock()
            .expect("任务注册表锁不应中毒")
            .register_readonly_archive(sink, exit_code, exit_reason, elapsed_ms);
        json!({
            "id": request.id,
            "ok": true,
            "exit_code": exit_code,
            "terminated_reason": exit_reason,
            "elapsed_ms": elapsed_ms,
            "output": output,
            "job_id": job_id,
            "total_bytes": total_bytes,
            "spill_capped": spill_capped,
        })
    } else {
        let exit_code = status.code();
        let exit_reason = if exit_code.is_none() {
            Some("terminated")
        } else {
            None
        };
        json!({
            "id": request.id,
            "ok": true,
            "exit_code": exit_code,
            "terminated_reason": exit_reason,
            "elapsed_ms": elapsed_ms,
            "output": output,
        })
    }
}

fn terminate_bash_child(child: &mut Child, job_guard: &jobs::JobGuard) {
    #[cfg(windows)]
    let terminated = job_guard.as_ref().is_some_and(|job| job.terminate());
    #[cfg(unix)]
    let terminated = job_guard.as_ref().is_some_and(|pg| pg.terminate());
    #[cfg(not(any(windows, unix)))]
    let terminated = {
        let _ = job_guard;
        false
    };
    if !terminated {
        kill_process_tree(child);
    }
}

/// glob/grep 单次返回条目上限的默认值。
fn default_max_results() -> u64 {
    100
}

/// read 与 edit 共用的 UTF-8 文本读取：先拦 NUL 二进制，再做 UTF-8 解码并识别单个前导 UTF-8 BOM。
struct Utf8FileText {
    raw: String,
    had_bom: bool,
}

impl Utf8FileText {
    fn text(&self) -> &str {
        if self.had_bom {
            &self.raw['\u{FEFF}'.len_utf8()..]
        } else {
            &self.raw
        }
    }
}

fn read_utf8_text_file(
    canonical: &Path,
    display_path: &str,
    tool_name: &str,
    id: Option<u64>,
) -> Result<Utf8FileText, Value> {
    let bytes = match fs::read(canonical) {
        Ok(b) => b,
        Err(err) => return Err(error_response(id, format!("读取文件失败: {display_path} ({err})"))),
    };
    if bytes.contains(&0) {
        return Err(error_response(
            id,
            format!("文件包含 NUL 字节，疑似二进制文件，{tool_name} 只支持 UTF-8 文本: {display_path}"),
        ));
    }
    let raw = match String::from_utf8(bytes) {
        Ok(t) => t,
        Err(_) => {
            return Err(error_response(
                id,
                format!("文件不是有效的 UTF-8 文本，{tool_name} 只支持 UTF-8 编码: {display_path}"),
            ));
        }
    };
    let had_bom = raw.starts_with('\u{FEFF}');
    Ok(Utf8FileText { raw, had_bom })
}

fn run_read(request: &ReadRequest) -> Value {
    let id = Some(request.id);
    match open_read_target(&request.root, &request.path, id) {
        Ok(ReadTarget::File(canonical)) => run_read_file(request, &canonical),
        Ok(ReadTarget::Dir {
            root_canonical,
            dir_canonical,
        }) => run_read_dir(request, &root_canonical, &dir_canonical),
        Err(response) => response,
    }
}

fn run_read_dir(request: &ReadRequest, root_canonical: &Path, dir_canonical: &Path) -> Value {
    let id = Some(request.id);
    let raw_offset = request.offset.unwrap_or(1);
    if raw_offset == 0 {
        return error_response(id, "offset 不能为 0（目录模式仅支持正数，从 1 开始）");
    }
    if raw_offset < 0 {
        return error_response(id, "目录模式不支持负 offset（负偏移仅适用于文件）");
    }
    let raw_entries = match list_sandbox_dir_entries(root_canonical, dir_canonical) {
        Ok(entries) => entries,
        Err(err) => return error_response(id, format!("读取目录失败: {} ({err})", request.path)),
    };
    struct DirEntryItem {
        is_dir: bool,
        lower: String,
        display: String,
    }
    let mut items: Vec<DirEntryItem> = raw_entries
        .into_iter()
        .map(|(raw_name, is_dir)| {
            let lower = raw_name.to_lowercase();
            let display = if is_dir {
                format!("{raw_name}/")
            } else {
                raw_name
            };
            DirEntryItem {
                is_dir,
                lower,
                display,
            }
        })
        .collect();
    // 排序：目录优先 + 大小写不敏感字母序 + 原名稳定决胜
    items.sort_by(|a, b| {
        (!a.is_dir)
            .cmp(&(!b.is_dir))
            .then_with(|| a.lower.cmp(&b.lower))
            .then_with(|| a.display.cmp(&b.display))
    });

    let total = items.len() as u64;
    let offset = raw_offset as u64;
    let limit = request
        .limit
        .unwrap_or(DEFAULT_READ_DIR_LIMIT)
        .clamp(1, MAX_READ_LINES);
    if total == 0 || offset > total {
        return json!({
            "id": request.id,
            "ok": true,
            "kind": "directory",
            "entries": [],
            "total_entries": total,
            "start_entry": 0,
            "end_entry": 0,
            "omitted_entries": 0
        });
    }

    let selected_start = (offset - 1) as usize;
    let selected_end = (offset - 1).saturating_add(limit).min(total) as usize;
    let max_bytes = request.max_output_bytes.max(1) as usize;
    let mut page: Vec<String> = Vec::new();
    let mut bytes_used = 0usize;
    for item in &items[selected_start..selected_end] {
        let need = if page.is_empty() {
            item.display.len()
        } else {
            item.display.len() + 1
        };
        if !page.is_empty() && bytes_used + need > max_bytes {
            break;
        }
        bytes_used += need;
        page.push(item.display.clone());
    }
    let rendered = page.len();
    let end_entry = (selected_start + rendered) as u64;
    let omitted_entries = (selected_end - selected_start - rendered) as u64;
    json!({
        "id": request.id,
        "ok": true,
        "kind": "directory",
        "entries": page,
        "total_entries": total,
        "start_entry": offset,
        "end_entry": end_entry,
        "omitted_entries": omitted_entries
    })
}

fn run_read_file(request: &ReadRequest, canonical: &Path) -> Value {
    let id = Some(request.id);
    let file = match read_utf8_text_file(canonical, &request.path, "read", id) {
        Ok(f) => f,
        Err(response) => return response,
    };
    // 仅剥离文件开头单个前导 UTF-8 BOM（与 edit 保持一致），正文行内 \uFEFF 保留
    let text = file.text();

    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len() as u64;
    let raw_offset = request.offset.unwrap_or(1);
    if raw_offset == 0 {
        return error_response(id, "offset 不能为 0（正数从 1 开始，负数表示从文件末尾倒数）");
    }
    if total == 0 {
        return json!({
            "id": request.id, "ok": true,
            "content": "", "total_lines": 0,
            "start_line": 0, "end_line": 0,
            "omitted_lines": 0,
            "truncated_line_bytes": 0
        });
    }

    let limit = request.limit.unwrap_or(MAX_READ_LINES).clamp(1, MAX_READ_LINES);
    let (offset, effective_limit, offset_fallback_from): (u64, u64, Option<u64>) = if raw_offset < 0 {
        (
            total.saturating_sub(raw_offset.unsigned_abs()) + 1,
            limit,
            None,
        )
    } else {
        let req_offset = raw_offset as u64;
        if req_offset > total {
            let tail_count = limit.min(BEYOND_EOF_FALLBACK_LINES);
            (
                total.saturating_sub(tail_count) + 1,
                tail_count,
                Some(req_offset),
            )
        } else {
            (req_offset, limit, None)
        }
    };
    let selected_start = (offset - 1) as usize;
    let selected_end = (offset - 1).saturating_add(effective_limit).min(total) as usize;

    // 逐行渲染行号；普通长行只要整行可放进 max_bytes 就完整返回；
    // 单行自身超过 max_bytes 时：位于中间行停在上一行并提示 offset=N，位于首行按 2000 字符 + 剩余字节双上限摘录
    let max_bytes = request.max_output_bytes.max(1) as usize;
    let mut content = String::new();
    let mut rendered = 0usize;
    let mut truncated_line_bytes: u64 = 0;
    let mut oversized_line_bytes: Option<u64> = None;
    let mut oversized_next_line: Option<u64> = None;
    for (index, line) in lines[selected_start..selected_end].iter().enumerate() {
        let number = selected_start + index + 1;
        let piece = format!("{number:>6}\t{line}\n");
        if content.len() + piece.len() > max_bytes {
            if rendered == 0 {
                // 摘录首行时同时受 2000 字符与「max_bytes 扣掉行号前缀和换行后的剩余字节」双上限钳制
                let prefix = format!("{number:>6}\t");
                let budget = max_bytes
                    .saturating_sub(content.len())
                    .saturating_sub(prefix.len() + 1);
                let shown = take_chars_and_bytes(line, SINGLE_LINE_EXCERPT_CHARS, budget);
                truncated_line_bytes = line.len().saturating_sub(shown.len()) as u64;
                oversized_line_bytes = Some(line.len() as u64);
                content.push_str(&format!("{prefix}{shown}\n"));
                rendered = 1;
            } else if piece.len() > max_bytes {
                oversized_next_line = Some(number as u64);
            }
            break;
        }
        content.push_str(&piece);
        rendered += 1;
    }
    let omitted = (selected_end - selected_start - rendered) as u64;
    let end_line = (selected_start + rendered) as u64;
    let mut resp = serde_json::Map::new();
    resp.insert("id".into(), json!(request.id));
    resp.insert("ok".into(), json!(true));
    resp.insert("content".into(), json!(content.trim_end_matches('\n')));
    resp.insert("total_lines".into(), json!(total));
    resp.insert("start_line".into(), json!(offset));
    resp.insert("end_line".into(), json!(end_line));
    resp.insert("omitted_lines".into(), json!(omitted));
    resp.insert("truncated_line_bytes".into(), json!(truncated_line_bytes));
    if let Some(from) = offset_fallback_from {
        resp.insert("offset_fallback_from".into(), json!(from));
    }
    if let Some(orig_bytes) = oversized_line_bytes {
        resp.insert("oversized_line_bytes".into(), json!(orig_bytes));
    }
    if let Some(next_line) = oversized_next_line {
        resp.insert("oversized_next_line".into(), json!(next_line));
    }
    Value::Object(resp)
}

fn run_write(request: &WriteRequest) -> Value {
    let target = match resolve_write_target(&request.root, &request.path, Some(request.id)) {
        Ok(t) => t,
        Err(response) => return response,
    };
    let _guard = file_lock::acquire(&target.lock_path);
    write_bytes(request, &target.write_path)
}

const UTF8_BOM: &[u8; 3] = b"\xEF\xBB\xBF";
/// edit 未命中时执行 miss_hint 全文扫描的原始文件字节上限（1 MiB）
const EDIT_MISS_HINT_MAX_BYTES: usize = 1_048_576;

/// 整文件覆盖写：内容原样字节落盘，UTF-8 编码，换行风格保持传入形态；
/// 若覆盖的已有文件带 UTF-8 BOM 则自动保留单个 BOM，并回报新建/覆盖状态。
fn write_bytes(request: &WriteRequest, path: &Path) -> Value {
    let (existed, preserve_bom) = match fs::File::open(path) {
        Ok(mut f) => {
            let mut head = [0u8; 3];
            let n = f.read(&mut head).unwrap_or(0);
            (true, n == 3 && &head == UTF8_BOM)
        }
        Err(_) => (false, false),
    };
    let content_bytes = request.content.as_bytes();
    let need_bom = preserve_bom && !content_bytes.starts_with(UTF8_BOM);
    let (bytes_written, result) = if need_bom {
        let mut combined = Vec::with_capacity(UTF8_BOM.len() + content_bytes.len());
        combined.extend_from_slice(UTF8_BOM);
        combined.extend_from_slice(content_bytes);
        let len = combined.len();
        (len, fs::write(path, &combined))
    } else {
        (content_bytes.len(), fs::write(path, content_bytes))
    };
    match result {
        Ok(()) => json!({
            "id": request.id, "ok": true,
            "created": !existed,
            "bytes_written": bytes_written
        }),
        Err(err) => error_response(
            Some(request.id),
            format!("写入文件失败: {} ({err})", request.path),
        ),
    }
}

/// edit op：old_string → new_string 精确替换。只在唯一匹配（或 replace_all）时
/// 动手；匹配、行尾保真与失败提示见 edit_match 模块。只支持已存在的 UTF-8 文件。
fn run_edit(request: &EditRequest) -> Value {
    let id = Some(request.id);
    if request.old_string.is_empty() {
        return error_response(id, "old_string 不能为空；创建或覆盖整个文件请用 write");
    }
    if request.old_string == request.new_string {
        return error_response(id, "old_string 与 new_string 相同，没有可应用的改动");
    }
    let canonical = match open_within_sandbox(&request.root, &request.path, id) {
        Ok(p) => p,
        Err(response) => return response,
    };
    let _guard = file_lock::acquire(&canonical);
    let file = match read_utf8_text_file(&canonical, &request.path, "edit", id) {
        Ok(f) => f,
        Err(response) => return response,
    };
    let raw_byte_len = file.raw.len();
    let orig_had_bom = file.had_bom;
    let source = file.text();

    // 只差 \r 的请求是在改行尾本身，按原样字节处理；其余都走 LF 视图匹配
    let endings_only =
        request.old_string.replace('\r', "") == request.new_string.replace('\r', "");
    let matches: Vec<Match> = if endings_only {
        find_occurrences(source, &request.old_string)
    } else {
        match_view(source, &request.old_string)
    };
    let replacements = matches.len();
    if replacements == 0 {
        let mut message = format!(
            "在 {} 中找不到 old_string，可能是缩进或空白差异（old_string 必须与文件内容完全一致，包括缩进）。",
            request.path
        );
        if raw_byte_len > EDIT_MISS_HINT_MAX_BYTES {
            message.push_str("\n\n文件较大已跳过近似行扫描，请用 grep 定位后重试。");
        } else if let Some(hint) = miss_hint(source, &request.old_string, &request.new_string) {
            message.push_str(&format!("\n\n{hint}"));
        }
        return error_response(id, message);
    }
    if replacements > 1 && !request.replace_all {
        let shown: Vec<String> = matches
            .iter()
            .take(10)
            .map(|m| line_number_at(source, m.start).to_string())
            .collect();
        let suffix = if replacements > 10 { " 等" } else { "" };
        return error_response(
            id,
            format!(
                "old_string 匹配到 {replacements} 处（第 {} 行{suffix}），要求唯一。请补充上下文让它只匹配一处，或把 replace_all 设为 true 替换全部。",
                shown.join("、")
            ),
        );
    }
    let replacement_lf = request.new_string.replace(CRLF, "\n");
    let mut replaced = source.to_string();
    let selected = if request.replace_all {
        &matches[..]
    } else {
        &matches[..1]
    };
    // 倒序替换，前面的偏移不受影响
    for matched in selected.iter().rev() {
        let text = if endings_only {
            request.new_string.clone()
        } else {
            region_replacement(source, matched, &replacement_lf)
        };
        replaced.replace_range(matched.start..matched.end, &text);
    }
    // 写回时规范为至多一个前导 UTF-8 BOM（折叠多个连续前导 \uFEFF，且非首行 \uFEFF 不误给文件头加 BOM），
    // 并用最终落盘字节与原始文件字节比对判定是否无实际改动
    let want_bom = orig_had_bom || replaced.starts_with('\u{FEFF}');
    let body = replaced.trim_start_matches('\u{FEFF}');
    let mut final_bytes = Vec::with_capacity(body.len() + if want_bom { UTF8_BOM.len() } else { 0 });
    if want_bom {
        final_bytes.extend_from_slice(UTF8_BOM);
    }
    final_bytes.extend_from_slice(body.as_bytes());
    if final_bytes.as_slice() == file.raw.as_bytes() {
        return error_response(
            id,
            if endings_only {
                format!("没有可应用的改动: {} 已经是这些行尾了。", request.path)
            } else {
                format!(
                    "没有可应用的改动: 这次编辑不会改变 {} 的内容。行尾跟随原文件；要改行尾本身，请在 old_string 或 new_string 里显式写 \\r。",
                    request.path
                )
            },
        );
    }
    if let Err(err) = fs::write(&canonical, &final_bytes) {
        return error_response(id, format!("写入文件失败: {} ({err})", request.path));
    }
    // 改动位置：首处匹配在原文件里的行号（与 read 的行号一致）
    let first = &matches[0];
    let mut end_line = line_number_at(source, first.end);
    if source[first.start..first.end].ends_with('\n') {
        end_line -= 1;
    }
    json!({
        "id": request.id, "ok": true,
        "replacements": replacements,
        "start_line": line_number_at(source, first.start),
        "end_line": end_line,
        "total_lines": body.lines().count()
    })
}

/// 字节偏移所在的行号（1 起）。offset 必须落在字符边界上（匹配区间保证如此）。
fn line_number_at(text: &str, offset: usize) -> u64 {
    text.as_bytes()[..offset]
        .iter()
        .filter(|&&b| b == b'\n')
        .count() as u64
        + 1
}

/// 在共享宽限期内等待 stdout/stderr 读取线程收到 EOF；到期仍有孙进程握着管道句柄即放行返回。
pub(crate) fn wait_readers_with_grace(receivers: Vec<mpsc::Receiver<()>>, grace_ms: u64) {
    let deadline = Instant::now() + Duration::from_millis(grace_ms);
    for receiver in receivers {
        let remain = deadline.saturating_duration_since(Instant::now());
        if remain.is_zero() {
            break;
        }
        if receiver.recv_timeout(remain).is_err() {
            break;
        }
    }
}

/// 泵一个输出流到统一输出汇聚器（内存预览 + 可选落盘），读尽（EOF/错误）后发一次完成信号。
pub(crate) fn drain_stream<R: Read + Send + 'static>(
    mut stream: R,
    sink: Arc<Mutex<OutputSink>>,
    done: Option<mpsc::Sender<()>>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if let Ok(mut guard) = sink.lock() {
                        guard.push_chunk(&chunk[..n]);
                    }
                }
            }
        }
        if let Some(done) = done {
            let _ = done.send(());
        }
    })
}

/// 终止整棵进程树。直接 kill 只杀得到外层 shell，bash 再派的子进程会留下来。
fn kill_process_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(unix)]
    {
        if let Ok(pgid) = i32::try_from(child.id()) {
            let _ = unix_job::terminate_pgid(pgid);
        }
    }
    let _ = child.kill();
}

/// 把有界缓冲渲染成给模型看的文本（单测复用入口；运行时由 `OutputSink::render_preview` 提供）。
#[cfg(test)]
fn render_output(buffer: &mut HeadTailBuffer) -> String {
    let omitted = buffer.omitted_bytes();
    if omitted == 0 {
        return String::from_utf8_lossy(&buffer.to_bytes()).into_owned();
    }
    let head = truncated_prefix(buffer.head_bytes(), buffer.head_budget());
    let tail = String::from_utf8_lossy(aligned_tail(buffer.tail_bytes())).into_owned();
    format!("{head}\n{}\n{tail}", format_output_omission_marker(omitted))
}

/// 双车道各自默认最大并发工作线程数（ADR-0011）
const DEFAULT_LANE_MAX_WORKERS: usize = 16;

/// 判断请求是否归入 control 车道：ping、job_kill 以及无等待的 job_output，
/// 独立于 ordinary 车道，确保慢请求打满槽位时不会饿死控制与健康指令。
fn is_control_request(line: &str) -> bool {
    let Ok(parsed) = serde_json::from_str::<Value>(line) else {
        return true;
    };
    match parsed.get("op").and_then(Value::as_str) {
        Some("ping") | Some("job_kill") => true,
        Some("job_output") => parsed.get("wait_ms").and_then(Value::as_u64).unwrap_or(0) == 0,
        _ => false,
    }
}

struct LaneState {
    queue: VecDeque<String>,
    active_workers: usize,
    idle_workers: usize,
    closed: bool,
}

/// 纯标准库惰性线程池：按需拉起最多 `max_workers` 条工作线程，所有响应经 `out_tx` 顺序写回。
struct LanePool {
    shared: Arc<(Mutex<LaneState>, Condvar)>,
    max_workers: usize,
    out_tx: mpsc::Sender<Value>,
    handles: Mutex<Vec<thread::JoinHandle<()>>>,
}

impl LanePool {
    fn new(max_workers: usize, out_tx: mpsc::Sender<Value>) -> Self {
        Self {
            shared: Arc::new((
                Mutex::new(LaneState {
                    queue: VecDeque::new(),
                    active_workers: 0,
                    idle_workers: 0,
                    closed: false,
                }),
                Condvar::new(),
            )),
            max_workers: max_workers.max(1),
            out_tx,
            handles: Mutex::new(Vec::new()),
        }
    }

    fn submit(&self, line: String) {
        let should_spawn = {
            let (lock, cvar) = &*self.shared;
            let mut state = lock.lock().expect("车道锁不应中毒");
            if state.closed {
                return;
            }
            state.queue.push_back(line);
            let spawn = state.idle_workers == 0 && state.active_workers < self.max_workers;
            if spawn {
                state.active_workers += 1;
            }
            cvar.notify_one();
            spawn
        };
        if should_spawn {
            let shared = Arc::clone(&self.shared);
            let out_tx = self.out_tx.clone();
            let handle = thread::spawn(move || {
                let (lock, cvar) = &*shared;
                loop {
                    let task = {
                        let mut state = lock.lock().expect("车道锁不应中毒");
                        loop {
                            if let Some(line) = state.queue.pop_front() {
                                break Some(line);
                            }
                            if state.closed {
                                state.active_workers = state.active_workers.saturating_sub(1);
                                break None;
                            }
                            state.idle_workers += 1;
                            state = cvar.wait(state).expect("车道条件变量不应中毒");
                            state.idle_workers = state.idle_workers.saturating_sub(1);
                        }
                    };
                    let Some(line) = task else {
                        break;
                    };
                    let response = handle_request(&line);
                    if STDIN_CLOSED.load(Ordering::Acquire) {
                        break;
                    }
                    if out_tx.send(response).is_err() {
                        break;
                    }
                }
            });
            if let Ok(mut handles) = self.handles.lock() {
                handles.push(handle);
            }
        }
    }

    fn shutdown(self) {
        {
            let (lock, cvar) = &*self.shared;
            let mut state = lock.lock().expect("车道锁不应中毒");
            state.closed = true;
            state.queue.clear();
            cvar.notify_all();
        }
        if let Ok(mut handles) = self.handles.lock() {
            for handle in handles.drain(..) {
                let _ = handle.join();
            }
        }
        // self 随方法结束被 drop，连同内部持有的 out_tx 一并释放，避免 writer.join() 死锁
    }
}

fn main() {
    output_store::startup_cleanup();
    let (out_tx, out_rx) = mpsc::channel::<Value>();
    let writer = thread::spawn(move || {
        let stdout = stdout();
        let mut out = stdout.lock();
        while let Ok(response) = out_rx.recv() {
            if STDIN_CLOSED.load(Ordering::Acquire) {
                break;
            }
            if writeln!(out, "{response}").and_then(|_| out.flush()).is_err() {
                STDIN_CLOSED.store(true, Ordering::Release);
                break;
            }
        }
    });

    let control_lane = LanePool::new(DEFAULT_LANE_MAX_WORKERS, out_tx.clone());
    let ordinary_lane = LanePool::new(DEFAULT_LANE_MAX_WORKERS, out_tx.clone());

    let stdin = stdin();
    for line in stdin.lock().lines() {
        match line {
            Ok(line) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if is_control_request(trimmed) {
                    control_lane.submit(trimmed.to_string());
                } else {
                    ordinary_lane.submit(trimmed.to_string());
                }
            }
            Err(_) => break,
        }
    }

    // stdin EOF 或写响应失败意味着协议层已离开：
    // 1) 立即置位并先树杀已在跑的后台任务，不让慢 bash 拖慢后台清理；
    // 2) 关闭双车道（消费 self 释放其持有的 out_tx）并回收 writer 线程；
    // 3) 再扫一遍后台任务，兜底关停收尾瞬间由 bash 转入的后台任务。
    STDIN_CLOSED.store(true, Ordering::Release);
    jobs::registry()
        .lock()
        .expect("任务注册表锁不应中毒")
        .kill_all_running();
    control_lane.shutdown();
    ordinary_lane.shutdown();
    drop(out_tx);
    let _ = writer.join();
    jobs::registry()
        .lock()
        .expect("任务注册表锁不应中毒")
        .kill_all_running();
}

#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;
