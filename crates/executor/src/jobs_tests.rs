//! job_start / job_output / job_kill 注册表级测试。每个测试用独立 JobRegistry，
//! 与全局注册表（handle_request 路径）互不干扰；需要 Git Bash。

use crate::jobs::{JobKillRequest, JobOutputRequest, JobRegistry, JobStartRequest};
use crate::shell_ops::ShellSpec;
use serde_json::Value;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

/// 真实 spawn bash 的测试（jobs_tests 与 main_tests）共享本锁串行执行，
/// 避免 cargo 默认并行跑测试把 Windows 进程创建压满、拖垮时序断言。
static SPAWN_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

pub(crate) fn spawn_lock() -> std::sync::MutexGuard<'static, ()> {
    SPAWN_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(windows)]
pub(crate) fn find_windows_git_bash() -> Option<String> {
    if let Ok(override_path) = std::env::var("NEXUS_GIT_BASH") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            return Path::new(trimmed).exists().then(|| trimmed.to_string());
        }
    }
    let default_path = Path::new(r"C:\Program Files\Git\bin\bash.exe");
    if default_path.exists() {
        return Some(default_path.to_string_lossy().into_owned());
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            if dir.join("git.exe").exists() {
                for candidate in [
                    dir.join("bash.exe"),
                    dir.join("..").join("bin").join("bash.exe"),
                    dir.join("..").join("..").join("bin").join("bash.exe"),
                    dir.join("..").join("usr").join("bin").join("bash.exe"),
                ] {
                    if candidate.exists() {
                        return Some(candidate.to_string_lossy().into_owned());
                    }
                }
            }
            let lower = dir.to_string_lossy().replace('/', "\\").to_lowercase();
            if !lower.contains(r"\windows\system32") && !lower.contains(r"\windows\syswow64") {
                let direct = dir.join("bash.exe");
                if direct.exists() {
                    return Some(direct.to_string_lossy().into_owned());
                }
            }
        }
    }
    None
}

fn test_shell() -> (&'static str, String) {
    #[cfg(windows)]
    {
        let path = find_windows_git_bash()
            .expect("本测试需要 Git Bash（未在默认路径或 PATH 中找到，可设置 NEXUS_GIT_BASH）");
        ("git-bash", path)
    }
    #[cfg(not(windows))]
    {
        for (kind, path) in [("zsh", "/bin/zsh"), ("bash", "/bin/bash")] {
            if Path::new(path).exists() {
                return (kind, path.into());
            }
        }
        panic!("本测试需要 /bin/zsh 或 /bin/bash");
    }
}

fn start_request(command: &str, max_output_bytes: u64) -> JobStartRequest {
    start_request_with_scope(command, max_output_bytes, None)
}

fn start_request_with_scope(
    command: &str,
    max_output_bytes: u64,
    scope: Option<&str>,
) -> JobStartRequest {
    let (kind, program) = test_shell();
    JobStartRequest {
        id: 1,
        command: command.into(),
        root: env!("CARGO_MANIFEST_DIR").into(),
        cwd: env!("CARGO_MANIFEST_DIR").into(),
        max_output_bytes,
        shell: ShellSpec {
            kind: kind.into(),
            program,
        },
        policy: None,
        scope: scope.map(String::from),
        session_id: None,
    }
}

fn output_request(job_id: &str, offset: Option<u64>, max_output_bytes: u64) -> JobOutputRequest {
    output_request_with_scope(Some(job_id), offset, max_output_bytes, None)
}

fn output_request_with_scope(
    job_id: Option<&str>,
    offset: Option<u64>,
    max_output_bytes: u64,
    scope: Option<&str>,
) -> JobOutputRequest {
    JobOutputRequest {
        id: 2,
        job_id: job_id.map(String::from),
        offset,
        max_output_bytes,
        wait_ms: None,
        wait_for_exit: false,
        scope: scope.map(String::from),
    }
}

fn kill_request(job_id: &str) -> JobKillRequest {
    kill_request_with_scope(job_id, None)
}

fn kill_request_with_scope(job_id: &str, scope: Option<&str>) -> JobKillRequest {
    JobKillRequest {
        id: 3,
        job_id: job_id.into(),
        scope: scope.map(String::from),
    }
}

/// 轮询直到任务退出，返回最后的 job_output 响应
fn wait_exited(registry: &mut JobRegistry, job_id: &str, max_bytes: u64, timeout_ms: u64) -> Value {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        let response = registry.output(&output_request(job_id, None, max_bytes));
        if response["status"] == "exited" {
            return response;
        }
        assert!(
            Instant::now() < deadline,
            "任务在 {timeout_ms}ms 内没有退出: {response}"
        );
        thread::sleep(Duration::from_millis(30));
    }
}

/// 从 job_output 文本推进 next_offset 直到读完（含省略标注跳转），返回非空页文本
fn read_to_end(registry: &mut JobRegistry, job_id: &str, max_bytes: u64) -> Vec<String> {
    let mut pages = Vec::new();
    let mut offset = 0u64;
    for _ in 0..8 {
        let response = registry.output(&output_request(job_id, Some(offset), max_bytes));
        assert_eq!(response["ok"], Value::Bool(true));
        let next = response["next_offset"].as_u64().expect("next_offset");
        let text = response["output"].as_str().expect("output").to_string();
        let no_progress = next == offset;
        if !no_progress || !text.is_empty() {
            pages.push(text);
        }
        if no_progress {
            break;
        }
        offset = next;
    }
    pages
}

#[test]
fn unknown_job_id_is_a_clear_error() {
    let mut registry = JobRegistry::new();
    let response = registry.output(&output_request("job-99999", None, 4096));
    assert_eq!(response["ok"], Value::Bool(false));
    let error = response["error"].as_str().unwrap();
    assert!(error.contains("不存在"), "报错要指明不存在: {error}");
    assert!(error.contains("job-99999"), "报错要带上原始 id: {error}");
}

#[test]
fn malformed_job_id_is_a_clear_error() {
    let mut registry = JobRegistry::new();
    let response = registry.output(&output_request("not-a-job", None, 4096));
    assert_eq!(response["ok"], Value::Bool(false));
    assert!(response["error"].as_str().unwrap().contains("格式"));
}

#[test]
fn start_returns_unique_ids_without_waiting_for_command() {
    let _guard = spawn_lock();
    let mut registry = JobRegistry::new();
    let started = Instant::now();
    let first = registry.start(&start_request("echo quick-a", 4096));
    let second = registry.start(&start_request("echo quick-b", 4096));
    let elapsed = started.elapsed();
    // 严格 200ms 由 TS 层端到端断言（MCP 客户端实测 ~100ms）；这里在 cargo
    // 并行测试负载下只验证「不等命令结束」，预算放宽到 1s
    assert!(elapsed < Duration::from_millis(1_000), "两次启动共耗时 {elapsed:?}");
    assert_eq!(first["ok"], Value::Bool(true));
    assert_eq!(second["ok"], Value::Bool(true));
    let first_id = first["job_id"].as_str().unwrap();
    let second_id = second["job_id"].as_str().unwrap();
    assert_ne!(first_id, second_id, "连续启动的 id 不能冲突");
    assert!(first_id.starts_with("job-") && second_id.starts_with("job-"));
}

#[test]
fn output_reports_running_then_exit_code() {
    let _guard = spawn_lock();
    let mut registry = JobRegistry::new();
    let start = registry.start(&start_request("sleep 0.2; echo marker-final", 4096));
    let job_id = start["job_id"].as_str().unwrap().to_string();
    let response = registry.output(&output_request(&job_id, None, 4096));
    assert_eq!(response["ok"], Value::Bool(true));
    assert_eq!(response["status"], "running");
    assert_eq!(response["exit_code"], Value::Null);

    let final_response = wait_exited(&mut registry, &job_id, 4096, 10_000);
    assert_eq!(final_response["exit_code"], 0);
    assert!(final_response["output"].as_str().unwrap().contains("marker-final"));
}

#[test]
fn incremental_reads_do_not_repeat_content() {
    let _guard = spawn_lock();
    let mut registry = JobRegistry::new();
    let command = "echo chunk-1; sleep 0.5; echo chunk-2; sleep 0.5; echo chunk-3";
    let start = registry.start(&start_request(command, 4096));
    let job_id = start["job_id"].as_str().unwrap().to_string();

    // 等第一段输出出现
    let deadline = Instant::now() + Duration::from_secs(5);
    let (mut response, first_text) = loop {
        let response = registry.output(&output_request(&job_id, None, 4096));
        let text = response["output"].as_str().unwrap().to_string();
        if text.contains("chunk-1") {
            break (response, text);
        }
        assert!(Instant::now() < deadline, "第一段输出迟迟没出现");
        thread::sleep(Duration::from_millis(30));
    };
    assert!(first_text.contains("chunk-1"));
    assert!(!first_text.contains("chunk-2"));
    let mut offset = response["next_offset"].as_u64().unwrap();

    // 第二段：轮询到新输出出现，从上次偏移继续，不重复 chunk-1
    let poll_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        thread::sleep(Duration::from_millis(30));
        response = registry.output(&output_request(&job_id, Some(offset), 4096));
        let second_text = response["output"].as_str().unwrap();
        if !second_text.is_empty() {
            assert!(second_text.contains("chunk-2"), "实际: {second_text}");
            assert!(!second_text.contains("chunk-1"), "增量读不能重复旧内容");
            break;
        }
        assert!(Instant::now() < poll_deadline, "第二段输出迟迟没出现");
    }
    offset = response["next_offset"].as_u64().unwrap();

    // 第三段同理
    loop {
        thread::sleep(Duration::from_millis(30));
        response = registry.output(&output_request(&job_id, Some(offset), 4096));
        let third_text = response["output"].as_str().unwrap();
        if !third_text.is_empty() {
            assert!(third_text.contains("chunk-3"), "实际: {third_text}");
            assert!(!third_text.contains("chunk-2"), "增量读不能重复旧内容");
            break;
        }
        assert!(Instant::now() < poll_deadline, "第三段输出迟迟没出现");
    }

    let final_response = wait_exited(&mut registry, &job_id, 4096, 10_000);
    assert_eq!(final_response["exit_code"], 0);
}

#[test]
fn bounded_output_keeps_head_and_tail_with_marker() {
    let _guard = spawn_lock();
    let mut registry = JobRegistry::new_in_memory();
    // 约 108KB 输出，缓冲上限 4096（头尾各 2048）
    let start = registry.start(&start_request("seq 1 20000", 4096));
    let job_id = start["job_id"].as_str().unwrap().to_string();
    let final_response = wait_exited(&mut registry, &job_id, 4096, 15_000);
    assert_eq!(final_response["exit_code"], 0);
    assert!(final_response["omitted_bytes"].as_u64().unwrap() > 0);

    let pages = read_to_end(&mut registry, &job_id, 4096);
    // 第一页是头部：完整数字序列的开头，不带省略标注
    assert!(pages[0].starts_with("1\n"), "头部应从第 1 行开始");
    assert!(!pages[0].contains("已省略"));
    // 中间某页给出省略标注，最后一页是尾部
    assert!(
        pages.iter().any(|page| page.contains("已省略")),
        "必须有省略标注: {pages:?}"
    );
    assert!(pages.last().unwrap().contains("20000"), "尾部要保留最后输出");
}

#[test]
fn multibyte_output_stays_valid_across_read_boundaries() {
    let _guard = spawn_lock();
    let mut registry = JobRegistry::new_in_memory();
    let command = "for i in $(seq 1 300); do echo \"第${i}行中文输出测试\"; done";
    let start = registry.start(&start_request(command, 1024));
    let job_id = start["job_id"].as_str().unwrap().to_string();
    wait_exited(&mut registry, &job_id, 1024, 15_000);

    let pages = read_to_end(&mut registry, &job_id, 1024);
    let merged: String = pages.concat();
    assert!(!merged.contains('\u{FFFD}'), "多字节字符不能被读边界切碎");
    assert!(merged.contains("第1行"), "头部要保留首行");
    assert!(merged.contains("第300行"), "尾部要保留末行");
    // 页与页之间不重复、不跳跃：页数多于 1（内容量超过单次上限）
    assert!(pages.len() > 1, "内容应跨多页读取");
}

#[test]
fn multibyte_output_small_window_and_straddle_offset_never_corrupt() {
    let _guard = spawn_lock();
    let mut registry = JobRegistry::new();
    let start = registry.start(&start_request("printf '中文测试'", 1024));
    let job_id = start["job_id"].as_str().unwrap().to_string();
    wait_exited(&mut registry, &job_id, 1024, 10_000);

    // 1) 调用方从半字符 offset=1 起读且 max_output_bytes=4（skip=2 后仅剩 2 字节，小于 3 字节中文字符）
    let mut offset = 1u64;
    let mut straddle_text = String::new();
    for _ in 0..8 {
        let page = registry.output(&output_request(&job_id, Some(offset), 4));
        straddle_text.push_str(page["output"].as_str().unwrap());
        let next = page["next_offset"].as_u64().unwrap();
        let total = page["total_bytes"].as_u64().unwrap();
        assert!(next > offset, "next_offset 必须严格前进: {offset} -> {next}");
        offset = next;
        if offset >= total {
            break;
        }
    }
    assert_eq!(straddle_text, "文测试");
    assert!(!straddle_text.contains('\u{FFFD}'));

    // 2) 极小单次读取预算 max_output_bytes=2（小于单个 UTF-8 汉字字节数）也能完整无损读完
    let tiny_pages = read_to_end(&mut registry, &job_id, 2);
    let tiny_merged: String = tiny_pages.concat();
    assert_eq!(tiny_merged, "中文测试");
    assert!(!tiny_merged.contains('\u{FFFD}'));
}

#[test]
fn finished_jobs_are_evicted_to_bound_memory() {
    let _guard = spawn_lock();
    let mut registry = JobRegistry::new();
    let mut ids = Vec::new();
    // 分批（每批 16 个 < MAX_RUNNING_JOBS=32）启动并等待退出，避免 Apple Silicon 等快平台紧循环撞并发上限
    for batch_start in (0..60).step_by(16) {
        let batch_end = (batch_start + 16).min(60);
        let mut batch_ids = Vec::with_capacity(batch_end - batch_start);
        for index in batch_start..batch_end {
            let start = registry.start(&start_request(&format!("echo evict-{index}"), 4096));
            let id = start["job_id"]
                .as_str()
                .unwrap_or_else(|| panic!("start 应返回 job_id，实际: {start}"))
                .to_string();
            batch_ids.push(id.clone());
            ids.push(id);
        }
        for id in &batch_ids {
            wait_exited(&mut registry, id, 4096, 10_000);
        }
    }
    let last = ids.last().unwrap().clone();
    // 触发一次淘汰
    let _ = registry.output(&output_request(&last, None, 4096));
    // 最老的记录被淘汰：查不到；新记录还在
    let evicted = registry.output(&output_request(&ids[0], None, 4096));
    assert_eq!(evicted["ok"], Value::Bool(false));
    assert!(evicted["error"].as_str().unwrap().contains("不存在"));
    let kept = registry.output(&output_request(&last, None, 4096));
    assert_eq!(kept["ok"], Value::Bool(true));
    assert!(kept["output"].as_str().unwrap().contains("evict-59"));
}

#[test]
fn kill_all_running_terminates_jobs() {
    let _guard = spawn_lock();
    let mut registry = JobRegistry::new();
    let start = registry.start(&start_request("sleep 30", 4096));
    let job_id = start["job_id"].as_str().unwrap().to_string();
    let response = registry.output(&output_request(&job_id, None, 4096));
    assert_eq!(response["status"], "running");

    registry.kill_all_running();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let response = registry.output(&output_request(&job_id, None, 4096));
        if response["status"] == "exited" {
            // Windows taskkill /F 退出码非 0，Unix 信号终止为 null，关键是任务死了且非 0
            assert_ne!(
                response["exit_code"].as_i64(),
                Some(0),
                "被杀任务不应拿到 0 退出码: {response}"
            );
            break;
        }
        assert!(Instant::now() < deadline, "kill_all 后任务没有退出");
        thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn kill_running_job_returns_receipt_then_converges_to_exited() {
    let _guard = spawn_lock();
    let mut registry = JobRegistry::new();
    let start = registry.start(&start_request("echo keep-me; sleep 30", 4096));
    assert_eq!(start["ok"], Value::Bool(true));
    let job_id = start["job_id"].as_str().unwrap().to_string();

    // 等首段输出出现：确认任务确实在跑，输出缓冲里有既有内容
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let response = registry.output(&output_request(&job_id, None, 4096));
        assert_eq!(response["status"], "running");
        if response["output"].as_str().unwrap().contains("keep-me") {
            break;
        }
        assert!(Instant::now() < deadline, "首段输出迟迟没出现");
        thread::sleep(Duration::from_millis(30));
    }

    // 回执式：立刻返回 killed=true，status 仍是 running（退出确认靠后续轮询）
    let receipt = registry.kill(&kill_request(&job_id));
    assert_eq!(receipt["ok"], Value::Bool(true));
    assert_eq!(receipt["job_id"], job_id);
    assert_eq!(receipt["killed"], Value::Bool(true));
    assert_eq!(receipt["status"], "running");
    assert_eq!(receipt["exit_code"], Value::Null);

    // 监控线程收敛：任务死亡、退出码非 0（Unix 信号终止为 null），既有输出照旧可读
    let final_response = wait_exited(&mut registry, &job_id, 4096, 10_000);
    assert_ne!(
        final_response["exit_code"].as_i64(),
        Some(0),
        "被杀任务不应拿到 0 退出码: {final_response}"
    );
    assert!(
        final_response["output"].as_str().unwrap().contains("keep-me"),
        "杀后既有输出不能丢: {final_response}"
    );
}

#[test]
fn kill_finished_job_returns_recorded_exit_code() {
    let _guard = spawn_lock();
    let mut registry = JobRegistry::new();
    let start = registry.start(&start_request("echo done-already", 4096));
    let job_id = start["job_id"].as_str().unwrap().to_string();
    wait_exited(&mut registry, &job_id, 4096, 10_000);

    // 幂等：不报错，killed=false + 已记录退出码，模型能区分「本来结束了」
    let receipt = registry.kill(&kill_request(&job_id));
    assert_eq!(receipt["ok"], Value::Bool(true));
    assert_eq!(receipt["killed"], Value::Bool(false));
    assert_eq!(receipt["status"], "exited");
    assert_eq!(receipt["exit_code"], 0);
}

#[test]
fn kill_unknown_job_id_is_a_clear_error() {
    let mut registry = JobRegistry::new();
    let response = registry.kill(&kill_request("job-99999"));
    assert_eq!(response["ok"], Value::Bool(false));
    let error = response["error"].as_str().unwrap();
    assert!(error.contains("不存在"), "报错要指明不存在: {error}");
    assert!(error.contains("job-99999"), "报错要带上原始 id: {error}");
    // 与 job_output 同形状：只有 id/ok/error 三个字段
    assert_eq!(response["id"], 3);
}

#[test]
fn kill_malformed_job_id_is_a_clear_error() {
    let mut registry = JobRegistry::new();
    let response = registry.kill(&kill_request("not-a-job"));
    assert_eq!(response["ok"], Value::Bool(false));
    assert!(response["error"].as_str().unwrap().contains("格式"));
}

#[test]
fn wait_ms_returns_immediately_when_output_exists_and_wakes_on_exit() {
    let _guard = spawn_lock();
    let mut registry = JobRegistry::new();
    // 1) 已有输出时传 wait_ms 也应立刻返回（不空等 200ms 防抖或 5000ms 上限）
    let start1 = registry.start(&start_request("echo ready-now; sleep 10", 4096));
    let id1 = start1["job_id"].as_str().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let probe = registry.output(&output_request(&id1, Some(0), 4096));
        if probe["output"].as_str().unwrap_or("").contains("ready-now") {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let t0 = Instant::now();
    let immediate = registry.output(&JobOutputRequest {
        id: 10,
        job_id: Some(id1.clone()),
        offset: Some(0),
        max_output_bytes: 4096,
        wait_ms: Some(5_000),
        wait_for_exit: false,
        scope: None,
    });
    assert!(
        t0.elapsed() < Duration::from_millis(150),
        "已有新字节时不应进入防抖等待，实际耗时 {:?}",
        t0.elapsed()
    );
    assert!(immediate["output"].as_str().unwrap().contains("ready-now"));
    registry.kill(&kill_request(&id1));

    // 2) 尚无输出时进入等待，任务提前退出立即唤醒
    let start2 = registry.start(&start_request("sleep 0.25; echo wake-exit", 4096));
    let id2 = start2["job_id"].as_str().unwrap().to_string();
    let t1 = Instant::now();
    let woke = registry.output(&JobOutputRequest {
        id: 11,
        job_id: Some(id2),
        offset: Some(0),
        max_output_bytes: 4096,
        wait_ms: Some(5_000),
        wait_for_exit: false,
        scope: None,
    });
    assert_eq!(woke["status"], "exited");
    assert_eq!(woke["exit_code"], 0);
    assert!(woke["output"].as_str().unwrap().contains("wake-exit"));
    assert!(t1.elapsed() < Duration::from_secs(3));

    // 3) wait_for_exit=true 不被中途输出提前打断，等到任务退出后一次返回全量输出
    let start3 = registry.start(&start_request("echo part-1; sleep 0.5; echo part-2", 4096));
    let id3 = start3["job_id"].as_str().unwrap().to_string();
    let waited = registry.output(&JobOutputRequest {
        id: 12,
        job_id: Some(id3.clone()),
        offset: Some(0),
        max_output_bytes: 4096,
        wait_ms: Some(5_000),
        wait_for_exit: true,
        scope: None,
    });
    assert_eq!(waited["status"], "exited");
    assert_eq!(waited["exit_code"], 0);
    let out3 = waited["output"].as_str().unwrap();
    assert!(out3.contains("part-1") && out3.contains("part-2"));
    let elapsed3 = waited["elapsed_ms"]
        .as_u64()
        .expect("job_output 应返回 elapsed_ms");
    assert!(elapsed3 >= 400, "sleep 0.5 后 elapsed_ms 应 >= 400，实际 {elapsed3}");
    thread::sleep(Duration::from_millis(60));
    let reread = registry.output(&output_request(&id3, Some(0), 4096));
    assert_eq!(
        reread["elapsed_ms"].as_u64(),
        Some(elapsed3),
        "退出后 elapsed_ms 应冻结，不随时间继续增长"
    );
}

#[test]
fn wait_for_job_progress_wakes_immediately_on_cancel() {
    struct KillOnDrop(String);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = super::handle_kill(&kill_request(&self.0));
        }
    }

    let _guard = spawn_lock();
    let started = super::handle_start(&start_request("sleep 10", 4096));
    let job_id = started["job_id"].as_str().unwrap().to_string();
    let _cleanup = KillOnDrop(job_id.clone());

    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel_trigger = std::sync::Arc::clone(&cancel);
    let trigger = thread::spawn(move || {
        thread::sleep(Duration::from_millis(60));
        cancel_trigger.store(true, std::sync::atomic::Ordering::Release);
    });

    let started_wait = Instant::now();
    let resp = super::handle_output(
        &JobOutputRequest {
            id: 99,
            job_id: Some(job_id.clone()),
            offset: Some(0),
            max_output_bytes: 4096,
            wait_ms: Some(5_000),
            wait_for_exit: true,
            scope: None,
        },
        &cancel,
    );
    let elapsed = started_wait.elapsed();
    trigger.join().unwrap();

    assert_eq!(resp["ok"], true);
    assert_eq!(
        resp["status"], "running",
        "应由 cancel 令牌唤醒返回仍在运行状态，而非子进程异常提前退出"
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "cancel 置位后 wait_for_job_progress 应立即唤醒而不死等 5 秒，实际耗时 {elapsed:?}"
    );
}

#[test]
fn redact_command_summary_masks_secrets_and_authorization() {
    let s1 = super::redact_command_summary("TOKEN=super-secret-value   sleep\n3");
    assert!(!s1.contains("super-secret-value"));
    assert!(s1.contains("TOKEN=[REDACTED]"));
    assert!(s1.contains("sleep 3"));

    let s2 = super::redact_command_summary("curl -H 'Authorization: Bearer tok_xyz_999' https://example.com");
    assert!(!s2.to_ascii_lowercase().contains("authorization"));
    assert!(!s2.contains("tok_xyz_999"));
    assert!(s2.contains("[REDACTED]"));

    let s_flags = super::redact_command_summary("cli --token sec_flag_1 --password sec_pwd_2 -u admin:pass3");
    assert!(!s_flags.contains("sec_flag_1"));
    assert!(!s_flags.contains("sec_pwd_2"));
    assert!(!s_flags.contains("admin:pass3"));

    let s_url = super::redact_command_summary("curl https://alice:secret4@example.com/api");
    assert!(!s_url.contains("alice:secret4"));
    assert!(s_url.contains("https://[REDACTED]@example.com/api"));

    // 路径中的 @ 不属于 authority 凭证段，不应被误脱敏
    let s_url_path_at = super::redact_command_summary("curl https://example.com/u/a@b");
    assert_eq!(s_url_path_at, "curl https://example.com/u/a@b");

    let long_cmd = "echo ".to_string() + &"a".repeat(120);
    let s3 = super::redact_command_summary(&long_cmd);
    assert!(s3.ends_with("..."));
    assert!(s3.chars().count() <= 83);
}

#[test]
fn scope_overview_filters_running_and_finished_jobs_and_keeps_unscoped_compat() {
    let _guard = spawn_lock();
    let mut registry = JobRegistry::new_in_memory();

    let run_a = registry.start(&start_request_with_scope("sleep 30", 4096, Some("proj-a")));
    let run_a_id = run_a["job_id"].as_str().unwrap().to_string();
    let done_a = registry.start(&start_request_with_scope("echo done-a", 4096, Some("proj-a")));
    let done_a_id = done_a["job_id"].as_str().unwrap().to_string();
    let run_b = registry.start(&start_request_with_scope("sleep 30", 4096, Some("proj-b")));
    let run_b_id = run_b["job_id"].as_str().unwrap().to_string();
    let done_none = registry.start(&start_request_with_scope("echo done-none", 4096, None));
    let done_none_id = done_none["job_id"].as_str().unwrap().to_string();

    wait_exited(&mut registry, &done_a_id, 4096, 10_000);
    wait_exited(&mut registry, &done_none_id, 4096, 10_000);

    // 传入 scope=proj-a 时，只列出 proj-a 的运行中与已完成任务
    let overview_a = registry.output(&output_request_with_scope(None, None, 4096, Some("proj-a")));
    assert_eq!(overview_a["ok"], Value::Bool(true));
    assert_eq!(overview_a["mode"], "overview");
    assert_eq!(overview_a["running_count"], 1);
    let jobs_a: Vec<&str> = overview_a["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["job_id"].as_str().unwrap())
        .collect();
    assert_eq!(jobs_a, vec![run_a_id.as_str(), done_a_id.as_str()]);

    // 传入 scope=proj-b 时，只列出 proj-b 的运行中任务
    let overview_b = registry.output(&output_request_with_scope(None, None, 4096, Some("proj-b")));
    assert_eq!(overview_b["ok"], Value::Bool(true));
    assert_eq!(overview_b["running_count"], 1);
    let jobs_b: Vec<&str> = overview_b["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["job_id"].as_str().unwrap())
        .collect();
    assert_eq!(jobs_b, vec![run_b_id.as_str()]);

    // 传入不存在任务的 scope 时，返回空列表且 running_count=0
    let overview_c = registry.output(&output_request_with_scope(None, None, 4096, Some("proj-c")));
    assert_eq!(overview_c["ok"], Value::Bool(true));
    assert_eq!(overview_c["running_count"], 0);
    assert!(overview_c["jobs"].as_array().unwrap().is_empty());

    // 未传 scope 时保持向后兼容：列出全部 4 个任务，running_count=2
    let overview_all = registry.output(&output_request_with_scope(None, None, 4096, None));
    assert_eq!(overview_all["ok"], Value::Bool(true));
    assert_eq!(overview_all["running_count"], 2);
    assert_eq!(overview_all["jobs"].as_array().unwrap().len(), 4);

    registry.kill_all_running();
}

#[test]
fn scope_rejects_cross_target_output_and_kill_but_allows_matching_and_unscoped() {
    let _guard = spawn_lock();
    let mut registry = JobRegistry::new_in_memory();

    let start_a = registry.start(&start_request_with_scope(
        "echo scope-a-alive; sleep 30",
        4096,
        Some("proj-a"),
    ));
    let id_a = start_a["job_id"].as_str().unwrap().to_string();

    let start_unscoped = registry.start(&start_request_with_scope("echo no-scope", 4096, None));
    let id_unscoped = start_unscoped["job_id"].as_str().unwrap().to_string();
    wait_exited(&mut registry, &id_unscoped, 4096, 10_000);

    // 1) 跨 scope 查输出被拒绝
    let denied_output =
        registry.output(&output_request_with_scope(Some(&id_a), None, 4096, Some("proj-b")));
    assert_eq!(denied_output["ok"], Value::Bool(false));
    let err_out = denied_output["error"].as_str().unwrap();
    assert!(
        err_out.contains(&id_a) && (err_out.contains("不属于") || err_out.contains("作用域") || err_out.contains("工作目标")),
        "跨 scope job_output 报错应清晰说明归属不匹配: {err_out}"
    );

    // 2) 带 scope 查询无 scope 任务也被拒绝
    let denied_unscoped = registry.output(&output_request_with_scope(
        Some(&id_unscoped),
        None,
        4096,
        Some("proj-a"),
    ));
    assert_eq!(denied_unscoped["ok"], Value::Bool(false));

    // 3) 跨 scope kill 被拒绝，且不得误杀原任务
    let denied_kill = registry.kill(&kill_request_with_scope(&id_a, Some("proj-b")));
    assert_eq!(denied_kill["ok"], Value::Bool(false));
    let err_kill = denied_kill["error"].as_str().unwrap();
    assert!(
        err_kill.contains(&id_a) && (err_kill.contains("不属于") || err_kill.contains("作用域") || err_kill.contains("工作目标")),
        "跨 scope job_kill 报错应清晰说明归属不匹配: {err_kill}"
    );

    // 确认任务仍在运行，同 scope 与未传 scope 均可读取
    let same_scope_out =
        registry.output(&output_request_with_scope(Some(&id_a), None, 4096, Some("proj-a")));
    assert_eq!(same_scope_out["ok"], Value::Bool(true));
    assert_eq!(same_scope_out["status"], "running");

    let unscoped_out = registry.output(&output_request_with_scope(Some(&id_a), None, 4096, None));
    assert_eq!(unscoped_out["ok"], Value::Bool(true));

    // 4) 同 scope kill 正常终止任务
    let allowed_kill = registry.kill(&kill_request_with_scope(&id_a, Some("proj-a")));
    assert_eq!(allowed_kill["ok"], Value::Bool(true));
    assert_eq!(allowed_kill["killed"], Value::Bool(true));
    wait_exited(&mut registry, &id_a, 4096, 10_000);
}

#[test]
fn promoted_bash_job_inherits_scope_end_to_end() {
    struct KillOnDrop(String);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = super::handle_kill(&kill_request(&self.0));
        }
    }

    let _guard = spawn_lock();
    let (kind, program) = test_shell();
    let root = env!("CARGO_MANIFEST_DIR");
    let bash_req = serde_json::json!({
        "id": 101,
        "op": "bash",
        "command": "echo promoted-scoped; sleep 30",
        "root": root,
        "cwd": root,
        "timeout_ms": 150,
        "max_output_bytes": 4096,
        "shell": { "kind": kind, "program": program },
        "scope": "target-alpha"
    });
    let resp = crate::handle_request(&bash_req.to_string());
    assert_eq!(resp["ok"], Value::Bool(true), "bash 请求失败: {resp}");
    assert_eq!(resp["promoted_to_job"], Value::Bool(true), "应超时自动转后台: {resp}");
    let job_id = resp["job_id"].as_str().unwrap().to_string();
    let _cleanup = KillOnDrop(job_id.clone());

    // 跨 scope 查输出与终止均被拒绝
    let denied_out = crate::handle_request(
        &serde_json::json!({
            "id": 102,
            "op": "job_output",
            "job_id": job_id,
            "wait_ms": 0,
            "scope": "target-beta"
        })
        .to_string(),
    );
    assert_eq!(denied_out["ok"], Value::Bool(false));

    let denied_kill = crate::handle_request(
        &serde_json::json!({
            "id": 103,
            "op": "job_kill",
            "job_id": job_id,
            "scope": "target-beta"
        })
        .to_string(),
    );
    assert_eq!(denied_kill["ok"], Value::Bool(false));

    // target-beta 概览不可见，target-alpha 概览可见
    let beta_overview = crate::handle_request(
        &serde_json::json!({
            "id": 104,
            "op": "job_output",
            "scope": "target-beta"
        })
        .to_string(),
    );
    assert_eq!(beta_overview["ok"], Value::Bool(true));
    assert!(
        !beta_overview["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["job_id"].as_str() == Some(job_id.as_str()))
    );

    let alpha_overview = crate::handle_request(
        &serde_json::json!({
            "id": 105,
            "op": "job_output",
            "scope": "target-alpha"
        })
        .to_string(),
    );
    assert_eq!(alpha_overview["ok"], Value::Bool(true));
    assert!(
        alpha_overview["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["job_id"].as_str() == Some(job_id.as_str()))
    );

    // 同 scope 查输出与终止均成功
    let ok_out = crate::handle_request(
        &serde_json::json!({
            "id": 106,
            "op": "job_output",
            "job_id": job_id,
            "wait_ms": 0,
            "scope": "target-alpha"
        })
        .to_string(),
    );
    assert_eq!(ok_out["ok"], Value::Bool(true));

    let ok_kill = crate::handle_request(
        &serde_json::json!({
            "id": 107,
            "op": "job_kill",
            "job_id": job_id,
            "scope": "target-alpha"
        })
        .to_string(),
    );
    assert_eq!(ok_kill["ok"], Value::Bool(true));
    assert_eq!(ok_kill["killed"], Value::Bool(true));
}

#[test]
fn scope_field_is_optional_for_ipc_backward_compatibility() {
    let start_without: JobStartRequest = serde_json::from_value(serde_json::json!({
        "id": 1,
        "command": "echo hi",
        "root": ".",
        "max_output_bytes": 4096,
        "shell": { "kind": "bash", "program": "/bin/bash" }
    }))
    .expect("不带 scope 的 job_start 请求应可反序列化");
    assert_eq!(start_without.scope, None);

    let output_without: JobOutputRequest = serde_json::from_value(serde_json::json!({
        "id": 2
    }))
    .expect("不带 scope 的 job_output 请求应可反序列化");
    assert_eq!(output_without.scope, None);

    let kill_without: JobKillRequest = serde_json::from_value(serde_json::json!({
        "id": 3,
        "job_id": "job-1"
    }))
    .expect("不带 scope 的 job_kill 请求应可反序列化");
    assert_eq!(kill_without.scope, None);

    let bash_with: crate::shell_ops::BashRequest = serde_json::from_value(serde_json::json!({
        "id": 4,
        "command": "echo hi",
        "root": ".",
        "timeout_ms": 1000,
        "max_output_bytes": 4096,
        "shell": { "kind": "bash", "program": "/bin/bash" },
        "scope": "target-1"
    }))
    .expect("带 scope 的 bash 请求应可反序列化");
    assert_eq!(bash_with.scope.as_deref(), Some("target-1"));
}

#[test]
fn readonly_archive_inherits_scope_isolation() {
    let mut registry = JobRegistry::new_in_memory();
    let sink = std::sync::Arc::new(Mutex::new(crate::output_store::OutputSink::new(4096, None)));
    sink.lock().unwrap().push_chunk(b"archived-output\n");
    let job_id = registry.register_readonly_archive(
        sink,
        Some(0),
        None,
        12,
        "echo archived".into(),
        Some("proj-a".into()),
    );

    let denied = registry.output(&output_request_with_scope(
        Some(&job_id),
        Some(0),
        4096,
        Some("proj-b"),
    ));
    assert_eq!(denied["ok"], Value::Bool(false));

    let allowed = registry.output(&output_request_with_scope(
        Some(&job_id),
        Some(0),
        4096,
        Some("proj-a"),
    ));
    assert_eq!(allowed["ok"], Value::Bool(true));
    assert!(allowed["output"].as_str().unwrap().contains("archived-output"));

    let overview_b = registry.output(&output_request_with_scope(None, None, 4096, Some("proj-b")));
    assert!(overview_b["jobs"].as_array().unwrap().is_empty());

    let overview_a = registry.output(&output_request_with_scope(None, None, 4096, Some("proj-a")));
    assert_eq!(overview_a["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(
        overview_a["jobs"][0]["origin"].as_str(),
        Some("output_archive")
    );
}

#[test]
fn job_metadata_exposes_origin_pid_started_at_cwd_and_session_id() {
    let _guard = spawn_lock();
    let mut registry = JobRegistry::new_in_memory();
    let mut req = start_request_with_scope("echo meta-ok", 4096, Some("proj-meta"));
    req.session_id = Some("sid-subagent-42".into());

    let started = registry.start(&req);
    assert_eq!(started["ok"], Value::Bool(true));
    let job_id = started["job_id"].as_str().unwrap().to_string();

    let deadline = Instant::now() + Duration::from_secs(10);
    let detail = loop {
        let snap = registry.output(&JobOutputRequest {
            id: 2,
            job_id: Some(job_id.clone()),
            offset: Some(0),
            wait_ms: Some(200),
            wait_for_exit: true,
            max_output_bytes: 4096,
            scope: None,
        });
        if snap["status"].as_str() == Some("exited") || Instant::now() >= deadline {
            break snap;
        }
    };

    assert_eq!(detail["ok"], Value::Bool(true));
    assert_eq!(detail["origin"].as_str(), Some("job_start"));
    assert_eq!(detail["session_id"].as_str(), Some("sid-subagent-42"));
    assert_eq!(detail["scope"].as_str(), Some("proj-meta"));
    assert!(detail["pid"].as_u64().unwrap_or(0) > 0);
    assert!(detail["started_at_ms"].as_u64().unwrap_or(0) > 1_700_000_000_000);
    assert!(detail["cwd"].as_str().is_some_and(|s| !s.is_empty()));

    // 无 scope 的控制面概览应能看到完整元数据（供面板 /api/jobs 聚合）
    let overview = registry.output(&output_request_with_scope(None, None, 4096, None));
    let entry = overview["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["job_id"].as_str() == Some(job_id.as_str()))
        .expect("概览中应包含刚启动的后台任务");
    assert_eq!(entry["origin"].as_str(), Some("job_start"));
    assert_eq!(entry["session_id"].as_str(), Some("sid-subagent-42"));
    assert_eq!(entry["scope"].as_str(), Some("proj-meta"));
    assert!(entry["pid"].as_u64().unwrap_or(0) > 0);
    assert!(entry["started_at_ms"].as_u64().unwrap_or(0) > 1_700_000_000_000);
}
