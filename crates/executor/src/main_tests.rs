//! 执行器协议与 bash 执行的测试。需要 Git Bash（可用 NEXUS_GIT_BASH 指定路径）。

use super::*;
use crate::jobs::tests::spawn_lock;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

fn test_shell() -> Option<(&'static str, String)> {
    #[cfg(windows)]
    {
        let path = std::env::var("NEXUS_GIT_BASH")
            .unwrap_or_else(|_| r"C:\Program Files\Git\bin\bash.exe".into());
        Path::new(&path).exists().then_some(("git-bash", path))
    }
    #[cfg(not(windows))]
    {
        for (kind, path) in [("zsh", "/bin/zsh"), ("bash", "/bin/bash")] {
            if Path::new(path).exists() {
                return Some((kind, path.into()));
            }
        }
        None
    }
}

fn test_shell_json() -> serde_json::Value {
    let (kind, program) = test_shell().unwrap_or(("bash", String::new()));
    json!({ "kind": kind, "program": program })
}

fn bash_line(command: &str, timeout_ms: u64, max_output_bytes: usize) -> String {
    let (kind, program) = test_shell().expect("本测试需要可用 POSIX Shell（Windows 需 Git Bash）");
    json!({
        "id": 7,
        "op": "bash",
        "command": command,
        "root": env!("CARGO_MANIFEST_DIR"),
        "cwd": env!("CARGO_MANIFEST_DIR"),
        "timeout_ms": timeout_ms,
        "max_output_bytes": max_output_bytes,
        "shell": { "kind": kind, "program": program }
    })
    .to_string()
}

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

// ---------- read / write op 测试 ----------

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_root(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nexus-exec-{tag}-{}-{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).expect("创建临时根目录失败");
    dir
}

fn read_request_line(
    root: &Path,
    path: &Path,
    offset: Option<u64>,
    limit: Option<u64>,
    max_output_bytes: u64,
) -> String {
    json!({
        "id": 9,
        "op": "read",
        "path": path.to_string_lossy(),
        "root": root.to_string_lossy(),
        "offset": offset,
        "limit": limit,
        "max_output_bytes": max_output_bytes
    })
    .to_string()
}

fn write_request_line(root: &Path, path: &Path, content: &str) -> String {
    json!({
        "id": 10,
        "op": "write",
        "path": path.to_string_lossy(),
        "root": root.to_string_lossy(),
        "content": content
    })
    .to_string()
}

/// 造「根内入口 → 根外目标」的逃逸链接，返回 (read 用路径, write 用路径)。
/// Windows 无符号链接特权时退回免特权的目录 junction；unix 用文件符号链接。
/// 都造不出来返回 None（调用方跳过断言）。
fn make_escape_paths(root: &Path, outside_dir: &Path) -> Option<(PathBuf, PathBuf)> {
    #[cfg(windows)]
    {
        let link = root.join("leakdir");
        let status = Command::new("cmd")
            .args(["/c", "mklink", "/j"])
            .arg(&link)
            .arg(outside_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok()?;
        if status.success() && link.is_dir() {
            Some((link.join("target.txt"), link.join("new.txt")))
        } else {
            None
        }
    }
    #[cfg(not(windows))]
    {
        let link = root.join("leakdir");
        std::os::unix::fs::symlink(outside_dir, &link).ok()?;
        Some((link.join("target.txt"), link.join("new.txt")))
    }
}

fn cleanup(dir: &Path) {
    let _ = fs::remove_dir_all(dir);
}

/// glob/grep 共用的最小 root：临时目录 + git init（require_git(true) 下
/// .gitignore 只有在 git 仓库里才生效）。
fn search_root(name: &str) -> PathBuf {
    let root = temp_root(name);
    let status = std::process::Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(&root)
        .status()
        .expect("本测试需要 git");
    assert!(status.success(), "git init 失败");
    fs::write(root.join(".gitignore"), "ignored/\n").unwrap();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src").join("a.txt"), "alpha\n").unwrap();
    fs::create_dir(root.join("ignored")).unwrap();
    fs::write(root.join("ignored").join("b.txt"), "beta\n").unwrap();
    root
}

#[test]
fn glob_op_respects_gitignore_and_reports_relpaths() {
    let root = search_root("glob-ok");
    let line = json!({
        "id": 20, "op": "glob", "root": root.to_string_lossy(),
        "pattern": "**/*.txt", "max_results": 10
    })
    .to_string();
    let response = handle_request(&line);
    assert_eq!(response["ok"], json!(true), "实际: {response}");
    let paths: Vec<&str> = response["paths"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(paths.contains(&"src/a.txt"), "实际: {paths:?}");
    assert!(!paths.iter().any(|p| p.contains("ignored/")), "实际: {paths:?}");
    assert_eq!(response["total_matches"], json!(1));
    assert_eq!(response["truncated"], json!(false));
    cleanup(&root);
}

#[test]
fn glob_op_hidden_flag_toggles_dotfiles_and_always_excludes_git() {
    let root = search_root("glob-hidden");
    fs::create_dir(root.join(".hidden-dir")).unwrap();
    fs::write(root.join(".hidden-dir").join("h.txt"), "hidden\n").unwrap();
    fs::write(root.join(".dotfile.txt"), "dot\n").unwrap();

    // 默认（不传 hidden）：包含隐藏文件与隐藏目录，但始终排除 .git
    let default_line = json!({
        "id": 201, "op": "glob", "root": root.to_string_lossy(),
        "pattern": "**/*", "max_results": 50
    })
    .to_string();
    let default_resp = handle_request(&default_line);
    assert_eq!(default_resp["ok"], json!(true), "实际: {default_resp}");
    let default_paths: Vec<&str> = default_resp["paths"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(default_paths.contains(&".dotfile.txt"), "实际: {default_paths:?}");
    assert!(default_paths.contains(&".hidden-dir/h.txt"), "实际: {default_paths:?}");
    assert!(!default_paths.iter().any(|p| p.starts_with(".git/") || *p == ".git"));

    // hidden: false：跳过隐藏文件与隐藏目录，.git 仍排除
    let no_hidden_line = json!({
        "id": 202, "op": "glob", "root": root.to_string_lossy(),
        "pattern": "**/*", "max_results": 50, "hidden": false
    })
    .to_string();
    let no_hidden_resp = handle_request(&no_hidden_line);
    assert_eq!(no_hidden_resp["ok"], json!(true), "实际: {no_hidden_resp}");
    let no_hidden_paths: Vec<&str> = no_hidden_resp["paths"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(no_hidden_paths.contains(&"src/a.txt"), "实际: {no_hidden_paths:?}");
    assert!(!no_hidden_paths.contains(&".dotfile.txt"), "实际: {no_hidden_paths:?}");
    assert!(!no_hidden_paths.contains(&".hidden-dir/h.txt"), "实际: {no_hidden_paths:?}");
    assert!(!no_hidden_paths.iter().any(|p| p.starts_with(".git/") || *p == ".git"));

    cleanup(&root);
}

#[test]
fn glob_op_rejects_escape_and_missing_start() {
    let root = search_root("glob-escape");
    let line = json!({
        "id": 21, "op": "glob", "root": root.to_string_lossy(),
        "path": root.join("..").join("elsewhere").to_string_lossy(),
        "pattern": "*.txt", "max_results": 10
    })
    .to_string();
    let response = handle_request(&line);
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("越界"));

    let line = json!({
        "id": 22, "op": "glob", "root": root.to_string_lossy(),
        "path": "no-such-dir-xyz", "pattern": "*.txt", "max_results": 10
    })
    .to_string();
    let response = handle_request(&line);
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("目录"));
    cleanup(&root);
}

#[test]
fn grep_op_rejects_invalid_regex_with_ripgrep_stderr() {
    // rg 在 PATH 上才跑；没有时静默通过（执行器会走下载兜底，测试不能联网）
    if ripgrep::find_in_path().is_none() {
        return;
    }
    let root = search_root("grep-invalid-regex");
    let line = json!({
        "id": 23, "op": "grep", "root": root.to_string_lossy(),
        "pattern": "([unclosed", "max_results": 10
    })
    .to_string();
    let response = handle_request(&line);
    assert_eq!(response["ok"], json!(false));
    let message = response["error"].as_str().unwrap();
    assert!(message.contains("ripgrep"), "实际: {message}");
    cleanup(&root);
}

#[test]
fn read_op_returns_numbered_lines_matching_real_positions() {
    let root = temp_root("read-numbered");
    fs::write(root.join("n.txt"), "l1\nl2\nl3\n").unwrap();
    let response = handle_request(&read_request_line(
        &root,
        &root.join("n.txt"),
        None,
        None,
        64 * 1024,
    ));
    assert_eq!(response["ok"], json!(true));
    assert_eq!(response["total_lines"], json!(3));
    assert_eq!(response["start_line"], json!(1));
    assert_eq!(response["end_line"], json!(3));
    let content = response["content"].as_str().unwrap();
    assert!(content.contains("     1\tl1"), "实际: {content}");
    assert!(content.contains("     2\tl2"));
    assert!(content.contains("     3\tl3"));
    cleanup(&root);
}

#[test]
fn read_op_offset_limit_slice_keeps_real_line_numbers() {
    let root = temp_root("read-slice");
    let lines: Vec<String> = (1..=10).map(|i| format!("第{i}行")).collect();
    let file = root.join("s.txt");
    fs::write(&file, format!("{}\n", lines.join("\n"))).unwrap();
    let response = handle_request(&read_request_line(&root, &file, Some(4), Some(3), 64 * 1024));
    assert_eq!(response["ok"], json!(true));
    assert_eq!(response["start_line"], json!(4));
    assert_eq!(response["end_line"], json!(6));
    let content = response["content"].as_str().unwrap();
    assert!(content.contains("     4\t第4行"));
    assert!(content.contains("     6\t第6行"));
    assert!(!content.contains("第3行"));
    assert!(!content.contains("第7行"));
    cleanup(&root);
}

#[test]
fn read_op_offset_beyond_eof_falls_back_to_tail_lines() {
    let root = temp_root("read-eof");
    let file = root.join("t.txt");
    fs::write(&file, "一\n二\n三\n").unwrap();
    let partial = handle_request(&read_request_line(&root, &file, Some(2), Some(50), 64 * 1024));
    assert_eq!(partial["ok"], json!(true));
    assert_eq!(partial["start_line"], json!(2));
    assert_eq!(partial["end_line"], json!(3));
    assert!(partial["content"].as_str().unwrap().contains("     3\t三"));

    // 3 行文件传 offset=99：自动回退从第 1 行读到第 3 行
    let beyond = handle_request(&read_request_line(&root, &file, Some(99), None, 64 * 1024));
    assert_eq!(beyond["ok"], json!(true));
    assert_eq!(beyond["start_line"], json!(1));
    assert_eq!(beyond["end_line"], json!(3));
    assert_eq!(beyond["offset_fallback_from"], json!(99));
    assert!(beyond["content"].as_str().unwrap().contains("     3\t三"));

    // 150 行文件传 offset=999：默认回退末尾 100 行（51..=150）；传 limit=10 回退末尾 10 行
    let big = root.join("many.txt");
    let lines: Vec<String> = (1..=150).map(|i| format!("row-{i}")).collect();
    fs::write(&big, format!("{}\n", lines.join("\n"))).unwrap();
    let tail100 = handle_request(&read_request_line(&root, &big, Some(999), None, 64 * 1024));
    assert_eq!(tail100["ok"], json!(true));
    assert_eq!(tail100["start_line"], json!(51));
    assert_eq!(tail100["end_line"], json!(150));
    assert_eq!(tail100["offset_fallback_from"], json!(999));

    let tail10 = handle_request(&read_request_line(&root, &big, Some(999), Some(10), 64 * 1024));
    assert_eq!(tail10["ok"], json!(true));
    assert_eq!(tail10["start_line"], json!(141));
    assert_eq!(tail10["end_line"], json!(150));
    assert_eq!(tail10["offset_fallback_from"], json!(999));

    let empty_path = root.join("empty.txt");
    fs::write(&empty_path, "").unwrap();
    let empty = handle_request(&read_request_line(&root, &empty_path, None, None, 64 * 1024));
    assert_eq!(empty["ok"], json!(true));
    assert_eq!(empty["total_lines"], json!(0));
    cleanup(&root);
}

#[test]
fn read_op_line_cap_stops_at_limit_and_byte_cap_marks_omitted() {
    let root = temp_root("read-cap");
    let file = root.join("big.txt");
    let lines: Vec<String> = (1..=2100).map(|i| format!("line-{i}")).collect();
    fs::write(&file, format!("{}\n", lines.join("\n"))).unwrap();
    let response = handle_request(&read_request_line(&root, &file, None, None, 64 * 1024));
    assert_eq!(response["ok"], json!(true));
    assert_eq!(response["total_lines"], json!(2100));
    assert_eq!(response["end_line"], json!(2000));
    let content = response["content"].as_str().unwrap();
    assert!(content.contains("2000\tline-2000"));
    assert!(!content.contains("line-2001"));

    let byte_capped =
        handle_request(&read_request_line(&root, &file, None, Some(50), 200));
    assert_eq!(byte_capped["ok"], json!(true));
    assert!(byte_capped["omitted_lines"].as_u64().unwrap() > 0);
    let capped_content = byte_capped["content"].as_str().unwrap();
    assert!(!capped_content.contains('\u{FFFD}'));
    // 行号前缀与换行也计入预算，总输出不超过上限
    assert!(capped_content.len() <= 200, "实际 {} 字节", capped_content.len());
    cleanup(&root);
}

#[test]
fn read_op_rejects_non_utf8_with_readable_error() {
    let root = temp_root("read-utf8");
    let file = root.join("non-utf8.dat");
    fs::write(&file, [0xFFu8, 0xFE, 0x41, 0x9A]).unwrap();
    let response = handle_request(&read_request_line(&root, &file, None, None, 64 * 1024));
    assert_eq!(response["ok"], json!(false));
    let error = response["error"].as_str().unwrap();
    assert!(error.contains("UTF-8"), "实际: {error}");
    assert!(!error.contains('\u{FFFD}'));
    cleanup(&root);
}

#[test]
fn read_op_rejects_nul_binary_even_if_valid_utf8() {
    let root = temp_root("read-nul");
    let file = root.join("nul.bin");
    fs::write(&file, b"hello\x00world").unwrap();
    let response = handle_request(&read_request_line(&root, &file, None, None, 64 * 1024));
    assert_eq!(response["ok"], json!(false));
    let error = response["error"].as_str().unwrap();
    assert!(error.contains("二进制") || error.contains("NUL"), "实际: {error}");
    assert!(error.contains("UTF-8"), "实际: {error}");
    cleanup(&root);
}

#[test]
fn read_op_strips_single_leading_utf8_bom_and_keeps_inner_bom() {
    let root = temp_root("read-bom");
    // 首行单个前导 BOM 剥离，第 2 行行内 BOM 保留
    let file = root.join("bom.txt");
    let mut bytes = Vec::from(&b"\xEF\xBB\xBF"[..]);
    bytes.extend_from_slice("first\n\u{FEFF}second\n".as_bytes());
    fs::write(&file, bytes).unwrap();
    let response = handle_request(&read_request_line(&root, &file, None, None, 64 * 1024));
    assert_eq!(response["ok"], json!(true));
    assert_eq!(response["total_lines"], json!(2));
    let content = response["content"].as_str().unwrap();
    assert!(content.starts_with("     1\tfirst\n"), "实际: {content:?}");
    assert!(content.contains("     2\t\u{FEFF}second"), "实际: {content:?}");

    // 纯 3 字节 BOM 视作 0 行空文件
    let only_bom = root.join("only-bom.txt");
    fs::write(&only_bom, b"\xEF\xBB\xBF").unwrap();
    let empty_resp = handle_request(&read_request_line(&root, &only_bom, None, None, 64 * 1024));
    assert_eq!(empty_resp["ok"], json!(true));
    assert_eq!(empty_resp["total_lines"], json!(0));

    // \u{FEFF}\nfoo -> 第 1 行为空，第 2 行为 foo（与 edit 行号一致）
    let bom_nl = root.join("bom-nl.txt");
    fs::write(&bom_nl, b"\xEF\xBB\xBF\nfoo\n").unwrap();
    let nl_resp = handle_request(&read_request_line(&root, &bom_nl, None, None, 64 * 1024));
    assert_eq!(nl_resp["ok"], json!(true));
    assert_eq!(nl_resp["total_lines"], json!(2));
    assert!(nl_resp["content"].as_str().unwrap().contains("     2\tfoo"));
    cleanup(&root);
}

#[test]
fn read_op_oversized_single_line_excerpt_and_normal_long_line() {
    let root = temp_root("read-oversized");
    // 1. 普通长行（5000 字符 < 64 KiB）完整返回，不截断
    let normal = root.join("normal-long.txt");
    let long_5k = "x".repeat(5_000);
    fs::write(&normal, format!("{long_5k}\n")).unwrap();
    let normal_resp = handle_request(&read_request_line(&root, &normal, None, None, 64 * 1024));
    assert_eq!(normal_resp["ok"], json!(true));
    assert_eq!(normal_resp["truncated_line_bytes"], json!(0));
    assert!(normal_resp["content"].as_str().unwrap().contains(&long_5k));

    // 2. 超大单行位于中间行（第 2 行 > 64 KiB）：停在第 1 行并标注 oversized_next_line=2
    let mid = root.join("mid-oversized.txt");
    let huge = "a".repeat(70_000);
    fs::write(&mid, format!("header\n{huge}\nfooter\n")).unwrap();
    let mid_resp = handle_request(&read_request_line(&root, &mid, None, None, 64 * 1024));
    assert_eq!(mid_resp["ok"], json!(true));
    assert_eq!(mid_resp["start_line"], json!(1));
    assert_eq!(mid_resp["end_line"], json!(1));
    assert_eq!(mid_resp["oversized_next_line"], json!(2));

    // 3. 超大单行位于首行（offset=2）：摘录前 2000 字符，报告原始字节数与省略字节数
    let head_resp = handle_request(&read_request_line(&root, &mid, Some(2), None, 64 * 1024));
    assert_eq!(head_resp["ok"], json!(true));
    assert_eq!(head_resp["start_line"], json!(2));
    assert_eq!(head_resp["end_line"], json!(2));
    assert_eq!(head_resp["oversized_line_bytes"], json!(70_000));
    assert_eq!(head_resp["truncated_line_bytes"], json!(68_000));
    let excerpt = head_resp["content"].as_str().unwrap();
    assert_eq!(excerpt, format!("     2\t{}", "a".repeat(2_000)));

    // 4. 多字节 UTF-8 超大单行受 max_output_bytes 双上限钳制，不产生乱码
    let utf8_file = root.join("cn-huge.txt");
    let cn_line = "汉".repeat(3_000); // 9000 字节
    fs::write(&utf8_file, format!("{cn_line}\n")).unwrap();
    let clamped = handle_request(&read_request_line(&root, &utf8_file, Some(1), None, 200));
    assert_eq!(clamped["ok"], json!(true));
    let clamped_content = clamped["content"].as_str().unwrap();
    assert!(clamped_content.len() <= 200, "实际 {} 字节", clamped_content.len());
    assert!(!clamped_content.contains('\u{FFFD}'));
    assert_eq!(clamped["oversized_line_bytes"], json!(9_000));
    assert!(clamped["truncated_line_bytes"].as_u64().unwrap() > 8_800);

    // 5. 越界回退与超大单行同时发生：同时保留 offset_fallback_from 与 oversized_next_line
    let combo = handle_request(&read_request_line(&root, &mid, Some(99), None, 64 * 1024));
    assert_eq!(combo["ok"], json!(true));
    assert_eq!(combo["offset_fallback_from"], json!(99));
    assert_eq!(combo["end_line"], json!(1));
    assert_eq!(combo["oversized_next_line"], json!(2));
    cleanup(&root);
}

#[test]
fn read_op_missing_file_is_clean_error_and_directory_lists_entries() {
    let root = temp_root("read-missing");
    let missing = handle_request(&read_request_line(
        &root,
        &root.join("ghost.txt"),
        None,
        None,
        64 * 1024,
    ));
    assert_eq!(missing["ok"], json!(false));
    assert!(missing["error"].as_str().unwrap().contains("不存在"));

    // 空目录返回 0 项，不报错
    let empty_dir = handle_request(&read_request_line(&root, &root, None, None, 64 * 1024));
    assert_eq!(empty_dir["ok"], json!(true), "实际: {empty_dir}");
    assert_eq!(empty_dir["kind"], json!("directory"));
    assert_eq!(empty_dir["total_entries"], json!(0));
    assert_eq!(empty_dir["start_entry"], json!(0));
    assert_eq!(empty_dir["end_entry"], json!(0));
    assert_eq!(empty_dir["entries"], json!([]));
    cleanup(&root);
}

#[test]
fn read_op_directory_sorts_paginates_filters_escapes_and_rejects_negative_offset() {
    let root = temp_root("read-dir-sort");
    let outside = temp_root("read-dir-out");
    fs::write(outside.join("secret.txt"), "secret").unwrap();

    fs::create_dir(root.join("Zebra")).unwrap();
    fs::create_dir(root.join("alpha")).unwrap();
    fs::create_dir(root.join(".scratch")).unwrap();
    fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
    fs::write(root.join("ignored.txt"), "still-visible").unwrap();
    fs::write(root.join("Beta.txt"), "b").unwrap();
    fs::write(root.join("a.txt"), "a").unwrap();
    // 孙目录里的文件不应出现在直属列举里
    fs::write(root.join("alpha").join("nested.txt"), "nested").unwrap();
    // 造一个指向沙箱外的目录链接（若系统允许）
    let _ = make_escape_paths(&root, &outside);

    let resp = handle_request(&read_request_line(&root, &root, None, None, 64 * 1024));
    assert_eq!(resp["ok"], json!(true), "实际: {resp}");
    assert_eq!(resp["kind"], json!("directory"));
    let entries: Vec<&str> = resp["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    // 目录带 / 且排在文件前面，按大小写不敏感字母序，包含点文件与 gitignored 文件，过滤越界链接
    assert_eq!(
        entries,
        vec![".scratch/", "alpha/", "Zebra/", ".gitignore", "a.txt", "Beta.txt", "ignored.txt"]
    );
    assert!(!entries.iter().any(|e| e.contains("leak")));
    assert!(!entries.iter().any(|e| e.contains("nested")));

    // 负 offset 报错
    let neg_req = json!({
        "id": 9, "op": "read",
        "path": root.to_string_lossy(),
        "root": root.to_string_lossy(),
        "offset": -5,
        "max_output_bytes": 64 * 1024
    })
    .to_string();
    let neg_resp = handle_request(&neg_req);
    assert_eq!(neg_resp["ok"], json!(false));
    assert!(neg_resp["error"].as_str().unwrap().contains("负"));

    // offset 超出总项数返回 0 项不回退
    let beyond = handle_request(&read_request_line(&root, &root, Some(99), None, 64 * 1024));
    assert_eq!(beyond["ok"], json!(true));
    assert_eq!(beyond["total_entries"], json!(7));
    assert_eq!(beyond["start_entry"], json!(0));
    assert_eq!(beyond["end_entry"], json!(0));
    assert_eq!(beyond["entries"], json!([]));

    // 字节上限在整项边界截停
    let capped = handle_request(&read_request_line(&root, &root, Some(1), Some(200), 18));
    assert_eq!(capped["ok"], json!(true));
    assert!(capped["omitted_entries"].as_u64().unwrap() > 0);
    assert!(capped["end_entry"].as_u64().unwrap() < 7);

    // 默认 limit=200 分页
    let many_dir = root.join("many");
    fs::create_dir(&many_dir).unwrap();
    for i in 1..=205 {
        fs::write(many_dir.join(format!("f-{i:03}.txt")), "x").unwrap();
    }
    let page1 = handle_request(&read_request_line(&root, &many_dir, None, None, 64 * 1024));
    assert_eq!(page1["ok"], json!(true));
    assert_eq!(page1["total_entries"], json!(205));
    assert_eq!(page1["start_entry"], json!(1));
    assert_eq!(page1["end_entry"], json!(200));

    cleanup(&root);
    cleanup(&outside);
}

#[test]
fn read_and_edit_missing_path_returns_did_you_mean_and_blocks_escape_symlink() {
    let root = temp_root("did-you-mean");
    let outside = temp_root("did-you-mean-out");
    fs::write(outside.join("secret-tools.ts"), "secret").unwrap();
    fs::create_dir(root.join("src")).unwrap();
    fs::create_dir(root.join("scripts")).unwrap();
    fs::write(root.join("src").join("tools.ts"), "export {};\n").unwrap();
    fs::write(root.join("src").join("tools.js"), "export {};\n").unwrap();
    fs::write(root.join("src").join("toolset.ts"), "export {};\n").unwrap();
    fs::write(root.join("src").join("other.txt"), "x\n").unwrap();
    fs::write(root.join("existing.txt"), "plain\n").unwrap();

    // 1. 拼错文件名：read 与 edit 均返回错误并附带 Did you mean（正斜杠相对路径，最多 3 条）
    let read_miss = handle_request(&read_request_line(
        &root,
        &root.join("src").join("toosl.ts"),
        None,
        None,
        64 * 1024,
    ));
    assert_eq!(read_miss["ok"], json!(false));
    let read_err = read_miss["error"].as_str().unwrap();
    assert!(read_err.contains("Did you mean"), "实际: {read_err}");
    assert!(read_err.contains("src/tools.ts"), "实际: {read_err}");

    let edit_miss = handle_request(&edit_request_line(
        &root,
        &root.join("src").join("toosl.ts"),
        "a",
        "b",
        false,
    ));
    assert_eq!(edit_miss["ok"], json!(false));
    let edit_err = edit_miss["error"].as_str().unwrap();
    assert!(edit_err.contains("Did you mean"), "实际: {edit_err}");
    assert!(edit_err.contains("src/tools.ts"), "实际: {edit_err}");

    // 2. 拼错中间子目录：上溯到首个缺失父目录并提示带 / 的目录候选
    let dir_miss = handle_request(&read_request_line(
        &root,
        &root.join("srct").join("nested").join("x.ts"),
        None,
        None,
        64 * 1024,
    ));
    assert_eq!(dir_miss["ok"], json!(false));
    let dir_err = dir_miss["error"].as_str().unwrap();
    assert!(dir_err.contains("Did you mean"), "实际: {dir_err}");
    assert!(dir_err.contains("src/"), "实际: {dir_err}");

    // 3. 中段祖先是普通文件：安全跳过建议返回原错不崩溃
    let file_ancestor = handle_request(&read_request_line(
        &root,
        &root.join("existing.txt").join("child.ts"),
        None,
        None,
        64 * 1024,
    ));
    assert_eq!(file_ancestor["ok"], json!(false));
    assert!(!file_ancestor["error"].as_str().unwrap().contains("Did you mean"));

    // 4. 经由指向沙箱外的目录链接访问不存在文件：必须报越界且绝不泄露沙箱外文件名
    if let Some((escape_read, _)) = make_escape_paths(&root, &outside) {
        let escape_missing = escape_read.parent().unwrap().join("secret-toosl.ts");
        let resp = handle_request(&read_request_line(&root, &escape_missing, None, None, 64 * 1024));
        assert_eq!(resp["ok"], json!(false));
        let err = resp["error"].as_str().unwrap();
        assert!(err.contains("越界"), "实际: {err}");
        assert!(!err.contains("secret-tools.ts"), "不得泄露沙箱外文件: {err}");
    }

    cleanup(&root);
    cleanup(&outside);
}

#[test]
fn read_op_rejects_dotdot_escape_and_names_the_path() {
    let root = temp_root("read-dotdot");
    let outside = root.join("..").join("read-escape-payload.txt");
    let response = handle_request(&read_request_line(&root, &outside, None, None, 64 * 1024));
    assert_eq!(response["ok"], json!(false));
    let error = response["error"].as_str().unwrap();
    assert!(error.contains("越界"), "实际: {error}");
    assert!(error.contains("read-escape-payload.txt"), "实际: {error}");
    cleanup(&root);
}

#[test]
fn read_op_rejects_symlink_escape_and_names_the_path() {
    let root = temp_root("read-link");
    let outside = temp_root("read-link-out");
    fs::write(outside.join("target.txt"), "secret").unwrap();
    let Some((read_path, _)) = make_escape_paths(&root, &outside) else {
        eprintln!("跳过：造不出逃逸链接（无特权且 junction 失败）");
        cleanup(&root);
        cleanup(&outside);
        return;
    };
    let response = handle_request(&read_request_line(&root, &read_path, None, None, 64 * 1024));
    assert_eq!(response["ok"], json!(false));
    let error = response["error"].as_str().unwrap();
    assert!(error.contains("越界"), "实际: {error}");
    assert!(error.contains("leak"), "实际: {error}");
    cleanup(&root);
    cleanup(&outside);
}

#[test]
fn read_op_accepts_dotdot_within_root_and_forward_slash_paths() {
    let root = temp_root("read-slash");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("sub").join("f.txt"), "inside").unwrap();
    // 反斜杠 + .. 留在根内
    let inner = root.join("sub").join("..").join("sub").join("f.txt");
    let response = handle_request(&read_request_line(&root, &inner, None, None, 64 * 1024));
    assert_eq!(response["ok"], json!(true));
    assert!(response["content"].as_str().unwrap().contains("inside"));
    // 正斜杠绝对路径（Windows 盘符 + /）
    let forward = format!("{}/sub/f.txt", root.to_string_lossy().replace('\\', "/"));
    let response = handle_request(&read_request_line(&root, Path::new(&forward), None, None, 64 * 1024));
    assert_eq!(response["ok"], json!(true), "实际: {response}");
    assert!(response["content"].as_str().unwrap().contains("inside"));
    cleanup(&root);
}

#[test]
fn write_op_creates_overwrites_and_preserves_line_endings_exactly() {
    let root = temp_root("write-basic");
    let file = root.join("crlf.txt");
    let first = handle_request(&write_request_line(&root, &file, "第一行\r\nsecond\r\n"));
    assert_eq!(first["ok"], json!(true));
    assert_eq!(first["bytes_written"], json!("第一行\r\nsecond\r\n".len()));
    assert_eq!(fs::read(&file).unwrap(), "第一行\r\nsecond\r\n".as_bytes());

    let overwrite = handle_request(&write_request_line(&root, &file, "only"));
    assert_eq!(overwrite["ok"], json!(true));
    assert_eq!(fs::read(&file).unwrap(), b"only");
    cleanup(&root);
}

#[test]
fn write_op_auto_creates_missing_parent_dirs_within_sandbox() {
    let root = temp_root("write-parent");
    let target = root.join("no-such-dir").join("deep").join("child.txt");
    let response = handle_request(&write_request_line(&root, &target, "nested-ok"));
    assert_eq!(response["ok"], json!(true), "响应: {response}");
    assert_eq!(response["bytes_written"], json!("nested-ok".len()));
    assert_eq!(fs::read_to_string(&target).unwrap(), "nested-ok");
    cleanup(&root);
}

#[test]
fn write_op_rejects_parent_component_that_is_existing_file() {
    let root = temp_root("write-parent-file");
    let blocker = root.join("blocker.txt");
    fs::write(&blocker, "keep-me").unwrap();
    let target = blocker.join("sub").join("child.txt");
    let response = handle_request(&write_request_line(&root, &target, "x"));
    assert_eq!(response["ok"], json!(false));
    let error = response["error"].as_str().unwrap();
    assert!(error.contains("文件") || error.contains("目录"), "实际: {error}");
    assert_eq!(fs::read_to_string(&blocker).unwrap(), "keep-me");
    cleanup(&root);
}

#[test]
fn write_op_rejects_nested_missing_dir_under_escape_symlink() {
    let root = temp_root("write-link-nested");
    let outside = temp_root("write-link-nested-out");
    let Some((_, write_path)) = make_escape_paths(&root, &outside) else {
        eprintln!("跳过：造不出逃逸链接（无特权且 junction 失败）");
        cleanup(&root);
        cleanup(&outside);
        return;
    };
    let parent_link = write_path.parent().unwrap();
    // 只有当逃逸入口是目录链接（如 junction）时才构造嵌套缺失子目录
    if parent_link != root {
        let nested = parent_link.join("should-not-create").join("deep.txt");
        let response = handle_request(&write_request_line(&root, &nested, "x"));
        assert_eq!(response["ok"], json!(false));
        let error = response["error"].as_str().unwrap();
        assert!(error.contains("越界"), "实际: {error}");
        assert!(!outside.join("should-not-create").exists());
    }
    cleanup(&root);
    cleanup(&outside);
}

#[test]
fn write_op_rejects_root_itself() {
    let root = temp_root("write-root");
    let response = handle_request(&write_request_line(&root, &root, "x"));
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("根目录"));
    // 带尾部分隔符的同义写法同样拒绝
    let with_slash = PathBuf::from(format!("{}{}", root.to_string_lossy(), std::path::MAIN_SEPARATOR));
    let response = handle_request(&write_request_line(&root, &with_slash, "x"));
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("根目录"));
    cleanup(&root);
}

#[test]
fn write_op_rejects_existing_directory_target() {
    let root = temp_root("write-dir");
    fs::create_dir_all(root.join("docs")).unwrap();
    let response = handle_request(&write_request_line(&root, &root.join("docs"), "x"));
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("目录"));
    cleanup(&root);
}

#[test]
fn write_op_rejects_dotdot_escape_and_names_the_path() {
    let root = temp_root("write-dotdot");
    let outside = root.join("..").join("write-escape-payload.txt");
    let response = handle_request(&write_request_line(&root, &outside, "x"));
    assert_eq!(response["ok"], json!(false));
    let error = response["error"].as_str().unwrap();
    assert!(error.contains("越界"), "实际: {error}");
    assert!(error.contains("write-escape-payload.txt"), "实际: {error}");
    assert!(!root.join("..").join("write-escape-payload.txt").exists());
    cleanup(&root);
}

#[test]
fn write_op_rejects_symlink_escape_and_names_the_path() {
    let root = temp_root("write-link");
    let outside = temp_root("write-link-out");
    fs::write(outside.join("target.txt"), "secret").unwrap();
    let Some((_, write_path)) = make_escape_paths(&root, &outside) else {
        eprintln!("跳过：造不出逃逸链接（无特权且 junction 失败）");
        cleanup(&root);
        cleanup(&outside);
        return;
    };
    let response = handle_request(&write_request_line(&root, &write_path, "x"));
    assert_eq!(response["ok"], json!(false));
    let error = response["error"].as_str().unwrap();
    assert!(error.contains("越界"), "实际: {error}");
    assert!(error.contains("leak"), "实际: {error}");
    cleanup(&root);
    cleanup(&outside);
}

#[test]
fn write_op_rejects_dangling_symlink_instead_of_writing_through() {
    let root = temp_root("write-dangling");
    // Windows 文件符号链接需要特权；没有就跳过（junction 只能指目录，造不出悬空文件链接）
    #[cfg(windows)]
    {
        use std::os::windows::fs::symlink_file;
        let link = root.join("dangling.md");
        if symlink_file(root.join("gone.txt"), &link).is_err() {
            eprintln!("跳过：无符号链接特权");
            cleanup(&root);
            return;
        }
        let response = handle_request(&write_request_line(&root, &link, "x"));
        assert_eq!(response["ok"], json!(false));
        assert!(response["error"].as_str().unwrap().contains("符号链接"));
        assert!(!root.join("gone.txt").exists());
    }
    #[cfg(not(windows))]
    {
        let link = root.join("dangling.md");
        std::os::unix::fs::symlink(root.join("gone.txt"), &link).unwrap();
        let response = handle_request(&write_request_line(&root, &link, "x"));
        assert_eq!(response["ok"], json!(false));
        assert!(response["error"].as_str().unwrap().contains("符号链接"));
        assert!(!root.join("gone.txt").exists());
    }
    cleanup(&root);
}

#[test]
fn read_write_ops_missing_fields_give_readable_errors() {
    let response = handle_request(r#"{"id":11,"op":"read"}"#);
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("read 请求字段有误"));

    let response = handle_request(r#"{"id":12,"op":"write"}"#);
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("write 请求字段有误"));
}

// ---------- edit op 测试 ----------

fn edit_request_line(
    root: &Path,
    path: &Path,
    old_string: &str,
    new_string: &str,
    replace_all: bool,
) -> String {
    json!({
        "id": 13,
        "op": "edit",
        "path": path.to_string_lossy(),
        "root": root.to_string_lossy(),
        "old_string": old_string,
        "new_string": new_string,
        "replace_all": replace_all
    })
    .to_string()
}

#[test]
fn edit_op_replaces_unique_match_and_reports_location() {
    let root = temp_root("edit-unique");
    let file = root.join("u.txt");
    fs::write(&file, "alpha\nbeta\ngamma\n").unwrap();
    let response = handle_request(&edit_request_line(&root, &file, "beta", "BETA", false));
    assert_eq!(response["ok"], json!(true), "实际: {response}");
    assert_eq!(response["replacements"], json!(1));
    assert_eq!(response["start_line"], json!(2));
    assert_eq!(response["end_line"], json!(2));
    assert_eq!(fs::read(&file).unwrap(), b"alpha\nBETA\ngamma\n");
    cleanup(&root);
}

#[test]
fn edit_op_reports_count_for_ambiguous_match_and_keeps_file() {
    let root = temp_root("edit-multi");
    let file = root.join("m.txt");
    fs::write(&file, "x\nx\nx\n").unwrap();
    let response = handle_request(&edit_request_line(&root, &file, "x", "y", false));
    assert_eq!(response["ok"], json!(false));
    let error = response["error"].as_str().unwrap();
    assert!(error.contains("匹配到 3 处"), "实际: {error}");
    assert!(error.contains("第 1、2、3 行"), "实际: {error}");
    assert_eq!(fs::read(&file).unwrap(), b"x\nx\nx\n");

    // replace_all 放行并报数量
    let response = handle_request(&edit_request_line(&root, &file, "x", "y", true));
    assert_eq!(response["ok"], json!(true), "实际: {response}");
    assert_eq!(response["replacements"], json!(3));
    assert_eq!(fs::read(&file).unwrap(), b"y\ny\ny\n");
    cleanup(&root);
}

#[test]
fn edit_op_rejects_empty_old_string_and_missing_file() {
    let root = temp_root("edit-guard");
    let file = root.join("g.txt");
    fs::write(&file, "keep\n").unwrap();
    let response = handle_request(&edit_request_line(&root, &file, "", "x", false));
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("old_string"));
    assert_eq!(fs::read(&file).unwrap(), b"keep\n");

    let missing = handle_request(&edit_request_line(
        &root,
        &root.join("ghost.txt"),
        "a",
        "b",
        false,
    ));
    assert_eq!(missing["ok"], json!(false));
    assert!(missing["error"].as_str().unwrap().contains("不存在"));

    let response = handle_request(r#"{"id":14,"op":"edit"}"#);
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("edit 请求字段有误"));
    cleanup(&root);
}

#[test]
fn edit_op_preserves_crlf_and_mixed_endings() {
    let root = temp_root("edit-endings");
    let file = root.join("e.txt");
    fs::write(&file, "one\r\ntwo\nthree\r\n").unwrap();
    let response = handle_request(&edit_request_line(&root, &file, "two", "TWO", false));
    assert_eq!(response["ok"], json!(true), "实际: {response}");
    assert_eq!(fs::read(&file).unwrap(), "one\r\nTWO\nthree\r\n".as_bytes());

    // 完全匹配不到时给缩进/空白差异提示
    let response = handle_request(&edit_request_line(&root, &file, "nope", "x", false));
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("缩进"));
    cleanup(&root);
}

#[test]
fn edit_op_bom_loop_nul_guard_and_large_file_miss_hint() {
    let root = temp_root("edit-v2");

    // 1. 首行带 UTF-8 BOM + 混合 CRLF/LF：按 read 剥离后的首行原文编辑，保留单个 BOM 与原行尾
    let bom_file = root.join("bom-mixed.txt");
    let mut initial = Vec::from(&b"\xEF\xBB\xBF"[..]);
    initial.extend_from_slice(b"first\r\nsecond\nthird\r\n");
    fs::write(&bom_file, &initial).unwrap();
    let res = handle_request(&edit_request_line(&root, &bom_file, "first", "FIRST", false));
    assert_eq!(res["ok"], json!(true), "实际: {res}");
    assert_eq!(res["start_line"], json!(1));
    assert_eq!(res["end_line"], json!(1));
    assert_eq!(fs::read(&bom_file).unwrap(), b"\xEF\xBB\xBFFIRST\r\nsecond\nthird\r\n");

    // endings_only 在首行带 BOM 时同样生效且保留 BOM
    let end_res = handle_request(&edit_request_line(
        &root,
        &bom_file,
        "FIRST\r\n",
        "FIRST\n",
        false,
    ));
    assert_eq!(end_res["ok"], json!(true), "实际: {end_res}");
    assert_eq!(fs::read(&bom_file).unwrap(), b"\xEF\xBB\xBFFIRST\nsecond\nthird\r\n");

    // 零字节变动（把已带 BOM 文件的首行替成 \uFEFF + 原文）不误报成功；连续多个前导 \uFEFF 折叠为单个 BOM
    let noop_res = handle_request(&edit_request_line(
        &root,
        &bom_file,
        "FIRST",
        "\u{FEFF}FIRST",
        false,
    ));
    assert_eq!(noop_res["ok"], json!(false));

    let multi_bom_res = handle_request(&edit_request_line(
        &root,
        &bom_file,
        "FIRST",
        "\u{FEFF}\u{FEFF}SECOND",
        false,
    ));
    assert_eq!(multi_bom_res["ok"], json!(true), "实际: {multi_bom_res}");
    assert_eq!(fs::read(&bom_file).unwrap(), b"\xEF\xBB\xBFSECOND\nsecond\nthird\r\n");

    // \u{FEFF}\nfoo\n 行号与 read 对齐（第 2 行）
    let bom_nl = root.join("bom-nl.txt");
    fs::write(&bom_nl, b"\xEF\xBB\xBF\nfoo\n").unwrap();
    let nl_res = handle_request(&edit_request_line(&root, &bom_nl, "foo", "bar", false));
    assert_eq!(nl_res["ok"], json!(true), "实际: {nl_res}");
    assert_eq!(nl_res["start_line"], json!(2));
    assert_eq!(fs::read(&bom_nl).unwrap(), b"\xEF\xBB\xBF\nbar\n");

    // 非 BOM 文件第 2 行含 \uFEFF，编辑后不误给文件头加 BOM
    let inner_bom = root.join("inner-bom.txt");
    fs::write(&inner_bom, "head\n\u{FEFF}body\n").unwrap();
    let inner_res = handle_request(&edit_request_line(&root, &inner_bom, "head", "HEAD", false));
    assert_eq!(inner_res["ok"], json!(true));
    assert_eq!(fs::read(&inner_bom).unwrap(), "HEAD\n\u{FEFF}body\n".as_bytes());

    // 2. NUL 字节二进制拦截，不修改原文件
    let nul_file = root.join("bin.dat");
    fs::write(&nul_file, b"abc\x00def").unwrap();
    let nul_res = handle_request(&edit_request_line(&root, &nul_file, "abc", "xyz", false));
    assert_eq!(nul_res["ok"], json!(false));
    let nul_err = nul_res["error"].as_str().unwrap();
    assert!(nul_err.contains("NUL") || nul_err.contains("二进制"), "实际: {nul_err}");
    assert_eq!(fs::read(&nul_file).unwrap(), b"abc\x00def");

    // 3. > 1 MiB 大文件未命中时跳过 miss_hint 并提示用 grep
    let huge = root.join("huge.txt");
    let line = "const needle = 12345;\n";
    let mut big_buf = String::with_capacity(1_100_000);
    big_buf.push_str(line);
    while big_buf.len() <= 1_048_576 {
        big_buf.push_str("padding_line_0123456789_abcdefghijklmnopqrstuvwxyz\n");
    }
    fs::write(&huge, &big_buf).unwrap();
    let big_miss = handle_request(&edit_request_line(
        &root,
        &huge,
        "const needle = 99999;",
        "const needle = 12345;",
        false,
    ));
    assert_eq!(big_miss["ok"], json!(false));
    let big_err = big_miss["error"].as_str().unwrap();
    assert!(big_err.contains("grep"), "实际: {big_err}");
    assert!(!big_err.contains("最接近的原文"), "大文件应跳过 miss_hint 扫描: {big_err}");

    cleanup(&root);
}

// ---------- 多路并发、双车道与按文件写锁测试 ----------

#[test]
fn concurrent_edits_same_file_do_not_lose_updates() {
    let root = temp_root("concurrent-edit-lock");
    let file = root.join("shared.txt");
    let initial = (0..12)
        .map(|i| format!("slot-{i}: before"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&file, &initial).unwrap();

    let handles: Vec<_> = (0..12)
        .map(|i| {
            let root = root.clone();
            let file = file.clone();
            thread::spawn(move || {
                handle_request(&edit_request_line(
                    &root,
                    &file,
                    &format!("slot-{i}: before"),
                    &format!("slot-{i}: after"),
                    false,
                ))
            })
        })
        .collect();

    for (i, h) in handles.into_iter().enumerate() {
        let resp = h.join().unwrap();
        assert_eq!(resp["ok"], json!(true), "第 {i} 个并发 edit 失败: {resp}");
    }
    let final_text = fs::read_to_string(&file).unwrap();
    for i in 0..12 {
        assert!(
            final_text.contains(&format!("slot-{i}: after")),
            "并发编辑丢失第 {i} 行改动:\n{final_text}"
        );
    }
    let canonical_file = fs::canonicalize(&file).unwrap();
    assert!(
        !file_lock::table().contains(&canonical_file),
        "锁释放后条目应自动清理"
    );
    cleanup(&root);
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
fn read_op_negative_offset_reads_tail_and_rejects_zero() {
    let root = temp_root("read-neg");
    let file = root.join("lines.txt");
    let content = (1..=10)
        .map(|i| format!("line-{i}"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&file, &content).unwrap();

    let tail = handle_request(
        &json!({
            "id": 1, "op": "read",
            "path": file.to_string_lossy(),
            "root": root.to_string_lossy(),
            "offset": -3
        })
        .to_string(),
    );
    assert_eq!(tail["ok"], json!(true));
    assert_eq!(tail["start_line"], json!(8));
    assert_eq!(tail["end_line"], json!(10));
    assert!(tail["content"].as_str().unwrap().contains("line-8"));
    assert!(tail["content"].as_str().unwrap().contains("line-10"));

    let clamped = handle_request(
        &json!({
            "id": 2, "op": "read",
            "path": file.to_string_lossy(),
            "root": root.to_string_lossy(),
            "offset": -99,
            "limit": 2
        })
        .to_string(),
    );
    assert_eq!(clamped["ok"], json!(true));
    assert_eq!(clamped["start_line"], json!(1));
    assert_eq!(clamped["end_line"], json!(2));

    let zero = handle_request(
        &json!({
            "id": 3, "op": "read",
            "path": file.to_string_lossy(),
            "root": root.to_string_lossy(),
            "offset": 0
        })
        .to_string(),
    );
    assert_eq!(zero["ok"], json!(false));
    assert!(zero["error"].as_str().unwrap().contains("0"));
    cleanup(&root);
}

#[test]
fn grep_op_accepts_single_file_within_sandbox() {
    if ripgrep::find_in_path().is_none() {
        return;
    }
    let root = temp_root("grep-file");
    let sub = root.join("src");
    fs::create_dir_all(&sub).unwrap();
    let target = sub.join("only.ts");
    fs::write(&target, "alpha\nconst needle = 42;\nomega\n").unwrap();
    fs::write(sub.join("other.ts"), "const needle = 99;\n").unwrap();

    let resp = handle_request(
        &json!({
            "id": 1, "op": "grep",
            "root": root.to_string_lossy(),
            "path": target.to_string_lossy(),
            "pattern": "needle"
        })
        .to_string(),
    );
    assert_eq!(resp["ok"], json!(true), "响应: {resp}");
    let matches = resp["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["path"], json!("src/only.ts"));
    assert_eq!(matches[0]["line"], json!(2));
    cleanup(&root);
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

#[test]
fn read_op_detects_media_magic_regardless_of_extension_and_omits_content() {
    let root = temp_root("read-media-magic");
    let png: &[u8] = &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D];
    let jpeg: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
    let webp: &[u8] = b"RIFF\x24\x00\x00\x00WEBPVP8 \x18\x00\x00\x00";
    let gif87: &[u8] = b"GIF87a\x01\x00\x01\x00\x00\x00\x00;";
    let gif89: &[u8] = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;";
    let pdf: &[u8] = b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n";

    let samples: [(&str, &[u8], &str); 6] = [
        ("no_ext_png", png, "image/png"),
        ("fake.txt", jpeg, "image/jpeg"),
        ("pic.bin", webp, "image/webp"),
        ("anim1", gif87, "image/gif"),
        ("anim2.md", gif89, "image/gif"),
        ("datasheet.unknown", pdf, "application/pdf"),
    ];

    for (idx, (name, bytes, expected_mime)) in samples.iter().enumerate() {
        let file = root.join(name);
        fs::write(&file, bytes).unwrap();
        let resp = handle_request(
            &json!({
                "id": idx + 1,
                "op": "read",
                "root": root.to_string_lossy(),
                "path": file.to_string_lossy()
            })
            .to_string(),
        );
        assert_eq!(resp["ok"], json!(true), "{name} 响应: {resp}");
        assert_eq!(resp["kind"], json!("media"), "{name} 响应: {resp}");
        assert_eq!(resp["mime_type"], json!(expected_mime), "{name} 响应: {resp}");
        assert_eq!(resp["bytes"], json!(bytes.len() as u64), "{name} 响应: {resp}");
        assert!(resp.get("data").is_none(), "read 阶段不得返回 data: {resp}");
        assert!(resp.get("content").is_none(), "read 媒体分支不得返回 content: {resp}");
    }

    // 同目录 canonical 静默恢复时，媒体分支同样返回 auto_matched_path
    let real_name = "diagram\u{202F}1\u{2019}s.png";
    fs::write(root.join(real_name), png).unwrap();
    let recovered = handle_request(
        &json!({
            "id": 99,
            "op": "read",
            "root": root.to_string_lossy(),
            "path": root.join("diagram 1's.png").to_string_lossy()
        })
        .to_string(),
    );
    assert_eq!(recovered["ok"], json!(true), "响应: {recovered}");
    assert_eq!(recovered["kind"], json!("media"));
    assert_eq!(recovered["mime_type"], json!("image/png"));
    assert_eq!(recovered["auto_matched_path"], json!(real_name));

    cleanup(&root);
}

#[test]
fn read_op_rejects_oversized_media_over_40mib_without_blocking_large_text() {
    let root = temp_root("read-media-40mib");
    let over_limit = 40 * 1024 * 1024 + 1;

    // 超 40 MiB 的 PDF 必须拒绝
    let big_pdf = root.join("huge.pdf");
    {
        use std::io::Write;
        let mut f = fs::File::create(&big_pdf).unwrap();
        f.write_all(b"%PDF-1.7\n").unwrap();
        f.set_len(over_limit as u64).unwrap();
    }
    let pdf_resp = handle_request(
        &json!({
            "id": 1,
            "op": "read",
            "root": root.to_string_lossy(),
            "path": big_pdf.to_string_lossy()
        })
        .to_string(),
    );
    assert_eq!(pdf_resp["ok"], json!(false), "超 40 MiB PDF 必须报错: {pdf_resp}");
    assert!(
        pdf_resp["error"].as_str().unwrap().contains("40 MiB"),
        "错误文案应说明 40 MiB 上限: {pdf_resp}"
    );

    // 超 40 MiB 的纯文本文件不受媒体大小上限影响，仍可正常分页读取
    let big_txt = root.join("huge.txt");
    {
        use std::io::Write;
        let mut f = fs::File::create(&big_txt).unwrap();
        let chunk = vec![b'a'; 1024 * 1024];
        f.write_all(b"first-line\n").unwrap();
        for _ in 0..41 {
            f.write_all(&chunk).unwrap();
            f.write_all(b"\n").unwrap();
        }
    }
    let txt_resp = handle_request(
        &json!({
            "id": 2,
            "op": "read",
            "root": root.to_string_lossy(),
            "path": big_txt.to_string_lossy(),
            "offset": 1,
            "limit": 1
        })
        .to_string(),
    );
    assert_eq!(txt_resp["ok"], json!(true), "超 40 MiB 纯文本应可正常分页读取: {txt_resp}");
    assert!(txt_resp["content"].as_str().unwrap().contains("first-line"));

    cleanup(&root);
}

#[test]
fn read_op_keeps_svg_as_text_and_rejects_docx_and_non_webp_riff() {
    let root = temp_root("read-media-exclusions");
    let svg = root.join("icon.svg");
    fs::write(&svg, "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>\n").unwrap();
    let svg_resp = handle_request(
        &json!({
            "id": 1,
            "op": "read",
            "root": root.to_string_lossy(),
            "path": svg.to_string_lossy()
        })
        .to_string(),
    );
    assert_eq!(svg_resp["ok"], json!(true));
    assert!(svg_resp.get("kind").is_none());
    assert!(svg_resp["content"].as_str().unwrap().contains("<svg"));

    // .docx (ZIP magic + NUL) 保持既有二进制拦截
    let docx = root.join("paper.docx");
    fs::write(&docx, b"PK\x03\x04\x14\x00\x00\x00\x08\x00word/document.xml").unwrap();
    let docx_resp = handle_request(
        &json!({
            "id": 2,
            "op": "read",
            "root": root.to_string_lossy(),
            "path": docx.to_string_lossy()
        })
        .to_string(),
    );
    assert_eq!(docx_resp["ok"], json!(false));
    assert!(docx_resp["error"].as_str().unwrap().contains("NUL"));

    // 非 WEBP 的 RIFF（如 WAV）保持既有二进制拦截
    let wav = root.join("clip.wav");
    fs::write(&wav, b"RIFF\x24\x00\x00\x00WAVEfmt \x10\x00\x00\x00").unwrap();
    let wav_resp = handle_request(
        &json!({
            "id": 3,
            "op": "read",
            "root": root.to_string_lossy(),
            "path": wav.to_string_lossy()
        })
        .to_string(),
    );
    assert_eq!(wav_resp["ok"], json!(false));
    assert!(wav_resp["error"].as_str().unwrap().contains("NUL"));

    cleanup(&root);
}

#[test]
fn read_media_bytes_op_reads_valid_media_and_enforces_sandbox_and_limits() {
    use base64::Engine as _;

    // 确认 read_media_bytes 归属 ordinary 车道，不占 control 车道
    assert!(!is_control_request(
        r#"{"id":1,"op":"read_media_bytes","root":"/tmp","path":"/tmp/a.png"}"#
    ));

    let root = temp_root("read-media-bytes");
    let png_bytes: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0xDE, 0xAD, 0xBE, 0xEF,
    ];
    let png_path = root.join("sample.png");
    fs::write(&png_path, png_bytes).unwrap();

    let ok_resp = handle_request(
        &json!({
            "id": 1,
            "op": "read_media_bytes",
            "root": root.to_string_lossy(),
            "path": png_path.to_string_lossy()
        })
        .to_string(),
    );
    assert_eq!(ok_resp["ok"], json!(true), "响应: {ok_resp}");
    assert_eq!(ok_resp["mime_type"], json!("image/png"));
    assert_eq!(ok_resp["bytes"], json!(png_bytes.len() as u64));
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(ok_resp["data"].as_str().unwrap())
        .unwrap();
    assert_eq!(decoded, png_bytes);

    // 非白名单文件被拒
    let txt_path = root.join("note.txt");
    fs::write(&txt_path, "hello world").unwrap();
    let non_media = handle_request(
        &json!({
            "id": 2,
            "op": "read_media_bytes",
            "root": root.to_string_lossy(),
            "path": txt_path.to_string_lossy()
        })
        .to_string(),
    );
    assert_eq!(non_media["ok"], json!(false));

    // 超 40 MiB 媒体被拒
    let big_png = root.join("big.png");
    {
        use std::io::Write;
        let mut f = fs::File::create(&big_png).unwrap();
        f.write_all(&png_bytes[..8]).unwrap();
        f.set_len(40 * 1024 * 1024 + 1).unwrap();
    }
    let over_resp = handle_request(
        &json!({
            "id": 3,
            "op": "read_media_bytes",
            "root": root.to_string_lossy(),
            "path": big_png.to_string_lossy()
        })
        .to_string(),
    );
    assert_eq!(over_resp["ok"], json!(false));

    // .. 越界被拒
    let esc_resp = handle_request(
        &json!({
            "id": 4,
            "op": "read_media_bytes",
            "root": root.to_string_lossy(),
            "path": root.join("..").join("escape.png").to_string_lossy()
        })
        .to_string(),
    );
    assert_eq!(esc_resp["ok"], json!(false));
    assert!(esc_resp["error"].as_str().unwrap().contains("路径越界"));

    // 逃逸符号链接被拒（若当前平台/权限允许创建）
    let outside = temp_root("read-media-outside");
    let secret_png = outside.join("secret.png");
    fs::write(&secret_png, png_bytes).unwrap();
    let link_path = root.join("escape-link.png");
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&secret_png, &link_path).is_ok();
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_file(&secret_png, &link_path).is_ok();
    if linked {
        let sym_resp = handle_request(
            &json!({
                "id": 5,
                "op": "read_media_bytes",
                "root": root.to_string_lossy(),
                "path": link_path.to_string_lossy()
            })
            .to_string(),
        );
        assert_eq!(sym_resp["ok"], json!(false));
        assert!(sym_resp["error"].as_str().unwrap().contains("路径越界"));
    }

    cleanup(&outside);
    cleanup(&root);
}
