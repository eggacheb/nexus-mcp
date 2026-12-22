use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::jobs::{
    JobOutputRequest, JobRegistry, handle_kill, handle_output, handle_start, redact_command,
    redact_command_summary,
};
use super::{kill_request, output_request, spawn_lock, start_request, wait_exited};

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
        tail_only: false,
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
        tail_only: false,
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
        tail_only: false,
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
            let _ = handle_kill(&kill_request(&self.0));
        }
    }

    let _guard = spawn_lock();
    let started = handle_start(&start_request("sleep 10", 4096));
    let job_id = started["job_id"].as_str().unwrap().to_string();
    let _cleanup = KillOnDrop(job_id.clone());

    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel_trigger = std::sync::Arc::clone(&cancel);
    let trigger = thread::spawn(move || {
        thread::sleep(Duration::from_millis(60));
        cancel_trigger.store(true, std::sync::atomic::Ordering::Release);
    });

    let started_wait = Instant::now();
    let resp = handle_output(
        &JobOutputRequest {
            id: 99,
            job_id: Some(job_id.clone()),
            offset: Some(0),
            max_output_bytes: 4096,
            wait_ms: Some(5_000),
            wait_for_exit: true,
            tail_only: false,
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
    let s1 = redact_command_summary("TOKEN=super-secret-value   sleep\n3");
    assert!(!s1.contains("super-secret-value"));
    assert!(s1.contains("TOKEN=[REDACTED]"));
    assert!(s1.contains("sleep 3"));

    let s2 = redact_command_summary("curl -H 'Authorization: Bearer tok_xyz_999' https://example.com");
    assert!(!s2.to_ascii_lowercase().contains("authorization"));
    assert!(!s2.contains("tok_xyz_999"));
    assert!(s2.contains("[REDACTED]"));

    let s_flags = redact_command_summary("cli --token sec_flag_1 --password sec_pwd_2 -u admin:pass3");
    assert!(!s_flags.contains("sec_flag_1"));
    assert!(!s_flags.contains("sec_pwd_2"));
    assert!(!s_flags.contains("admin:pass3"));

    let s_url = redact_command_summary("curl https://alice:secret4@example.com/api");
    assert!(!s_url.contains("alice:secret4"));
    assert!(s_url.contains("https://[REDACTED]@example.com/api"));

    // 路径中的 @ 不属于 authority 凭证段，不应被误脱敏
    let s_url_path_at = redact_command_summary("curl https://example.com/u/a@b");
    assert_eq!(s_url_path_at, "curl https://example.com/u/a@b");

    let long_cmd = "echo ".to_string() + &"a".repeat(120);
    let s3 = redact_command_summary(&long_cmd);
    assert!(s3.ends_with("..."));
    assert!(s3.chars().count() <= 83);

    // 完整命令脱敏：保留多行缩进与完整长度（>80 字符不截断），同时遮蔽敏感凭据
    let multiline = format!(
        "API_KEY=sk-live-999 \\\n  curl --token=tok_abc \\\n    {} \\\n    && echo {}",
        concat!("https:", "//bob:pwd@local.test/v1"),
        "x".repeat(200)
    );
    let full = redact_command(&multiline);
    assert!(!full.contains("sk-live-999"));
    assert!(!full.contains("tok_abc"));
    assert!(!full.contains("bob:pwd"));
    assert!(full.contains("API_KEY=[REDACTED]"));
    assert!(full.contains("--token=[REDACTED]"));
    assert!(full.contains(concat!("https:", "//[REDACTED]@local.test/v1")));
    assert!(full.contains("\n  curl"), "应保留原始换行与 2 空格缩进: {full}");
    assert!(full.contains(&"x".repeat(200)), "200 字符参数不应被截断");

    // seed_sequence 保证重启后新任务序号单调递增不撞号
    let mut seeded = JobRegistry::new_in_memory();
    seeded.seed_sequence(40);
    let sink = std::sync::Arc::new(std::sync::Mutex::new(
        crate::output_store::OutputSink::new(1024, None),
    ));
    let jid = seeded.register_readonly_archive(
        sink,
        Some(0),
        None,
        5,
        "echo hi".into(),
        "echo hi".into(),
        None,
    );
    assert_eq!(jid, "job-41");
}

#[test]
fn tail_only_waits_for_new_progress_and_slices_utf8_tail_across_memory_and_spill() {
    let _guard = spawn_lock();
    let mut reg = JobRegistry::new_in_memory();

    // 1) tail_only=true && wait_for_exit=false 以当前 total_bytes 为基准等待新增输出，不因已有历史字节秒回
    let start_wait = reg.start(&start_request(
        "echo head-ready; sleep 0.35; echo tail-arrived; sleep 2",
        12_000,
    ));
    let jid_wait = start_wait["job_id"].as_str().unwrap().to_string();
    let wait_ready_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let probe = reg.output(&output_request(&jid_wait, Some(0), 4096));
        if probe["output"].as_str().unwrap_or("").contains("head-ready") {
            break;
        }
        assert!(Instant::now() < wait_ready_deadline, "head-ready 未按时出现");
        thread::sleep(Duration::from_millis(20));
    }

    let t_poll = Instant::now();
    let tail_live_req: JobOutputRequest = serde_json::from_value(serde_json::json!({
        "id": 201,
        "job_id": jid_wait,
        "max_output_bytes": 65536,
        "wait_ms": 3000,
        "wait_for_exit": false,
        "tail_only": true
    }))
    .unwrap();
    let tail_live = reg.output(&tail_live_req);
    let poll_elapsed = t_poll.elapsed();
    reg.kill(&kill_request(tail_live_req.job_id.as_deref().unwrap()));
    assert!(
        poll_elapsed >= Duration::from_millis(180),
        "tail_only=true && wait_for_exit=false 已有历史输出时也应等待新输出，实际耗时 {poll_elapsed:?}"
    );
    assert!(
        tail_live["output"].as_str().unwrap_or("").contains("tail-arrived"),
        "唤醒后尾窗应包含新增输出 tail-arrived: {tail_live}"
    );

    // 2) 内存 HeadTailBuffer（缓冲 12000 -> head 6000 + tail 6000，无省略）产出约 10KB 多字节中文，8192 尾窗跨头尾拼接且严守 UTF-8 字符边界
    let big_cn = format!("HEAD_ONLY_{}{}", "汉".repeat(3400), "TAIL_END");
    let mut mem_sink = crate::output_store::OutputSink::new(12_000, None);
    mem_sink.push_chunk(big_cn.as_bytes());
    let jid_mem = reg.register_readonly_archive(
        std::sync::Arc::new(std::sync::Mutex::new(mem_sink)),
        Some(0),
        None,
        12,
        "cn-mem".into(),
        "cn-mem".into(),
        None,
    );
    let mem_tail_req: JobOutputRequest = serde_json::from_value(serde_json::json!({
        "id": 202,
        "job_id": jid_mem,
        "max_output_bytes": 65536,
        "wait_ms": 0,
        "tail_only": true
    }))
    .unwrap();
    let mem_tail = reg.output(&mem_tail_req);
    let mem_out = mem_tail["output"].as_str().unwrap();
    assert_eq!(mem_tail["total_bytes"].as_u64(), Some(big_cn.len() as u64));
    assert!(
        mem_out.len() <= 8_192 && mem_out.len() >= 8_190,
        "尾窗字节长度应紧贴 8192 UTF-8 边界，实际 {}",
        mem_out.len()
    );
    assert!(!mem_out.contains("HEAD_ONLY"));
    assert!(mem_out.starts_with('汉') && mem_out.ends_with("TAIL_END"));
    assert!(!mem_out.contains('\u{FFFD}'));
    assert_eq!(mem_tail["next_offset"].as_u64(), Some(big_cn.len() as u64));

    // 3) 落盘模式（spill file）截取末尾 <= 8192 字节，空输出与短输出正常返回，且尾窗全为 1~3 字节损坏 UTF-8 续字节时退化为空串
    let spill_dir = std::env::temp_dir().join(format!(
        "nexus-job-tail-spill-{}-{}",
        std::process::id(),
        crate::jobs::now_epoch_ms()
    ));
    std::fs::create_dir_all(&spill_dir).unwrap();
    let mut spill_sink = crate::output_store::OutputSink::new(512, Some(&spill_dir));
    spill_sink.push_chunk(big_cn.as_bytes());
    let jid_spill = reg.register_readonly_archive(
        std::sync::Arc::new(std::sync::Mutex::new(spill_sink)),
        Some(0),
        None,
        15,
        "cn-spill".into(),
        "cn-spill".into(),
        None,
    );
    let spill_tail = reg.output(
        &serde_json::from_value(serde_json::json!({
            "id": 203,
            "job_id": jid_spill,
            "max_output_bytes": 65536,
            "tail_only": true
        }))
        .unwrap(),
    );
    let spill_out = spill_tail["output"].as_str().unwrap();
    assert_eq!(spill_out, mem_out, "落盘尾窗与跨头尾内存尾窗结果应完全一致");
    assert_eq!(spill_tail["next_offset"].as_u64(), Some(big_cn.len() as u64));

    let empty_sink = crate::output_store::OutputSink::new(512, Some(&spill_dir));
    let jid_empty = reg.register_readonly_archive(
        std::sync::Arc::new(std::sync::Mutex::new(empty_sink)),
        Some(0),
        None,
        1,
        "empty".into(),
        "empty".into(),
        None,
    );
    let empty_tail = reg.output(
        &serde_json::from_value(serde_json::json!({
            "id": 204,
            "job_id": jid_empty,
            "tail_only": true
        }))
        .unwrap(),
    );
    assert_eq!(empty_tail["output"].as_str(), Some(""));
    assert_eq!(empty_tail["total_bytes"].as_u64(), Some(0));
    assert_eq!(empty_tail["next_offset"].as_u64(), Some(0));

    let mut corrupt_sink = crate::output_store::OutputSink::new(512, Some(&spill_dir));
    corrupt_sink.push_chunk(&[0x80, 0xBF, 0x80]);
    let jid_corrupt = reg.register_readonly_archive(
        std::sync::Arc::new(std::sync::Mutex::new(corrupt_sink)),
        Some(0),
        None,
        1,
        "corrupt".into(),
        "corrupt".into(),
        None,
    );
    let corrupt_tail = reg.output(
        &serde_json::from_value(serde_json::json!({
            "id": 205,
            "job_id": jid_corrupt,
            "tail_only": true
        }))
        .unwrap(),
    );
    assert_eq!(corrupt_tail["total_bytes"].as_u64(), Some(3));
    assert_eq!(
        corrupt_tail["output"].as_str(),
        Some(""),
        "尾窗全为 1~3 字节损坏 UTF-8 续字节时应推进至末尾并安全退化为空串"
    );
    assert_eq!(corrupt_tail["next_offset"].as_u64(), Some(3));

    // 大量非法单字节（0xFF -> U+FFFD 三字节）解码膨胀后仍严格封顶 <= 8192 UTF-8 字节
    let mut lossy_sink = crate::output_store::OutputSink::new(512, Some(&spill_dir));
    lossy_sink.push_chunk(&vec![0xFF; 8_193]);
    let jid_lossy = reg.register_readonly_archive(
        std::sync::Arc::new(std::sync::Mutex::new(lossy_sink)),
        Some(0),
        None,
        1,
        "lossy".into(),
        "lossy".into(),
        None,
    );
    let lossy_tail = reg.output(
        &serde_json::from_value(serde_json::json!({
            "id": 206,
            "job_id": jid_lossy,
            "tail_only": true
        }))
        .unwrap(),
    );
    let lossy_len = lossy_tail["output"].as_str().unwrap().len();
    assert!(lossy_len <= 8_192 && lossy_len > 0, "U+FFFD 膨胀后仍须 <= 8192: {lossy_len}");

    drop(reg);
    let _ = std::fs::remove_dir_all(&spill_dir);
}
