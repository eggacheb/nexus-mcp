use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::jobs::tests::spawn_lock;
use crate::runtime::is_control_request;
use crate::shell_ops::{
    augment_unix_path, build_shell_command, extract_probed_path, has_pwsh_named_block,
    unix_utf8_lang_fallback, wrap_pwsh_command,
};
use crate::{handle_request, handle_request_with_cancel};

use super::{bash_line, temp_root, test_shell, test_shell_json};

#[test]
fn unknown_op_returns_error_with_id() {
    let line = json!({
        "id": 3,
        "op": "nope",
        "command": "echo hi",
        "cwd": env!("CARGO_MANIFEST_DIR"),
        "timeout_ms": 1000,
        "max_output_bytes": 1024,
        "shell": test_shell_json()
    })
    .to_string();
    let response = handle_request(&line);
    assert_eq!(response["id"], json!(3));
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("未知 op"));
}

#[test]
fn malformed_line_returns_parse_error() {
    let response = handle_request("这不是 JSON");
    assert_eq!(response["id"], Value::Null);
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("请求解析失败"));
}

#[test]
fn bash_echo_returns_output_and_exit_code() {
    let _guard = spawn_lock();
    let response = handle_request(&bash_line("echo cargo-executor-你好", 10_000, 64 * 1024));
    assert_eq!(response["ok"], json!(true));
    assert_eq!(response["exit_code"], json!(0));
    assert!(response["output"].as_str().unwrap().contains("cargo-executor-你好"));
}

#[test]
fn stderr_merged_and_nonzero_exit_code_preserved() {
    let _guard = spawn_lock();
    let response = handle_request(&bash_line("echo 出错 >&2; exit 3", 10_000, 64 * 1024));
    assert_eq!(response["ok"], json!(true));
    assert_eq!(response["exit_code"], json!(3));
    assert!(response["output"].as_str().unwrap().contains("出错"));
}

#[test]
fn timeout_kills_child_and_reports() {
    let _guard = spawn_lock();
    let started = Instant::now();
    // 显式传 kill_on_timeout: true：既留足启动 + 树杀开销，
    // 又明确证明 300ms 超时确实提前终止了子进程而非等到自然结束
    let (kind, program) = test_shell().expect("本测试需要可用 POSIX Shell（Windows 需 Git Bash）");
    let line = json!({
        "id": 7,
        "op": "bash",
        "command": "sleep 10",
        "root": env!("CARGO_MANIFEST_DIR"),
        "cwd": env!("CARGO_MANIFEST_DIR"),
        "timeout_ms": 300,
        "max_output_bytes": 64 * 1024,
        "kill_on_timeout": true,
        "shell": { "kind": kind, "program": program }
    })
    .to_string();
    let response = handle_request(&line);
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(5_000),
        "超时应提前终止 sleep 10，实际耗时 {elapsed:?}"
    );
    assert_eq!(response["timed_out"], json!(true));
    assert_eq!(response["terminated_reason"], json!("timeout"));
    assert_eq!(response["exit_code"], Value::Null);
}

#[test]
fn oversized_output_gets_omission_marker() {
    let _guard = spawn_lock();
    let response = handle_request(&bash_line("seq 1 5000", 10_000, 1000));
    assert_eq!(response["ok"], json!(true));
    assert!(response["output"].as_str().unwrap().contains("已省略"));
}

#[test]
fn missing_cwd_is_a_clean_error() {
    let missing_inside = Path::new(env!("CARGO_MANIFEST_DIR")).join("不存在的子目录");
    let line = json!({
        "id": 8,
        "op": "bash",
        "command": "echo hi",
        "root": env!("CARGO_MANIFEST_DIR"),
        "cwd": missing_inside.to_string_lossy(),
        "timeout_ms": 1000,
        "max_output_bytes": 1024,
        "shell": test_shell_json()
    })
    .to_string();
    let response = handle_request(&line);
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("执行目录"));

    let outside_cwd = if cfg!(windows) {
        r"X:\越界目录"
    } else {
        "/nexus-mcp-outside-never-exists"
    };
    let outside_line = json!({
        "id": 9,
        "op": "bash",
        "command": "echo hi",
        "root": env!("CARGO_MANIFEST_DIR"),
        "cwd": outside_cwd,
        "timeout_ms": 1000,
        "max_output_bytes": 1024,
        "shell": test_shell_json()
    })
    .to_string();
    let outside_resp = handle_request(&outside_line);
    assert_eq!(outside_resp["ok"], json!(false));
    assert!(outside_resp["error"].as_str().unwrap().contains("路径越界"));
}

#[test]
fn oversized_chinese_output_stays_valid_utf8() {
    let _guard = spawn_lock();
    let response = handle_request(&bash_line(
        "for i in $(seq 1 4000); do echo \"第${i}行\"; done",
        10_000,
        2048,
    ));
    let output = response["output"].as_str().unwrap();
    assert!(output.contains("已省略"));
    assert!(!output.contains('\u{FFFD}'));
}

#[test]
fn ping_replies_pong_with_id() {
    let response = handle_request(r#"{"id":5,"op":"ping"}"#);
    assert_eq!(response["id"], json!(5));
    assert_eq!(response["ok"], json!(true));
    assert_eq!(response["pong"], json!(true));
}

#[test]
fn render_output_fixes_utf8_boundaries_at_cut_points() {
    let mut sink = crate::output_store::OutputSink::new(8, None);
    // "中文输出" 共 12 字节（每个汉字 3 字节），预算 8：头部 4 字节切在 "文" 中间，
    // 尾部 4 字节切在 "输" 中间；渲染时两端各丢掉碎字节，不留替换字符
    sink.push_chunk("中文输出".as_bytes());
    let rendered = sink.render_preview();
    assert_eq!(rendered, "中\n... 已省略 4 字节 ...\n出");
}

#[test]
fn bash_request_wakes_and_terminates_immediately_on_cancel() {
    let _guard = spawn_lock();
    let root = temp_root("bash-cancel");
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let cancel_trigger = std::sync::Arc::clone(&cancel);
    let trigger = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(80));
        cancel_trigger.store(true, Ordering::Release);
    });

    let line = json!({
        "id": 77,
        "op": "bash",
        "command": "sleep 10",
        "root": root,
        "cwd": root,
        "timeout_ms": 10_000,
        "max_output_bytes": 4096,
        "shell": test_shell_json(),
    })
    .to_string();

    let started = std::time::Instant::now();
    let resp = handle_request_with_cancel(&line, &cancel);
    let elapsed = started.elapsed();
    trigger.join().unwrap();
    let _ = fs::remove_dir_all(&root);

    assert_eq!(resp["id"], json!(77));
    assert_eq!(resp["ok"], json!(true), "bash 取消路径应返回 ok=true，实际响应: {resp}");
    assert_eq!(resp["terminated_reason"], json!("executor_restarted"));
    assert!(
        elapsed < std::time::Duration::from_secs(3),
        "cancel 置位后 bash 应立即树杀退出而不等到 10 秒超时，实际耗时 {elapsed:?}"
    );
}


#[test]
fn lane_classification_routes_control_ops_separately_from_ordinary() {
    assert!(is_control_request(r#"{"id":1,"op":"ping"}"#));
    assert!(is_control_request(r#"{"id":2,"op":"job_kill","job_id":"job-1"}"#));
    assert!(is_control_request(r#"{"id":3,"op":"job_output"}"#));
    assert!(!is_control_request(r#"{"id":31,"op":"job_output","job_id":"job-1"}"#));
    assert!(is_control_request(r#"{"id":4,"op":"job_output","job_id":"job-1","wait_ms":0}"#));
    assert!(!is_control_request(r#"{"id":5,"op":"job_output","job_id":"job-1","wait_ms":5000}"#));
    assert!(!is_control_request(r#"{"id":6,"op":"bash","command":"echo hi"}"#));
    assert!(!is_control_request(r#"{"id":7,"op":"read","path":"a.txt"}"#));
}

#[test]
fn format_signal_reason_formats_known_and_unknown_unix_signals() {
    assert_eq!(crate::shell_ops::format_signal_reason(9), "137 (SIGKILL)");
    assert_eq!(crate::shell_ops::format_signal_reason(15), "143 (SIGTERM)");
    assert_eq!(crate::shell_ops::format_signal_reason(2), "130 (SIGINT)");
    assert_eq!(crate::shell_ops::format_signal_reason(99), "227 (SIG99)");
}

#[test]
fn pwsh_named_block_detection_and_wrapping() {
    // 直接顶层命名块（含大小写变体与块注释/单行注释）
    assert!(has_pwsh_named_block("begin { 'a' } end { 'b' }"));
    assert!(has_pwsh_named_block("PROCESS { $_ }"));
    assert!(has_pwsh_named_block("  # comment\n<# block #>\nend { 'done' }"));
    assert!(has_pwsh_named_block("clean { 'tidy' }"));
    assert!(has_pwsh_named_block("dynamicparam { @{} }"));

    // 带前导 using / [CmdletBinding()] / param(...)（含嵌套括号与引号）
    let complex = r#"
        # leading comment
        using namespace System.Text
        [CmdletBinding(SupportsShouldProcess = $true)]
        param(
            [string]$Name = "a)b",
            [int]$Count = (1 + 2)
        );
        <# block comment #>
        begin { Write-Output $Name }
        process { Write-Output $Count }
    "#;
    assert!(has_pwsh_named_block(complex));
    assert_eq!(wrap_pwsh_command(complex), complex);

    // 非命名块：普通命令、命令名以 begin 开头、param 后接普通语句
    assert!(!has_pwsh_named_block("Write-Output 'hello'"));
    assert!(!has_pwsh_named_block("echo begin { hi }"));
    assert!(!has_pwsh_named_block("begin-task { hi }"));
    assert!(!has_pwsh_named_block("param($x = 1); Write-Output $x"));

    let wrapped = wrap_pwsh_command("cmd /c \"exit 2\"");
    assert!(wrapped.starts_with("[Console]::OutputEncoding=[System.Text.Encoding]::UTF8\n"));
    assert!(wrapped.contains("cmd /c \"exit 2\""));
    assert!(wrapped.ends_with("if ($?) { exit 0 }; if ($LASTEXITCODE) { exit $LASTEXITCODE }; exit 1"));
}

#[test]
fn unix_shell_command_uses_dash_c_and_never_injects_c_utf8() {
    for (kind, program) in [("zsh", "/bin/zsh"), ("bash", "/bin/bash")] {
        let cmd = build_shell_command(kind, program, "echo hi", Path::new(env!("CARGO_MANIFEST_DIR")))
            .expect("zsh/bash 应受支持");
        let args: Vec<&std::ffi::OsStr> = cmd.get_args().collect();
        assert_eq!(args, vec!["-c", "echo hi"]);
        let envs: Vec<(&std::ffi::OsStr, Option<&std::ffi::OsStr>)> = cmd.get_envs().collect();
        assert!(
            !envs.iter().any(|(k, v)| *k == "LC_ALL" && *v == Some(std::ffi::OsStr::new("C.UTF-8"))),
            "{kind} 严禁注入 LC_ALL=C.UTF-8"
        );
    }
}

#[test]
fn unix_path_augmentation_and_utf8_fallback() {
    let merged = augment_unix_path(
        Some("/usr/bin:/bin"),
        Some("/Users/dev"),
        Some("/Users/dev/.nvm/versions/node/v24/bin:/usr/bin"),
    );
    let parts: Vec<&str> = merged.split(':').collect();
    assert!(parts.contains(&"/opt/homebrew/bin"));
    assert!(parts.contains(&"/usr/local/bin"));
    assert!(parts.contains(&"/Users/dev/.cargo/bin"));
    assert!(parts.contains(&"/Users/dev/.local/bin"));
    assert!(parts.contains(&"/Users/dev/.nvm/versions/node/v24/bin"));
    assert_eq!(parts.iter().filter(|&&p| p == "/usr/bin").count(), 1);

    assert_eq!(unix_utf8_lang_fallback(None, None, None), Some("en_US.UTF-8"));
    assert_eq!(unix_utf8_lang_fallback(Some("C"), None, None), Some("en_US.UTF-8"));
    assert_eq!(unix_utf8_lang_fallback(Some("zh_CN.UTF-8"), None, None), None);
    assert_eq!(unix_utf8_lang_fallback(None, Some("en_US.utf8"), None), None);
    assert_eq!(unix_utf8_lang_fallback(None, None, Some("en_US.UTF-8")), None);

    assert_eq!(
        extract_probed_path("Welcome to zsh!\n__NEXUS_PATH_START__/opt/homebrew/bin:/usr/bin__NEXUS_PATH_END__\nbye\n"),
        Some("/opt/homebrew/bin:/usr/bin".to_string())
    );
    assert_eq!(extract_probed_path("noise without markers"), None);
}
