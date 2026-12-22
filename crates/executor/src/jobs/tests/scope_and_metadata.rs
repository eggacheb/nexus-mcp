use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::jobs::{JobKillRequest, JobOutputRequest, JobRegistry, JobStartRequest, handle_kill};
use super::{
    kill_request, kill_request_with_scope, output_request_with_scope, spawn_lock,
    start_request_with_scope, test_shell, wait_exited,
};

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
            let _ = handle_kill(&kill_request(&self.0));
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
        "echo archived --full".into(),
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
            tail_only: false,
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
