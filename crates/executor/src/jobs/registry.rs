use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::AtomicBool;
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
    pub(super) output_dir: Option<PathBuf>,
    pub(super) jobs: HashMap<u64, Arc<Job>>,
    /// 已退出任务的 id，按发现顺序排队，超出上限时从队首淘汰
    pub(super) finished: VecDeque<u64>,
}

impl JobRegistry {
    pub fn new() -> Self {
        Self {
            next_id: 0,
            max_running_jobs: configured_max_running_jobs(),
            output_dir: output_store::configured_output_dir(),
            jobs: HashMap::new(),
            finished: VecDeque::new(),
        }
    }

    /// 供单测显式构造纯内存注册表，不受外部 `NEXUS_OUTPUT_DIR` 环境变量干扰。
    #[cfg(test)]
    pub fn new_in_memory() -> Self {
        Self {
            next_id: 0,
            max_running_jobs: configured_max_running_jobs(),
            output_dir: None,
            jobs: HashMap::new(),
            finished: VecDeque::new(),
        }
    }

    /// 统计当前运行中的后台任务数（只读已完成归档与已退出任务不计入）。
    pub fn running_count(&self) -> usize {
        self.jobs
            .values()
            .filter(|job| matches!(*job.state.lock().expect("任务状态锁不应中毒"), JobState::Running))
            .count()
    }

    /// 启动后台任务（测试直调独立注册表时使用；生产入口请走锁外 spawn 的 `handle_start`）。
    #[cfg(test)]
    pub fn start(&mut self, request: &JobStartRequest) -> Value {
        let (command, resolved_cwd) = match prepare_job_command(request) {
            Ok(pair) => pair,
            Err(response) => return response,
        };
        if let Err(response) = self.check_running_capacity(Some(request.id)) {
            return response;
        }
        let spawned =
            match spawn_job_process(command, resolved_cwd, request, self.output_dir.as_deref()) {
                Ok(spawned) => spawned,
                Err(response) => return response,
            };
        self.register_spawned_job(request.id, spawned)
    }

    /// 格式化当前运行中任务清单（供并发上限报错附带，便于模型立刻 job_kill）。
    fn format_running_jobs_list(&self) -> String {
        let mut running: Vec<(u64, u64, String)> = self
            .jobs
            .iter()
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

    pub(super) fn check_running_capacity(&mut self, id: Option<u64>) -> Result<(), Value> {
        self.reconcile_finished();
        if self.running_count() >= self.max_running_jobs {
            let active_list = self.format_running_jobs_list();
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

    /// 将超时未结束的前景 `bash` 无缝移交为运行中的后台任务；若已达并发上限则原样退回句柄与运行中任务清单供调用方降级树杀。
    pub(crate) fn promote_running_bash(
        &mut self,
        promoted: PromotedBashJob,
    ) -> Result<String, (Child, JobGuard, String)> {
        self.reconcile_finished();
        if self.running_count() >= self.max_running_jobs {
            let running_summary = self.format_running_jobs_list();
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

    /// 登记一条无运行进程的只读已完成归档（如 bash 大输出落盘），供模型用 `job_output` 分段回查。
    pub fn register_readonly_archive(
        &mut self,
        sink: Arc<Mutex<OutputSink>>,
        exit_code: Option<i32>,
        terminated_reason: Option<String>,
        elapsed_ms: u64,
        command_summary: String,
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

    /// 生成当前运行中与近期已完成任务的精简概览（运行中排前，同类按 id 倒序）。
    /// 当传入非空 `scope` 时，仅列出 `job.scope == req.scope` 的任务；未传时保持原有行为（列出全部）。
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
                        "cwd": job.cwd,
                        "scope": job.scope,
                        "session_id": job.session_id,
                    }),
                )
            })
            .collect();
        // 运行中排前，同类按 id 倒序（最新任务在前）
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

    /// 读取任务输出（测试便捷入口；生产路径走 `handle_output` 在等待前释放注册表锁）。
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

    /// 终止单个后台任务（测试直调独立注册表时使用；生产入口请走锁外树杀的 `handle_kill`）。
    #[cfg(test)]
    pub fn kill(&mut self, request: &JobKillRequest) -> Value {
        let job = match self.resolve_job(Some(request.id), &request.job_id, request.scope.as_deref()) {
            Ok(job) => job,
            Err(response) => return response,
        };
        terminate_single_job(&job, request)
    }

    /// 只读快照当前仍在运行的任务列表，供关停路径释放注册表锁后再执行同步树杀。
    fn snapshot_running_jobs(&self) -> Vec<Arc<Job>> {
        self.jobs
            .values()
            .filter(|job| matches!(*job.state.lock().expect("任务状态锁不应中毒"), JobState::Running))
            .cloned()
            .collect()
    }

    /// 服务退出清理：终止所有还在跑的后台任务，不留孤儿进程。
    /// Windows 下即便这一步没跑到（执行器被硬杀），job 句柄随进程关闭也会杀树。
    #[cfg(test)]
    pub fn kill_all_running(&mut self) {
        for job in self.snapshot_running_jobs() {
            job.terminate_tree();
        }
    }

    /// 解析 job_id 并取出任务：output 与 kill 共用，保证错误形状完全一致。
    /// 格式错误与「不存在」是两类错误，分别照旧给出原来的文案；
    /// 当请求传了 `scope` 且与目标任务所属 `scope` 不匹配时拒绝访问，防止跨工作目标误查/误杀。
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

    /// 把已退出的任务登记进 finished 队列，并淘汰超出上限的最早记录，
    /// 释放句柄与缓冲，长时间运行不累积内存。
    /// 按 id 数序（即启动顺序）入队，保证淘汰的确实是最早的任务。
    pub(super) fn reconcile_finished(&mut self) {
        for job_id in 1..=self.next_id {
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

/// 进程级唯一注册表：由双车道并发访问，仅在查询/登记状态时短暂持锁。
static JOB_REGISTRY: OnceLock<Mutex<JobRegistry>> = OnceLock::new();

pub fn registry() -> &'static Mutex<JobRegistry> {
    JOB_REGISTRY.get_or_init(|| Mutex::new(JobRegistry::new()))
}

/// 关停期无锁树杀：仅在快照运行中任务列表时短暂持有注册表锁，释放锁后再逐个执行同步树杀，
/// 避免 Unix 200ms SIGTERM 宽限期或 Windows taskkill 阻塞正在收尾的 bash / job_kill。
pub fn kill_all_running_jobs() {
    let running = registry()
        .lock()
        .expect("任务注册表锁不应中毒")
        .snapshot_running_jobs();
    for job in running {
        job.terminate_tree();
    }
}

