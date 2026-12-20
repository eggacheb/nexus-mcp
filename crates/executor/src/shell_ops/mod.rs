//! Shell 与进程处理器：`bash`、Shell 环境/PATH 补齐、流排空、进程树杀（ADR-0013 / ADR-0014）。

mod env_builder;

use std::io::Read;
#[cfg(windows)]
use std::process::Command;
use std::process::{Child, Stdio};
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

#[cfg(test)]
pub(crate) use env_builder::{augment_unix_path, extract_probed_path, format_signal_reason};
pub(crate) use env_builder::{build_shell_command, format_exit_termination};
#[cfg(test)]
pub(crate) use env_builder::{has_pwsh_named_block, unix_utf8_lang_fallback, wrap_pwsh_command};

const MAX_TIMEOUT_MS: u64 = 600_000;
/// 进程输出缓冲单次上限（4 MiB），防止恶意或超大参数导致内存 DoS
pub(crate) const MAX_OUTPUT_BYTES_CAP: usize = 4 * 1024 * 1024;
pub(crate) const POLL_INTERVAL_MS: u64 = 10;
/// bash 主进程退出后等待 stdout/stderr 读取线程排空的共享宽限期（防孙进程继承管道句柄卡死）
const BASH_READER_GRACE_MS: u64 = 1_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellSpec {
    pub kind: String,
    pub program: String,
}

/// bash 请求体。policy 是命令闸门配置（config.json 的 commandPolicy），缺省时内置策略生效。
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
    #[serde(default)]
    pub(crate) approved_by_user: bool,
}

pub(crate) fn run_bash(request: &BashRequest, cancel: &AtomicBool) -> Value {
    let max_bytes = request.max_output_bytes.clamp(1, MAX_OUTPUT_BYTES_CAP);
    let timeout_ms = request.timeout_ms.clamp(1, MAX_TIMEOUT_MS);

    let work_dir = match resolve_work_dir(&request.root, &request.cwd, Some(request.id)) {
        Ok(dir) => dir,
        Err(response) => return response,
    };

    // 命令闸门：内置危险表 + 审批小窗授权拦截 + 白/黑名单（支持沙箱内短脚本静态展开），拒绝发生在 spawn 之前
    let script_ctx = command_policy::ScriptInspectionContext {
        root: std::path::Path::new(&request.root),
        cwd: &work_dir,
    };
    if let Some(response) = command_policy::gate_with_scripts(
        request.policy.as_ref(),
        &request.command,
        &request.shell.kind,
        Some(request.id),
        request.approved_by_user,
        Some(script_ctx),
    ) {
        return response;
    }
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
    let command_full = jobs::redact_command(&request.command);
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
                                command: command_full.clone(),
                                cwd: Some(resolved_cwd.clone()),
                                scope: request.scope.clone(),
                                session_id: request.session_id.clone(),
                            });
                        match promoted {
                            Ok(job_id) => {
                                let (
                                    preview,
                                    preview_truncated,
                                    total_bytes,
                                    total_lines,
                                    next_offset,
                                ) = {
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
                    command_full,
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
