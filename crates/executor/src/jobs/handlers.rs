use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::output_store::OutputSink;

use super::process::{prepare_job_command, spawn_job_process, terminate_single_job};
use super::registry::registry;
use super::{
    Job, JobGuard, JobKillRequest, JobOutputRequest, JobStartRequest, JobState, MAX_JOB_WAIT_MS,
    WAIT_DEBOUNCE_MS, WAIT_POLL_MS, terminate_job_guard,
};

pub fn handle_start(request: &JobStartRequest) -> Value {
    let (command, resolved_cwd) = match prepare_job_command(request) {
        Ok(pair) => pair,
        Err(response) => return response,
    };
    let output_dir = {
        let mut reg = registry().lock().expect("任务注册表锁不应中毒");
        if let Err(response) =
            reg.check_running_capacity(Some(request.id), request.scope.as_deref())
        {
            return response;
        }
        reg.effective_output_dir()
    };
    let mut spawned =
        match spawn_job_process(command, resolved_cwd, request, output_dir.as_deref()) {
            Ok(spawned) => spawned,
            Err(response) => return response,
        };
    let mut reg = registry().lock().expect("任务注册表锁不应中毒");
    if let Err(response) = reg.check_running_capacity(Some(request.id), request.scope.as_deref()) {
        drop(reg);
        if !terminate_job_guard(&spawned.job_guard) {
            crate::shell_ops::kill_process_tree(&mut spawned.child);
        }
        let _ = spawned.child.wait();
        if let Ok(mut sink) = spawned.sink.lock() {
            sink.remove_spill_file();
        }
        return response;
    }
    reg.register_spawned_job(request.id, spawned)
}

pub fn handle_kill(request: &JobKillRequest) -> Value {
    let job = {
        let mut reg = registry().lock().expect("任务注册表锁不应中毒");
        match reg.resolve_job(Some(request.id), &request.job_id, request.scope.as_deref()) {
            Ok(job) => job,
            Err(response) => return response,
        }
    };
    terminate_single_job(&job, request)
}

pub(crate) struct PromotedBashJob {
    pub(crate) started_at: Instant,
    pub(crate) started_at_ms: u64,
    pub(crate) sink: Arc<Mutex<OutputSink>>,
    pub(crate) child: Child,
    pub(crate) reader_done: Vec<mpsc::Receiver<()>>,
    pub(crate) job_guard: JobGuard,
    pub(crate) command_summary: String,
    pub(crate) command: String,
    pub(crate) cwd: Option<String>,
    pub(crate) scope: Option<String>,
    pub(crate) session_id: Option<String>,
}

fn list_jobs_overview(req_id: u64, scope: Option<&str>) -> Value {
    let mut reg = registry().lock().expect("任务注册表锁不应中毒");
    reg.snapshot_overview(req_id, scope)
}

pub fn handle_output(request: &JobOutputRequest, cancel: &AtomicBool) -> Value {
    let Some(raw_job_id) = request
        .job_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return list_jobs_overview(request.id, request.scope.as_deref());
    };
    let job = {
        let mut reg = registry().lock().expect("任务注册表锁不应中毒");
        match reg.resolve_job(Some(request.id), raw_job_id, request.scope.as_deref()) {
            Ok(job) => job,
            Err(response) => return response,
        }
    };
    wait_for_job_progress(&job, request, cancel);
    snapshot_job_output(&job, request, raw_job_id)
}

pub(super) fn wait_for_job_progress(job: &Job, request: &JobOutputRequest, cancel: &AtomicBool) {
    let wait_ms = request.wait_ms.unwrap_or(0).min(MAX_JOB_WAIT_MS);
    if wait_ms == 0 {
        return;
    }
    let baseline_offset = if request.tail_only {
        if request.wait_for_exit {
            0
        } else {
            job.sink.lock().expect("输出缓冲锁不应中毒").total_bytes()
        }
    } else {
        let requested_offset = request.offset.unwrap_or(0);
        if !request.wait_for_exit
            && job.sink.lock().expect("输出缓冲锁不应中毒").total_bytes() > requested_offset
        {
            return;
        }
        requested_offset
    };
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    let mut debounce_until: Option<Instant> = None;

    loop {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        let exited = {
            let state = job.state.lock().expect("任务状态锁不应中毒");
            matches!(*state, JobState::Exited { .. })
        };
        if exited {
            break;
        }
        let now = Instant::now();
        if !request.wait_for_exit {
            let total_bytes = job.sink.lock().expect("输出缓冲锁不应中毒").total_bytes();
            if total_bytes > baseline_offset {
                let until = *debounce_until.get_or_insert_with(|| {
                    (now + Duration::from_millis(WAIT_DEBOUNCE_MS)).min(deadline)
                });
                if now >= until {
                    break;
                }
            }
        }
        if now >= deadline {
            break;
        }
        let target = debounce_until.map_or(deadline, |u| u.min(deadline));
        let remain = target.saturating_duration_since(now);
        thread::sleep(remain.min(Duration::from_millis(WAIT_POLL_MS)));
    }
}

pub(super) fn snapshot_job_output(job: &Job, request: &JobOutputRequest, job_id_str: &str) -> Value {
    let (is_running, status, exit_code, terminated_reason, elapsed_ms) = {
        let state = job.state.lock().expect("任务状态锁不应中毒").clone();
        match state {
            JobState::Running => (
                true,
                "running",
                None,
                None,
                job.started_at.elapsed().as_millis() as u64,
            ),
            JobState::Exited {
                exit_code,
                terminated_reason,
                elapsed_ms,
            } => (false, "exited", exit_code, terminated_reason, elapsed_ms),
        }
    };

    let slice = if request.tail_only {
        let mut sink = job.sink.lock().expect("输出缓冲锁不应中毒");
        if request.wait_for_exit && is_running {
            sink.snapshot_meta()
        } else {
            sink.read_tail(crate::output_store::TAIL_ONLY_BYTES, is_running)
        }
    } else {
        let max_bytes = request
            .max_output_bytes
            .clamp(1, crate::shell_ops::MAX_OUTPUT_BYTES_CAP as u64) as usize;
        let offset = request.offset.unwrap_or(0);
        job.sink
            .lock()
            .expect("输出缓冲锁不应中毒")
            .read_slice(offset, max_bytes, is_running)
    };

    json!({
        "id": request.id, "ok": true,
        "job_id": job_id_str,
        "pid": job.pid,
        "origin": job.origin,
        "started_at_ms": job.started_at_ms,
        "command_summary": job.command_summary,
        "command": job.command,
        "cwd": job.cwd,
        "scope": job.scope,
        "session_id": job.session_id,
        "status": status,
        "exit_code": exit_code,
        "terminated_reason": terminated_reason,
        "elapsed_ms": elapsed_ms,
        "output": slice.output,
        "next_offset": slice.next_offset,
        "total_bytes": slice.total_bytes,
        "omitted_bytes": slice.omitted_bytes,
        "spill_capped": slice.spill_capped,
    })
}

pub(super) fn parse_job_id(raw: &str) -> Option<u64> {
    let text = raw.trim();
    let text = text.strip_prefix("job-").unwrap_or(text);
    text.parse::<u64>().ok()
}
