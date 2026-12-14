//! 后台任务：`job_start` 立刻返回 id，进程与输出都由执行器内存管；
//! `job_output` 按字节偏移增量读有界缓冲，结束后可反复查询退出码。
//!
//! 进程事件模型对照 codex exec-server 的 `ExecProcess`/`ExecProcessEvent`/
//! `ProcessOutputChunk` 形状（见 docs/research/codex-reusable-parts.md §2.6），
//! 不引入那个 crate；输出缓冲复用票 03 搬进来的 `head-tail-buffer`。
//! Windows 侧树终止由 `win_job` 的 Job Object 加固。

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::output_store::{self, OutputSink};

/// job 输出缓冲与单次读取的缺省字节上限，与配置 maxOutputBytes 默认一致
const DEFAULT_JOB_MAX_OUTPUT_BYTES: u64 = 64 * 1024;
/// 运行中后台任务并发上限（只读已完成归档与已退出任务不计入此上限）
pub const MAX_RUNNING_JOBS: usize = 32;
/// 完成任务记录的保留上限；超出时从最早的开始淘汰，防止长时间运行累积内存
const MAX_FINISHED_JOBS: usize = 50;
/// 子进程退出后等输出泵收尾的宽限；等不到就不再等（泄漏的孙进程握着管道时
/// 不能一直卡住退出状态），残留输出会在记录淘汰或服务退出时随管道关闭补齐
const READER_GRACE_MS: u64 = 500;

/// job_output 短等待上限（30 秒，安全低于云端连接器 HTTP 超时）
const MAX_JOB_WAIT_MS: u64 = 30_000;
/// 运行中出现新输出后的合并防抖窗口，避免把刷屏日志拆成几十次零碎返回
const WAIT_DEBOUNCE_MS: u64 = 200;
/// 短等待轮询步长
const WAIT_POLL_MS: u64 = 20;

fn default_job_max_output_bytes() -> u64 {
    DEFAULT_JOB_MAX_OUTPUT_BYTES
}

/// policy 是命令闸门配置（config.json 的 commandPolicy），缺省时仅内置危险表生效。
#[derive(Deserialize)]
pub struct JobStartRequest {
    pub id: u64,
    pub command: String,
    pub root: String,
    #[serde(default)]
    pub cwd: String,
    pub max_output_bytes: u64,
    pub shell: crate::shell_ops::ShellSpec,
    #[serde(default)]
    pub policy: Option<crate::command_policy::CommandPolicySpec>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
}

pub(crate) fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 任务概览与上限报错中单条命令摘要的最大字符数
const MAX_COMMAND_SUMMARY_CHARS: usize = 80;

/// 按 AGENTS.md 脱敏规则清洗命令摘要：折叠空白、遮蔽敏感环境变量/参数值/Bearer/URL 内嵌凭证/Authorization，并截断到 80 字符。
pub(crate) fn redact_command_summary(command: &str) -> String {
    let mut tokens: Vec<String> = Vec::new();
    let mut redact_next = false;

    for raw in command.split_whitespace() {
        let lower = raw.to_ascii_lowercase();
        if lower.contains("authorization") {
            tokens.push("[REDACTED]".to_string());
            redact_next = true;
            continue;
        }
        let stripped = lower.trim_matches(|c: char| matches!(c, '"' | '\'' | ':' | ';'));
        if stripped == "bearer" {
            tokens.push(if redact_next {
                "[REDACTED]".to_string()
            } else {
                "Bearer".to_string()
            });
            redact_next = true;
            continue;
        }
        if redact_next {
            tokens.push("[REDACTED]".to_string());
            redact_next = false;
            continue;
        }
        if matches!(
            stripped,
            "--token"
                | "--password"
                | "--passwd"
                | "--secret"
                | "--api-key"
                | "--apikey"
                | "--access-token"
                | "--auth"
                | "--user"
                | "-u"
                | "-p"
        ) {
            tokens.push(raw.to_string());
            redact_next = true;
            continue;
        }
        if let Some(scheme_pos) = raw.find("://") {
            let after_scheme = &raw[scheme_pos + 3..];
            let authority_end = after_scheme
                .find(['/', '?', '#'])
                .unwrap_or(after_scheme.len());
            if let Some(at_pos) = after_scheme[..authority_end].find('@') {
                let prefix = &raw[..scheme_pos + 3];
                let host_rest = &after_scheme[at_pos + 1..];
                tokens.push(format!("{prefix}[REDACTED]@{host_rest}"));
                continue;
            }
        }
        if let Some(eq) = raw.find('=') {
            let key = &raw[..eq];
            let key_lower = key.to_ascii_lowercase();
            let is_sensitive_key = [
                "token",
                "password",
                "passwd",
                "secret",
                "key",
                "auth",
                "credential",
                "cookie",
            ]
            .iter()
            .any(|kw| key_lower.contains(kw));
            if is_sensitive_key {
                tokens.push(format!("{key}=[REDACTED]"));
                continue;
            }
        }
        tokens.push(raw.to_string());
    }

    let joined = tokens.join(" ");
    let mut chars = joined.chars();
    let mut summary: String = chars.by_ref().take(MAX_COMMAND_SUMMARY_CHARS).collect();
    if chars.next().is_some() {
        summary.push_str("...");
    }
    summary
}

fn format_elapsed_brief(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1_000.0)
    }
}

/// 规整可选作用域标识：去除首尾空白，空串视为未传 scope。
fn normalize_scope(scope: Option<&str>) -> Option<&str> {
    scope.map(str::trim).filter(|s| !s.is_empty())
}

#[derive(Deserialize)]
pub struct JobOutputRequest {
    pub id: u64,
    #[serde(default)]
    pub job_id: Option<String>,
    pub offset: Option<u64>,
    #[serde(default = "default_job_max_output_bytes")]
    pub max_output_bytes: u64,
    #[serde(default)]
    pub wait_ms: Option<u64>,
    #[serde(default)]
    pub wait_for_exit: bool,
    #[serde(default)]
    pub scope: Option<String>,
}

/// 终止不需要 force/graceful 开关：Windows 侧两侧保险都是硬杀，协议里没有软信号通道。
#[derive(Deserialize)]
pub struct JobKillRequest {
    pub id: u64,
    pub job_id: String,
    #[serde(default)]
    pub scope: Option<String>,
}

/// 任务状态。Running 期间子进程由监控线程盯着；Exited 后只留输出汇聚器、退出码与终止原因。
#[derive(Clone)]
enum JobState {
    Running,
    Exited {
        exit_code: Option<i32>,
        terminated_reason: Option<String>,
        elapsed_ms: u64,
    },
}

/// 任务记录。Arc 共享：注册表管生死，监控线程写状态，output() 读输出汇聚器。
struct Job {
    started_at: Instant,
    started_at_ms: u64,
    pid: Option<u32>,
    origin: &'static str,
    command_summary: String,
    cwd: Option<String>,
    scope: Option<String>,
    session_id: Option<String>,
    sink: Arc<Mutex<OutputSink>>,
    /// 运行中的子进程；只读已完成归档（如 bash 大输出落盘）为 None
    child: Mutex<Option<Child>>,
    /// 输出泵的完成信号（stdout/stderr 各一个），监控线程在宽限内等它们
    reader_done: Mutex<Vec<mpsc::Receiver<()>>>,
    state: Mutex<JobState>,
    /// 是否由 job_kill 主动树杀（用于在无退出码或树杀时明确标注 terminated_reason: "killed"）
    killed: AtomicBool,
    /// 平台受管进程树句柄（Windows JobObject / Unix 进程组 / 其他平台空占位）
    job_guard: JobGuard,
}

impl Job {
    /// 杀掉整棵进程树：Windows 优先走 TerminateJobObject；Unix 走独立进程组 killpg；
    /// 仅当句柄未建立或失败时才退回 kill_process_tree 兜底。
    fn terminate_tree(&self) {
        if terminate_job_guard(&self.job_guard) {
            return;
        }
        let Ok(mut guard) = self.child.lock() else {
            return;
        };
        if let Some(child) = guard.as_mut() {
            crate::shell_ops::kill_process_tree(child);
        }
    }
}

#[cfg(windows)]
pub(crate) type JobGuard = Option<crate::win_job::JobObject>;
#[cfg(unix)]
pub(crate) type JobGuard = Option<crate::unix_job::UnixProcessGroup>;
#[cfg(not(any(windows, unix)))]
pub(crate) type JobGuard = ();

#[cfg(windows)]
pub(crate) fn spawn_job_child(command: Command) -> std::io::Result<(Child, JobGuard)> {
    crate::win_job::JobObject::spawn_managed(command)
}

#[cfg(unix)]
pub(crate) fn spawn_job_child(command: Command) -> std::io::Result<(Child, JobGuard)> {
    crate::unix_job::UnixProcessGroup::spawn_managed(command)
}

#[cfg(not(any(windows, unix)))]
pub(crate) fn spawn_job_child(mut command: Command) -> std::io::Result<(Child, JobGuard)> {
    Ok((command.spawn()?, ()))
}

#[cfg(windows)]
pub(crate) fn terminate_job_guard(guard: &JobGuard) -> bool {
    guard.as_ref().is_some_and(|job| job.terminate())
}

#[cfg(unix)]
pub(crate) fn terminate_job_guard(guard: &JobGuard) -> bool {
    guard.as_ref().is_some_and(|pg| pg.terminate())
}

#[cfg(not(any(windows, unix)))]
pub(crate) fn terminate_job_guard(_guard: &JobGuard) -> bool {
    false
}

/// 读取运行中后台任务并发上限；测试可通过 `NEXUS_MAX_RUNNING_JOBS` 覆写以快速验证上限降级分支。
fn configured_max_running_jobs() -> usize {
    std::env::var("NEXUS_MAX_RUNNING_JOBS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(MAX_RUNNING_JOBS)
}

/// 任务注册表：由 `JOB_REGISTRY` 互斥锁保护，支持双车道并发访问与退出清理。
pub struct JobRegistry {
    next_id: u64,
    max_running_jobs: usize,
    output_dir: Option<PathBuf>,
    jobs: HashMap<u64, Arc<Job>>,
    /// 已退出任务的 id，按发现顺序排队，超出上限时从队首淘汰
    finished: VecDeque<u64>,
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

    fn check_running_capacity(&mut self, id: Option<u64>) -> Result<(), Value> {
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

    fn register_spawned_job(&mut self, req_id: u64, spawned: SpawnedJob) -> Value {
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
    fn resolve_job(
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
    fn reconcile_finished(&mut self) {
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

/// 并发安全的 job_start 入口：闸门校验、目录解析、Shell 构建（含登录 PATH 探测）与子进程 spawn 全部在锁外完成，
/// 仅在检查并发上限与登记任务表时短暂持有 `JOB_REGISTRY` 锁，避免阻塞 `control` 车道（ADR-0011）。
pub fn handle_start(request: &JobStartRequest) -> Value {
    let (command, resolved_cwd) = match prepare_job_command(request) {
        Ok(pair) => pair,
        Err(response) => return response,
    };
    let output_dir = {
        let mut reg = registry().lock().expect("任务注册表锁不应中毒");
        if let Err(response) = reg.check_running_capacity(Some(request.id)) {
            return response;
        }
        reg.output_dir.clone()
    };
    let mut spawned =
        match spawn_job_process(command, resolved_cwd, request, output_dir.as_deref()) {
            Ok(spawned) => spawned,
            Err(response) => return response,
        };
    let mut reg = registry().lock().expect("任务注册表锁不应中毒");
    if let Err(response) = reg.check_running_capacity(Some(request.id)) {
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

/// 并发安全的 job_kill 入口：仅在查找任务句柄时短暂持有注册表锁，释放锁后再执行同步进程树树杀，
/// 避免 Unix SIGTERM 200ms 宽限期或 Windows taskkill 阻塞其他车道请求（ADR-0011）。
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
    pub(crate) cwd: Option<String>,
    pub(crate) scope: Option<String>,
    pub(crate) session_id: Option<String>,
}

struct SpawnedJob {
    pid: u32,
    started_at_ms: u64,
    command_summary: String,
    cwd: String,
    scope: Option<String>,
    session_id: Option<String>,
    sink: Arc<Mutex<OutputSink>>,
    child: Child,
    reader_done: Vec<mpsc::Receiver<()>>,
    job_guard: JobGuard,
}

fn prepare_job_command(request: &JobStartRequest) -> Result<(Command, String), Value> {
    let id = Some(request.id);
    if let Some(response) = crate::command_policy::gate(
        request.policy.as_ref(),
        &request.command,
        &request.shell.kind,
        id,
    ) {
        return Err(response);
    }
    let work_dir = crate::sandbox::resolve_work_dir(&request.root, &request.cwd, id)?;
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

fn spawn_job_process(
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
        request.max_output_bytes.max(1) as usize,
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
        cwd: resolved_cwd,
        scope: normalize_scope(request.scope.as_deref()).map(String::from),
        session_id: normalize_scope(request.session_id.as_deref()).map(String::from),
        sink,
        child,
        reader_done: vec![stdout_rx, stderr_rx],
        job_guard,
    })
}

fn terminate_single_job(job: &Job, request: &JobKillRequest) -> Value {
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

/// 独立概览子函数：省略 job_id 时走 control 车道立刻返回当前运行中与近期已完成任务的精简概览。
fn list_jobs_overview(req_id: u64, scope: Option<&str>) -> Value {
    let mut reg = registry().lock().expect("任务注册表锁不应中毒");
    reg.snapshot_overview(req_id, scope)
}

/// 并发安全的 job_output 入口：省略 job_id 时直接分流至独立概览子函数；
/// 传入 job_id 时仅在查找任务时短暂持有注册表锁，等待阶段释放锁，
/// 避免带 `wait_ms` 的查询阻塞 `job_start` / `job_kill` / 无等待 `job_output`。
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

/// 当 `wait_ms > 0` 且任务仍在运行时短等待：
/// - 默认（`wait_for_exit = false`）：请求偏移处已有新字节立刻返回；否则等待新输出（约 200ms 合并防抖）或退出；
/// - `wait_for_exit = true`：忽略中途零碎输出，一直等到任务退出、取消令牌置位或 `wait_ms` 到期再返回。
fn wait_for_job_progress(job: &Job, request: &JobOutputRequest, cancel: &AtomicBool) {
    let wait_ms = request.wait_ms.unwrap_or(0).min(MAX_JOB_WAIT_MS);
    if wait_ms == 0 {
        return;
    }
    let requested_offset = request.offset.unwrap_or(0);
    // 非 wait_for_exit 模式下，请求偏移处已有可读新字节时立刻返回，不进入防抖或等待循环
    if !request.wait_for_exit
        && job.sink.lock().expect("输出缓冲锁不应中毒").total_bytes() > requested_offset
    {
        return;
    }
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
            if total_bytes > requested_offset {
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

fn snapshot_job_output(job: &Job, request: &JobOutputRequest, job_id_str: &str) -> Value {
    // 先读任务状态再拍输出快照：若已 Exited 则输出已最终落定，末尾残缺 UTF-8 序列不再挂起等待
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

    let max_bytes = request.max_output_bytes.max(1) as usize;
    let offset = request.offset.unwrap_or(0);
    let slice = job
        .sink
        .lock()
        .expect("输出缓冲锁不应中毒")
        .read_slice(offset, max_bytes, is_running);

    json!({
        "id": request.id, "ok": true,
        "job_id": job_id_str,
        "pid": job.pid,
        "origin": job.origin,
        "started_at_ms": job.started_at_ms,
        "command_summary": job.command_summary,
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

/// job_id 解析：接受 job_start 返回的 job-N，也容忍纯数字。
fn parse_job_id(raw: &str) -> Option<u64> {
    let text = raw.trim();
    let text = text.strip_prefix("job-").unwrap_or(text);
    text.parse::<u64>().ok()
}

/// 任务监控线程：轮询子进程退出 → 宽限内等输出泵收尾 → 标记最终状态。
fn monitor(job: Arc<Job>) {
    let raw_status = loop {
        thread::sleep(Duration::from_millis(crate::shell_ops::POLL_INTERVAL_MS));
        let Ok(mut guard) = job.child.lock() else {
            // 锁中毒说明注册表侧已经放弃这个任务，监控线程直接退出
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

    // 输出泵在子进程退出后很快收到 EOF 并发完成信号；宽限内收不到（泄漏的
    // 孙进程握着管道写端）就放弃等待，信号通道随 receiver 一起丢弃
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

#[cfg(test)]
#[path = "jobs_tests.rs"]
pub(crate) mod tests;
