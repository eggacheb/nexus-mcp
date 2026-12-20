use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use crate::output_store::OutputSink;

use super::{
    Job, JobGuard, JobKillRequest, JobStartRequest, JobState, READER_GRACE_MS, normalize_scope,
    now_epoch_ms, redact_command, redact_command_summary, spawn_job_child,
};

pub(super) struct SpawnedJob {
    pub(super) pid: u32,
    pub(super) started_at_ms: u64,
    pub(super) command_summary: String,
    pub(super) command: String,
    pub(super) cwd: String,
    pub(super) scope: Option<String>,
    pub(super) session_id: Option<String>,
    pub(super) sink: Arc<Mutex<OutputSink>>,
    pub(super) child: Child,
    pub(super) reader_done: Vec<mpsc::Receiver<()>>,
    pub(super) job_guard: JobGuard,
}

pub(super) fn prepare_job_command(request: &JobStartRequest) -> Result<(Command, String), Value> {
    let id = Some(request.id);
    let work_dir = crate::sandbox::resolve_work_dir(&request.root, &request.cwd, id)?;
    let script_ctx = crate::command_policy::ScriptInspectionContext {
        root: std::path::Path::new(&request.root),
        cwd: &work_dir,
    };
    if let Some(response) = crate::command_policy::gate_with_scripts(
        request.policy.as_ref(),
        &request.command,
        &request.shell.kind,
        id,
        request.approved_by_user,
        Some(script_ctx),
    ) {
        return Err(response);
    }
    let resolved_cwd = crate::sandbox::display_path(&work_dir).replace('\\', "/");
    let mut command = crate::shell_ops::build_shell_command(
        &request.shell.kind,
        &request.shell.program,
        &request.command,
        &work_dir,
    )
    .map_err(|message| crate::error_response(id, message))?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok((command, resolved_cwd))
}

pub(super) fn spawn_job_process(
    command: Command,
    resolved_cwd: String,
    request: &JobStartRequest,
    output_dir: Option<&std::path::Path>,
) -> Result<SpawnedJob, Value> {
    let id = Some(request.id);
    let started_at_ms = now_epoch_ms();
    let (mut child, job_guard) = spawn_job_child(command)
        .map_err(|err| crate::error_response(id, format!("启动 {} 失败: {err}", request.shell.program)))?;
    let pid = child.id();
    let sink = Arc::new(Mutex::new(OutputSink::new(
        request
            .max_output_bytes
            .clamp(1, crate::shell_ops::MAX_OUTPUT_BYTES_CAP as u64) as usize,
        output_dir,
    )));
    let stdout_stream = child.stdout.take().expect("stdout 已声明为 piped");
    let stderr_stream = child.stderr.take().expect("stderr 已声明为 piped");
    let (stdout_tx, stdout_rx) = mpsc::channel();
    let (stderr_tx, stderr_rx) = mpsc::channel();
    crate::shell_ops::drain_stream(stdout_stream, Arc::clone(&sink), Some(stdout_tx));
    crate::shell_ops::drain_stream(stderr_stream, Arc::clone(&sink), Some(stderr_tx));
    Ok(SpawnedJob {
        pid,
        started_at_ms,
        command_summary: redact_command_summary(&request.command),
        command: redact_command(&request.command),
        cwd: resolved_cwd,
        scope: normalize_scope(request.scope.as_deref()).map(String::from),
        session_id: normalize_scope(request.session_id.as_deref()).map(String::from),
        sink,
        child,
        reader_done: vec![stdout_rx, stderr_rx],
        job_guard,
    })
}

pub(super) fn terminate_single_job(job: &Job, request: &JobKillRequest) -> Value {
    let state = job.state.lock().expect("任务状态锁不应中毒").clone();
    if let JobState::Exited {
        exit_code,
        terminated_reason,
        ..
    } = state
    {
        return json!({
            "id": request.id, "ok": true,
            "job_id": request.job_id,
            "killed": false,
            "status": "exited",
            "exit_code": exit_code,
            "terminated_reason": terminated_reason,
        });
    }
    job.killed.store(true, Ordering::Release);
    job.terminate_tree();
    json!({
        "id": request.id, "ok": true,
        "job_id": request.job_id,
        "killed": true,
        "status": "running",
        "exit_code": null,
        "terminated_reason": "killed",
    })
}

pub(super) fn monitor(job: Arc<Job>) {
    let raw_status = loop {
        thread::sleep(Duration::from_millis(crate::shell_ops::POLL_INTERVAL_MS));
        let Ok(mut guard) = job.child.lock() else {
            return;
        };
        let Some(child) = guard.as_mut() else {
            return;
        };
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(_) => break None,
        }
    };

    let done: Vec<mpsc::Receiver<()>> = job
        .reader_done
        .lock()
        .map(|mut guard| guard.drain(..).collect())
        .unwrap_or_default();
    crate::shell_ops::wait_readers_with_grace(done, READER_GRACE_MS);

    let raw_exit_code = raw_status.as_ref().and_then(|s| s.code());
    let killed = job.killed.load(Ordering::Acquire);
    let terminated_reason = if killed {
        Some("killed".to_string())
    } else if let Some(ref status) = raw_status {
        crate::shell_ops::format_exit_termination(status)
    } else {
        Some("terminated".to_string())
    };
    let elapsed_ms = job.started_at.elapsed().as_millis() as u64;
    if let Ok(mut state) = job.state.lock() {
        *state = JobState::Exited {
            exit_code: raw_exit_code,
            terminated_reason,
            elapsed_ms,
        };
    }
}
