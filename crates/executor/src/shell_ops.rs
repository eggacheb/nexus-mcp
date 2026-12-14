//! Shell 与进程处理器：`bash`、Shell 环境/PATH 补齐、流排空、进程树杀（ADR-0013 / ADR-0014）。

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::command_policy;
use crate::error_response;
use crate::jobs;
use crate::output_store::{self, OutputSink};
use crate::sandbox::resolve_work_dir;
#[cfg(unix)]
use crate::unix_job;

const MAX_TIMEOUT_MS: u64 = 600_000;
pub(crate) const POLL_INTERVAL_MS: u64 = 10;
/// bash 主进程退出后等待 stdout/stderr 读取线程排空的共享宽限期（防孙进程继承管道句柄卡死）
const BASH_READER_GRACE_MS: u64 = 1_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellSpec {
    pub kind: String,
    pub program: String,
}

/// bash 请求体。policy 是命令闸门配置（config.json 的 commandPolicy），缺省时仅内置危险表生效。
#[derive(Deserialize)]
pub(crate) struct BashRequest {
    pub(crate) id: u64,
    pub(crate) command: String,
    pub(crate) root: String,
    #[serde(default)]
    pub(crate) cwd: String,
    pub(crate) timeout_ms: u64,
    pub(crate) max_output_bytes: usize,
    pub(crate) shell: ShellSpec,
    #[serde(default)]
    pub(crate) policy: Option<command_policy::CommandPolicySpec>,
    #[serde(default)]
    pub(crate) kill_on_timeout: bool,
    #[serde(default)]
    pub(crate) scope: Option<String>,
    #[serde(default)]
    pub(crate) session_id: Option<String>,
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
pub(crate) fn has_pwsh_named_block(script: &str) -> bool {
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
pub(crate) fn build_shell_command(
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
    // 面向模型消费的非 TTY 管道默认关闭 ANSI 彩色转义、交互分页器与 Git 凭证提示，减少噪声与假死；
    // 不注入 CI=1，避免改变测试框架或工具的行为；同时剥离执行器内部环境变量，避免泄漏进子命令
    command
        .env("NO_COLOR", "1")
        .env("PAGER", "cat")
        .env("GIT_PAGER", "cat")
        .env("GH_PAGER", "cat")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("TERM", "dumb")
        .env("COLORTERM", "")
        .env_remove(output_store::OUTPUT_DIR_ENV);
    command.current_dir(cwd);
    Ok(command)
}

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

pub(crate) fn run_bash(request: &BashRequest, cancel: &AtomicBool) -> Value {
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
    let resolved_cwd = crate::sandbox::display_path(&work_dir).replace('\\', "/");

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
    let started_at_ms = jobs::now_epoch_ms();
    let (mut child, job_guard) = match jobs::spawn_job_child(command) {
        Ok(pair) => pair,
        Err(err) => {
            return error_response(
                Some(request.id),
                format!("启动 {} 失败: {err}", request.shell.program),
            );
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

    let command_summary = jobs::redact_command_summary(&request.command);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut timed_out = false;
    let mut terminated_reason: Option<String> = None;
    let mut active_jobs_text: Option<String> = None;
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
                if cancel.load(Ordering::Acquire) {
                    terminated_reason = Some("executor_restarted".to_string());
                    if let Some((ref mut c, ref g)) = active_child {
                        terminate_bash_child(c, g);
                    }
                    break;
                }
                if Instant::now() >= deadline {
                    if !request.kill_on_timeout {
                        let (c, g) = active_child.take().expect("active_child checked Some");
                        let done = reader_done.take().expect("reader_done checked Some");
                        // 先绑定结果以立刻释放 JOB_REGISTRY 互斥锁，避免持锁期间执行 sink.lock() 或树杀（ADR-0011）
                        let promoted = jobs::registry()
                            .lock()
                            .expect("任务注册表锁不应中毒")
                            .promote_running_bash(jobs::PromotedBashJob {
                                started_at,
                                started_at_ms,
                                sink: Arc::clone(&sink),
                                child: c,
                                reader_done: done,
                                job_guard: g,
                                command_summary: command_summary.clone(),
                                cwd: Some(resolved_cwd.clone()),
                                scope: request.scope.clone(),
                                session_id: request.session_id.clone(),
                            });
                        match promoted {
                            Ok(job_id) => {
                                // 在单次 sink.lock() 内原子拍取预览截断状态、预览正文、总字节数与总行数，
                                // 保证 next_offset 与返回正文严格一致，零重复续读
                                let (preview, preview_truncated, total_bytes, total_lines, next_offset) = {
                                    let mut guard = sink.lock().expect("输出缓冲锁不应中毒");
                                    let truncated = guard.is_preview_truncated();
                                    let preview = guard.render_preview();
                                    let total_bytes = guard.total_bytes();
                                    let total_lines = guard.total_lines();
                                    let next_offset = if truncated { 0 } else { total_bytes };
                                    (preview, truncated, total_bytes, total_lines, next_offset)
                                };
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
                                    "next_offset": next_offset,
                                    "preview_truncated": preview_truncated,
                                    "total_bytes": total_bytes,
                                    "total_lines": total_lines,
                                });
                            }
                            Err((mut c, g, running_summary)) => {
                                timed_out = true;
                                terminated_reason = Some("timeout_job_limit".to_string());
                                active_jobs_text = Some(running_summary);
                                terminate_bash_child(&mut c, &g);
                                active_child = Some((c, g));
                                break;
                            }
                        }
                    }
                    timed_out = true;
                    terminated_reason = Some("timeout".to_string());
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
    if !cancel.load(Ordering::Acquire)
        && let Some(done) = reader_done.take()
    {
        wait_readers_with_grace(done, BASH_READER_GRACE_MS);
    }

    let elapsed_ms = started_at.elapsed().as_millis() as u64;
    let aborted = timed_out || terminated_reason.is_some();
    let (output, should_archive, total_bytes, total_lines, spill_capped) = {
        let mut guard = sink.lock().expect("输出缓冲锁不应中毒");
        let preview = guard.render_preview();
        let archive = !aborted && guard.is_preview_truncated() && guard.has_spill_file();
        let total = guard.total_observed_bytes();
        let lines = guard.total_lines();
        let capped = guard.cap_reached();
        if !archive {
            guard.remove_spill_file();
        }
        (preview, archive, total, lines, capped)
    };
    if let Some(reason) = terminated_reason {
        let mut payload = json!({
            "id": request.id,
            "ok": true,
            "timed_out": timed_out,
            "terminated_reason": reason,
            "exit_code": Value::Null,
            "elapsed_ms": elapsed_ms,
            "output": output,
        });
        if let Some(active) = active_jobs_text {
            payload["active_jobs_text"] = Value::String(active);
        }
        payload
    } else {
        let exit_code = status.code();
        let exit_reason = format_exit_termination(&status);
        if should_archive {
            let job_id = jobs::registry()
                .lock()
                .expect("任务注册表锁不应中毒")
                .register_readonly_archive(
                    sink,
                    exit_code,
                    exit_reason.clone(),
                    elapsed_ms,
                    command_summary,
                    request.scope.clone(),
                );
            json!({
                "id": request.id,
                "ok": true,
                "exit_code": exit_code,
                "terminated_reason": exit_reason,
                "elapsed_ms": elapsed_ms,
                "output": output,
                "job_id": job_id,
                "total_bytes": total_bytes,
                "total_lines": total_lines,
                "spill_capped": spill_capped,
            })
        } else {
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
}

fn terminate_bash_child(child: &mut Child, job_guard: &jobs::JobGuard) {
    if !jobs::terminate_job_guard(job_guard) {
        kill_process_tree(child);
    }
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
pub(crate) fn kill_process_tree(child: &mut Child) {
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
