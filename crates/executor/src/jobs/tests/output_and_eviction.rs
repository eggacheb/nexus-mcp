use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::jobs::JobRegistry;
use super::{output_request, read_to_end, spawn_lock, start_request, wait_exited};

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
