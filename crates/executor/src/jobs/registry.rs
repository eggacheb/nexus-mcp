use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Instant;

use serde_json::{Value, json};

use crate::output_store::{self, OutputSink};

use super::handlers::{PromotedBashJob, parse_job_id};
#[cfg(test)]
use super::handlers::{snapshot_job_output, wait_for_job_progress};
use super::process::{SpawnedJob, monitor};
#[cfg(test)]
use super::process::{prepare_job_command, spawn_job_process, terminate_single_job};
#[cfg(test)]
use super::{JobKillRequest, JobOutputRequest, JobStartRequest};
use super::{
    Job, JobGuard, JobState, MAX_FINISHED_JOBS, MAX_RUNNING_JOBS, format_elapsed_brief,
    normalize_scope, now_epoch_ms,
};

fn configured_max_running_jobs() -> usize {
    std::env::var("NEXUS_MAX_RUNNING_JOBS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(MAX_RUNNING_JOBS)
}

/// 任务注册表：由 `JOB_REGISTRY` 互斥锁保护，支持双车道并发访问与退出清理。
pub struct JobRegistry {
    pub(super) next_id: u64,
    pub(super) max_running_jobs: usize,
    /// 测试专用覆写；`None` 表示每次启动任务时动态读取 `output_store::configured_output_dir()`，
    /// 避免在 `init_output_dir` 之前访问 `JOB_REGISTRY`（如 `seed_job_sequence`）时将落盘目录永久锁死为 `None`。
    pub(super) output_dir_override: Option<Option<PathBuf>>,
    pub(super) jobs: HashMap<u64, Arc<Job>>,
    pub(super) finished: VecDeque<u64>,
}

impl JobRegistry {
    pub fn new() -> Self {
        Self {
            next_id: 0,
            max_running_jobs: configured_max_running_jobs(),
            output_dir_override: None,
            jobs: HashMap::new(),
            finished: VecDeque::new(),
        }
    }

    pub(crate) fn effective_output_dir(&self) -> Option<PathBuf> {
        match &self.output_dir_override {
            Some(over) => over.clone(),
            None => output_store::configured_output_dir(),
        }
    }

    #[cfg(test)]
    pub fn new_in_memory() -> Self {
        Self {
            next_id: 0,
            max_running_jobs: configured_max_running_jobs(),
            output_dir_override: Some(None),
            jobs: HashMap::new(),
            finished: VecDeque::new(),
        }
    }

    /// 用持久化历史库中的最大序号预置计数器，防止进程重启后 `job-1` 与历史记录撞号。
    pub fn seed_sequence(&mut self, min_seq: u64) {
        if min_seq > self.next_id {
            self.next_id = min_seq;
        }
    }

    pub fn running_count(&self) -> usize {
        self.jobs
            .values()
            .filter(|job| matches!(*job.state.lock().expect("任务状态锁不应中毒"), JobState::Running))
            .count()
    }

    #[cfg(test)]
    pub fn start(&mut self, request: &JobStartRequest) -> Value {
        let (command, resolved_cwd) = match prepare_job_command(request) {
            Ok(pair) => pair,
            Err(response) => return response,
        };
        if let Err(response) =
            self.check_running_capacity(Some(request.id), request.scope.as_deref())
        {
            return response;
        }
        let output_dir = self.effective_output_dir();
        let spawned =
            match spawn_job_process(command, resolved_cwd, request, output_dir.as_deref()) {
                Ok(spawned) => spawned,
                Err(response) => return response,
            };
        self.register_spawned_job(request.id, spawned)
    }

    fn format_running_jobs_list(&self, scope: Option<&str>) -> String {
        let filter_scope = normalize_scope(scope);
        let mut running: Vec<(u64, u64, String)> = self
            .jobs
            .iter()
            .filter(|(_, job)| match filter_scope {
                Some(req_scope) => job.scope.as_deref() == Some(req_scope),
                None => true,
            })
            .filter_map(|(&id, job)| {
                let state = job.state.lock().expect("任务状态锁不应中毒");
                if matches!(*state, JobState::Running) {
                    Some((
                        id,
                        job.started_at.elapsed().as_millis() as u64,
                        job.command_summary.clone(),
                    ))
                } else {
                    None
                }
            })
            .collect();
        running.sort_by_key(|(id, _, _)| *id);
        running
            .into_iter()
            .map(|(id, elapsed_ms, summary)| {
                format!(
                    "- job-{id}（已运行 {}）{}",
                    format_elapsed_brief(elapsed_ms),
                    summary
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(super) fn check_running_capacity(
        &mut self,
        id: Option<u64>,
        scope: Option<&str>,
    ) -> Result<(), Value> {
        self.reconcile_finished();
        if self.running_count() >= self.max_running_jobs {
            let active_list = self.format_running_jobs_list(scope);
            let detail = if active_list.is_empty() {
                String::new()
            } else {
                format!("\n当前运行中任务：\n{active_list}")
            };
            return Err(crate::error_response(
                id,
                format!(
                    "运行中后台任务已达并发上限（{}），请先等待或用 job_kill 终止旧任务{detail}",
                    self.max_running_jobs
                ),
            ));
        }
        Ok(())
    }

    pub(super) fn register_spawned_job(&mut self, req_id: u64, spawned: SpawnedJob) -> Value {
        self.next_id += 1;
        let job_id = self.next_id;
        let pid = spawned.pid;
        let job = Arc::new(Job {
            started_at: Instant::now(),
            started_at_ms: spawned.started_at_ms,
            pid: Some(pid),
            origin: "job_start",
            command_summary: spawned.command_summary,
            command: spawned.command,
            cwd: Some(spawned.cwd),
            scope: spawned.scope,
            session_id: spawned.session_id,
            sink: spawned.sink,
            child: Mutex::new(Some(spawned.child)),
            reader_done: Mutex::new(spawned.reader_done),
            state: Mutex::new(JobState::Running),
            killed: AtomicBool::new(false),
            job_guard: spawned.job_guard,
        });
        self.jobs.insert(job_id, Arc::clone(&job));
        thread::spawn(move || monitor(job));

        json!({
            "id": req_id, "ok": true,
            "job_id": format!("job-{job_id}"),
            "pid": pid,
        })
    }

    pub(crate) fn promote_running_bash(
        &mut self,
        promoted: PromotedBashJob,
    ) -> Result<String, (Child, JobGuard, String)> {
        self.reconcile_finished();
        if self.running_count() >= self.max_running_jobs {
            let running_summary = self.format_running_jobs_list(promoted.scope.as_deref());
            return Err((promoted.child, promoted.job_guard, running_summary));
        }
        self.next_id += 1;
        let job_id = self.next_id;
        let pid = promoted.child.id();
        let job = Arc::new(Job {
            started_at: promoted.started_at,
            started_at_ms: promoted.started_at_ms,
            pid: Some(pid),
            origin: "promoted_bash",
            command_summary: promoted.command_summary,
            command: promoted.command,
            cwd: promoted.cwd,
            scope: normalize_scope(promoted.scope.as_deref()).map(String::from),
            session_id: normalize_scope(promoted.session_id.as_deref()).map(String::from),
            sink: promoted.sink,
            child: Mutex::new(Some(promoted.child)),
            reader_done: Mutex::new(promoted.reader_done),
            state: Mutex::new(JobState::Running),
            killed: AtomicBool::new(false),
            job_guard: promoted.job_guard,
        });
        self.jobs.insert(job_id, Arc::clone(&job));
        thread::spawn(move || monitor(job));
        Ok(format!("job-{job_id}"))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn register_readonly_archive(
        &mut self,
        sink: Arc<Mutex<OutputSink>>,
        exit_code: Option<i32>,
        terminated_reason: Option<String>,
        elapsed_ms: u64,
        command_summary: String,
        command: String,
        scope: Option<String>,
    ) -> String {
        self.reconcile_finished();
        self.next_id += 1;
        let job_id = self.next_id;
        let job = Arc::new(Job {
            started_at: Instant::now(),
            started_at_ms: now_epoch_ms().saturating_sub(elapsed_ms),
            pid: None,
            origin: "output_archive",
            command_summary,
            command,
            cwd: None,
            scope: normalize_scope(scope.as_deref()).map(String::from),
            session_id: None,
            sink,
            child: Mutex::new(None),
            reader_done: Mutex::new(Vec::new()),
            state: Mutex::new(JobState::Exited {
                exit_code,
                terminated_reason,
                elapsed_ms,
            }),
            killed: AtomicBool::new(false),
            job_guard: Default::default(),
        });
        self.jobs.insert(job_id, job);
        self.finished.push_back(job_id);
        self.reconcile_finished();
        format!("job-{job_id}")
    }

    pub(crate) fn snapshot_overview(&mut self, req_id: u64, scope: Option<&str>) -> Value {
        self.reconcile_finished();
        let filter_scope = normalize_scope(scope);
        let mut items: Vec<(bool, u64, Value)> = self
            .jobs
            .iter()
            .filter(|(_, job)| match filter_scope {
                Some(req_scope) => job.scope.as_deref() == Some(req_scope),
                None => true,
            })
            .map(|(&id, job)| {
                let state = job.state.lock().expect("任务状态锁不应中毒").clone();
                let total_bytes = job
                    .sink
                    .lock()
                    .expect("输出缓冲锁不应中毒")
                    .total_bytes();
                let (is_running, status, exit_code, terminated_reason, elapsed_ms) = match state {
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
                };
                (
                    is_running,
                    id,
                    json!({
                        "job_id": format!("job-{id}"),
                        "pid": job.pid,
                        "origin": job.origin,
                        "started_at_ms": job.started_at_ms,
                        "status": status,
                        "exit_code": exit_code,
                        "terminated_reason": terminated_reason,
                        "elapsed_ms": elapsed_ms,
                        "total_bytes": total_bytes,
                        "command_summary": job.command_summary,
                        "command": job.command,
                        "cwd": job.cwd,
                        "scope": job.scope,
                        "session_id": job.session_id,
                    }),
                )
            })
            .collect();
        items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        let running_count = items.iter().filter(|(is_running, _, _)| *is_running).count();
        let jobs_json: Vec<Value> = items.into_iter().map(|(_, _, v)| v).collect();
        json!({
            "id": req_id,
            "ok": true,
            "mode": "overview",
            "running_count": running_count,
            "jobs": jobs_json,
        })
    }

    #[cfg(test)]
    pub fn output(&mut self, request: &JobOutputRequest) -> Value {
        let Some(raw_job_id) = request
            .job_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return self.snapshot_overview(request.id, request.scope.as_deref());
        };
        let id = Some(request.id);
        let job = match self.resolve_job(id, raw_job_id, request.scope.as_deref()) {
            Ok(job) => job,
            Err(response) => return response,
        };
        let cancel = AtomicBool::new(false);
        wait_for_job_progress(&job, request, &cancel);
        snapshot_job_output(&job, request, raw_job_id)
    }

    #[cfg(test)]
    pub fn kill(&mut self, request: &JobKillRequest) -> Value {
        let job = match self.resolve_job(Some(request.id), &request.job_id, request.scope.as_deref()) {
            Ok(job) => job,
            Err(response) => return response,
        };
        terminate_single_job(&job, request)
    }

    fn snapshot_running_jobs(&self) -> Vec<Arc<Job>> {
        self.jobs
            .values()
            .filter(|job| matches!(*job.state.lock().expect("任务状态锁不应中毒"), JobState::Running))
            .cloned()
            .collect()
    }

    #[cfg(test)]
    pub fn kill_all_running(&mut self) {
        for job in self.snapshot_running_jobs() {
            job.terminate_tree();
        }
    }

    pub(super) fn resolve_job(
        &mut self,
        id: Option<u64>,
        raw: &str,
        scope: Option<&str>,
    ) -> Result<Arc<Job>, Value> {
        let Some(job_id) = parse_job_id(raw) else {
            return Err(crate::error_response(
                id,
                format!("job_id 格式有误: {raw}（应为 job_start 返回的 job-N）"),
            ));
        };
        self.reconcile_finished();
        let Some(job) = self.jobs.get(&job_id) else {
            return Err(crate::error_response(
                id,
                format!(
                    "job 不存在: {raw}（id 由 job_start 返回；服务重启后旧 id 一律失效，完成任务过多时最早的记录也会被清理）"
                ),
            ));
        };
        if let Some(req_scope) = normalize_scope(scope)
            && job.scope.as_deref() != Some(req_scope)
        {
            return Err(crate::error_response(
                id,
                format!("拒绝访问 {raw}：该任务不属于当前工作目标，无法跨目标查询或终止"),
            ));
        }
        Ok(Arc::clone(job))
    }

    pub(super) fn reconcile_finished(&mut self) {
        let mut ids: Vec<u64> = self.jobs.keys().copied().collect();
        ids.sort_unstable();
        for job_id in ids {
            if self.finished.iter().any(|&seen| seen == job_id) {
                continue;
            }
            if let Some(job) = self.jobs.get(&job_id)
                && matches!(*job.state.lock().expect("任务状态锁不应中毒"), JobState::Exited { .. })
            {
                self.finished.push_back(job_id);
            }
        }
        while self.finished.len() > MAX_FINISHED_JOBS {
            let Some(oldest) = self.finished.pop_front() else {
                break;
            };
            self.jobs.remove(&oldest);
        }
    }
}

impl Default for JobRegistry {
    fn default() -> Self {
        Self::new()
    }
}

static JOB_REGISTRY: OnceLock<Mutex<JobRegistry>> = OnceLock::new();

pub fn registry() -> &'static Mutex<JobRegistry> {
    JOB_REGISTRY.get_or_init(|| Mutex::new(JobRegistry::new()))
}

pub fn seed_job_sequence(min_seq: u64) {
    if let Ok(mut reg) = registry().lock() {
        reg.seed_sequence(min_seq);
    }
}

pub fn kill_all_running_jobs() {
    let running = registry()
        .lock()
        .expect("任务注册表锁不应中毒")
        .snapshot_running_jobs();
    for job in running {
        job.killed.store(true, Ordering::Release);
        job.terminate_tree();
    }
}

pub fn kill_running_jobs_matching_scopes(scopes: &[String]) {
    let norm_scopes: Vec<&str> = scopes
        .iter()
        .filter_map(|s| normalize_scope(Some(s)))
        .collect();
    if norm_scopes.is_empty() {
        return;
    }
    let running: Vec<Arc<Job>> = registry()
        .lock()
        .expect("任务注册表锁不应中毒")
        .snapshot_running_jobs()
        .into_iter()
        .filter(|job| {
            job.scope
                .as_deref()
                .is_some_and(|js| norm_scopes.contains(&js))
        })
        .collect();
    for job in running {
        job.killed.store(true, Ordering::Release);
        job.terminate_tree();
    }
}

static ACTIVE_EXECUTOR_LEASES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// 进程内执行器实例租约：单实例生产环境下退出即清理全部后台任务；
/// 同进程并发运行多个 `HubServer` / `run_node_agent`（如多线程集成测试）时仅按各自 `scope` 隔离清理，最后一个实例释放时兜底全清。
pub struct ExecutorInstanceLease {
    released: bool,
}

impl ExecutorInstanceLease {
    pub fn acquire() -> Self {
        ACTIVE_EXECUTOR_LEASES.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Self { released: false }
    }

    pub fn release_with_scopes(&mut self, owned_scopes: &[String]) {
        if self.released {
            return;
        }
        self.released = true;
        let prev = ACTIVE_EXECUTOR_LEASES.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        if prev <= 1 {
            kill_all_running_jobs();
        } else {
            kill_running_jobs_matching_scopes(owned_scopes);
        }
    }
}

impl Drop for ExecutorInstanceLease {
    fn drop(&mut self) {
        self.release_with_scopes(&[]);
    }
}

pub fn active_spill_paths() -> HashSet<PathBuf> {
    let Ok(reg) = registry().lock() else {
        return HashSet::new();
    };
    reg.jobs
        .values()
        .filter_map(|job| {
            job.sink
                .lock()
                .ok()
                .and_then(|sink| sink.spill_path().map(PathBuf::from))
        })
        .collect()
}

pub fn running_job_session_ids() -> HashSet<String> {
    let Ok(reg) = registry().lock() else {
        return HashSet::new();
    };
    reg.jobs
        .values()
        .filter_map(|job| {
            let is_running = job
                .state
                .lock()
                .ok()
                .is_some_and(|st| matches!(*st, JobState::Running));
            if is_running {
                job.session_id.clone().filter(|s| !s.trim().is_empty())
            } else {
                None
            }
        })
        .collect()
}
