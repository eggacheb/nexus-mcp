//! grep op：调用 ripgrep（`--json`）返回文件名、行号与匹配行内容。
//!
//! args 组合照搬 opencode `core/src/ripgrep.ts`：`--no-config --json --hidden
//! --no-messages`，附加 `--glob=!**/.git/**` 排除 .git 自身；截断采用
//! 「读到上限 +1 条就终止进程」的做法。不自己实现文件遍历。
//! 二进制文件由 rg 自身的 NUL 字节检测跳过，不会把乱码塞进结果。

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde::Deserialize;
use serde_json::{Value, json};

use super::ripgrep::resolve_rg;
use super::sandbox::{GrepTarget, display_rel_prefix, resolve_grep_target};
use super::{default_max_results, error_response};

/// 单行内容的字符数上限，对齐 opencode 的 MAX_LINE_CHARS
const MAX_LINE_CHARS: usize = 2_000;
/// grep 总输出字节上限（50 KB），停在完整匹配边界
const MAX_GREP_OUTPUT_BYTES: usize = 50 * 1024;
/// 单行子匹配展示上限（达到时标注 `100+`）
const MAX_LINE_SUBMATCHES: usize = 100;
/// grep 独立搜索超时（30 秒），在 `resolve_rg()` 返回后启动计时
const DEFAULT_GREP_TIMEOUT_MS: u64 = 30_000;
/// grep 超时上限（5 分钟），防止极端值导致超时计算溢出
const MAX_GREP_TIMEOUT_MS: u64 = 300_000;
/// 单条 `rg --json` 输出行的最大读取字节数（4 MiB），防止超长单行触发内存 DoS
const MAX_RG_JSON_LINE_BYTES: usize = 4 * 1024 * 1024;
/// grep 单次请求允许的最大前后上下文行数（主控 schema 与执行层共用单一真源）
pub const MAX_GREP_CONTEXT: u64 = 50;

fn default_grep_hidden() -> bool {
    true
}

#[derive(Deserialize, Default, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GrepOutputMode {
    #[default]
    Content,
    FilesWithMatches,
    Count,
}

#[derive(Deserialize)]
pub struct GrepRequest {
    id: u64,
    root: String,
    path: Option<String>,
    pattern: String,
    glob: Option<String>,
    #[serde(default)]
    ignore_case: bool,
    #[serde(default)]
    literal: bool,
    #[serde(default = "default_grep_hidden")]
    hidden: bool,
    #[serde(default)]
    output_mode: GrepOutputMode,
    #[serde(default)]
    context: u64,
    #[serde(default = "default_max_results")]
    max_results: u64,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

pub fn run_grep(request: &GrepRequest) -> Value {
    run_grep_inner(request, false)
}

fn run_grep_inner(request: &GrepRequest, force_immediate_timeout: bool) -> Value {
    let id = Some(request.id);
    // 只拦全空白，pattern 原样下发：首尾空格是合法正则语义，trim 会改语义
    if request.pattern.trim().is_empty() {
        return error_response(id, "pattern 不能为空");
    }
    let max_results = request.max_results.clamp(1, 1000);
    let context = request.context.min(MAX_GREP_CONTEXT);
    let (root_canonical, target) =
        match resolve_grep_target(&request.root, request.path.as_deref(), id) {
            Ok(pair) => pair,
            Err(response) => return response,
        };
    let (search_dir, target_arg) = match target {
        GrepTarget::File(file_path) => {
            let parent = file_path
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_else(|| root_canonical.clone());
            let name = file_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| ".".into());
            (parent, name)
        }
        GrepTarget::Dir(dir_path) => (dir_path, ".".into()),
    };
    let rg = match resolve_rg() {
        Ok(path) => path,
        Err(message) => return error_response(id, message),
    };

    let mut args: Vec<String> = vec![
        "--no-config".into(),
        "--json".into(),
        "--no-messages".into(),
    ];
    if request.hidden {
        args.push("--hidden".into());
    }
    if request.ignore_case {
        args.push("--ignore-case".into());
    }
    if request.literal {
        args.push("--fixed-strings".into());
    }
    if request.output_mode == GrepOutputMode::Content && context > 0 {
        args.push(format!("--context={context}"));
    }
    if let Some(glob) = request.glob.as_deref().map(str::trim).filter(|glob| !glob.is_empty()) {
        args.push(format!("--glob={glob}"));
    }
    args.push("--glob=!**/.git/**".into());
    args.push("--".into());
    args.push(request.pattern.clone());
    args.push(target_arg);

    let mut child = match Command::new(&rg)
        .args(&args)
        .current_dir(&search_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => return error_response(id, format!("启动 ripgrep 失败: {err}")),
    };
    let stdout = child.stdout.take().expect("stdout 已声明为 piped");
    let stderr_stream = child.stderr.take().expect("stderr 已声明为 piped");
    let child_arc = Arc::new(Mutex::new(child));
    let timeout_ms = request
        .timeout_ms
        .unwrap_or(DEFAULT_GREP_TIMEOUT_MS)
        .clamp(1, MAX_GREP_TIMEOUT_MS);
    let deadline = Instant::now()
        .checked_add(Duration::from_millis(timeout_ms))
        .unwrap_or_else(Instant::now);
    let timed_out = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let watchdog_child = Arc::clone(&child_arc);
    let watchdog_timed_out = Arc::clone(&timed_out);
    let watchdog_handle = thread::spawn(move || {
        let expired = if force_immediate_timeout {
            true
        } else {
            let wait = deadline.saturating_duration_since(Instant::now());
            matches!(
                done_rx.recv_timeout(wait),
                Err(mpsc::RecvTimeoutError::Timeout)
            )
        };
        if expired {
            watchdog_timed_out.store(true, Ordering::Release);
            if let Ok(mut c) = watchdog_child.lock() {
                let _ = c.kill();
            }
        }
    });
    let stderr_handle = thread::spawn(move || {
        let mut text = String::new();
        let mut reader = BufReader::new(stderr_stream);
        let _ = reader.read_to_string(&mut text);
        text
    });

    let kill_child = || {
        if let Ok(mut c) = child_arc.lock() {
            let _ = c.kill();
        }
    };

    let prefix = display_rel_prefix(&root_canonical, &search_dir);
    let mut matches: Vec<Value> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    let mut seen_files: HashSet<String> = HashSet::new();
    let mut counts: Vec<(String, u64)> = Vec::new();
    let mut count_index: HashMap<String, usize> = HashMap::new();
    let mut total_count_matches: u64 = 0;
    let mut match_count: u64 = 0;
    let mut used_bytes: usize = 0;
    let mut last_path = String::new();
    let mut truncated = false;
    let mut truncated_by_bytes = false;
    let mut reader = BufReader::new(stdout);
    let mut raw: Vec<u8> = Vec::new();
    loop {
        if timed_out.load(Ordering::Acquire) {
            break;
        }
        match read_bounded_line(&mut reader, &mut raw, MAX_RG_JSON_LINE_BYTES) {
            Ok(BoundedLine::Eof) | Err(_) => break,
            Ok(BoundedLine::OversizedSkipped) => continue,
            Ok(BoundedLine::Line) => {}
        }
        let line = String::from_utf8_lossy(&raw);
        let Ok(event) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        let event_type = event.get("type").and_then(Value::as_str);
        match request.output_mode {
            GrepOutputMode::FilesWithMatches => {
                if event_type != Some("match") {
                    continue;
                }
                if let Some(data) = event.get("data")
                    && let Some(display) = extract_display_path(data, &prefix)
                    && !seen_files.contains(&display)
                {
                    if files.len() as u64 >= max_results {
                        truncated = true;
                        kill_child();
                        break;
                    }
                    seen_files.insert(display.clone());
                    files.push(display);
                }
            }
            GrepOutputMode::Count => {
                if event_type != Some("match") {
                    continue;
                }
                if let Some(data) = event.get("data")
                    && let Some(display) = extract_display_path(data, &prefix)
                {
                    if let Some(&idx) = count_index.get(&display) {
                        counts[idx].1 += 1;
                        total_count_matches += 1;
                    } else {
                        if counts.len() as u64 >= max_results {
                            truncated = true;
                            kill_child();
                            break;
                        }
                        let idx = counts.len();
                        count_index.insert(display.clone(), idx);
                        counts.push((display, 1));
                        total_count_matches += 1;
                    }
                }
            }
            GrepOutputMode::Content => {
                let is_context = match event_type {
                    Some("match") => false,
                    Some("context") if context > 0 => true,
                    _ => continue,
                };
                if !is_context && match_count >= max_results {
                    truncated = true;
                    kill_child();
                    break;
                }
                if let Some(data) = event.get("data")
                    && let Some(row) = parse_match_row(data, &prefix, is_context)
                {
                    let row_path = row.get("path").and_then(Value::as_str).unwrap_or("");
                    let row_text = row.get("text").and_then(Value::as_str).unwrap_or("");
                    let header_cost = if row_path != last_path {
                        row_path.len() + 2
                    } else {
                        0
                    };
                    // 估算分组渲染后的该行字节数（含缩进、行号、可能的多匹配标注与换行）
                    let row_bytes = header_cost + row_text.len() + 48;
                    // 仅在已采集到至少 1 条真实匹配后才触发 50 KB 字节预算截断，防止 context>0 时前置长上下文导致 0 匹配
                    if match_count > 0 && used_bytes + row_bytes > MAX_GREP_OUTPUT_BYTES {
                        truncated = true;
                        truncated_by_bytes = true;
                        kill_child();
                        break;
                    }
                    if row_path != last_path {
                        last_path = row_path.to_string();
                    }
                    used_bytes += row_bytes;
                    if !is_context {
                        match_count += 1;
                    }
                    matches.push(row);
                }
            }
        }
    }
    drop(done_tx);
    let _ = watchdog_handle.join();
    let stderr_text = stderr_handle.join().unwrap_or_default();
    let wait_res = child_arc.lock().expect("rg 子进程锁不应中毒").wait();

    if timed_out.load(Ordering::Acquire) {
        return error_response(
            id,
            format!(
                "grep 搜索超过 {timeout_ms}ms 超时，已中止；请指定更小的 path、加 glob 过滤或换更精确的 pattern 后重试"
            ),
        );
    }

    if !truncated {
        match wait_res {
            // rg 退出码约定：0 有匹配，1 无匹配，2 出错。个别文件的遍历错误
            // （权限、悬空链接等）也让 rg 以 2 收场——`--no-messages` 会吞掉
            // 这些 stderr。只有参数本身被拒（正则/glob 语法）才把整次搜索
            // 当失败；其余按 opencode 的口径容错，返回已收集到的结果。
            Ok(status) if status.code() == Some(2) => {
                if is_rg_argument_error(&stderr_text) {
                    return error_response(id, diagnose_rg_error(&stderr_text));
                }
            }
            Ok(_) => {}
            Err(err) => return error_response(id, format!("等待 ripgrep 退出失败: {err}")),
        }
    }

    match request.output_mode {
        GrepOutputMode::FilesWithMatches => json!({
            "id": request.id, "ok": true,
            "output_mode": "files_with_matches",
            "matches": [],
            "files": files,
            "truncated": truncated,
        }),
        GrepOutputMode::Count => {
            let items: Vec<Value> = counts
                .into_iter()
                .map(|(path, count)| json!({ "path": path, "count": count }))
                .collect();
            json!({
                "id": request.id, "ok": true,
                "output_mode": "count",
                "matches": [],
                "counts": items,
                "total_matches": total_count_matches,
                "truncated": truncated,
            })
        }
        GrepOutputMode::Content => json!({
            "id": request.id, "ok": true,
            "output_mode": "content",
            "matches": matches,
            "truncated": truncated,
            "truncated_by_bytes": truncated_by_bytes,
        }),
    }
}

enum BoundedLine {
    Eof,
    Line,
    OversizedSkipped,
}

/// 按单行上限读取一行（含 `\n`）；若单行超过 `max_bytes`，丢弃该行剩余字节直至换行符，避免超长 JSON 行触发内存 DoS。
fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<BoundedLine> {
    buf.clear();
    loop {
        let available = match reader.fill_buf() {
            Ok(slice) => slice,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        if available.is_empty() {
            return Ok(if buf.is_empty() {
                BoundedLine::Eof
            } else {
                BoundedLine::Line
            });
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len() + take <= max_bytes {
                buf.extend_from_slice(&available[..take]);
                reader.consume(take);
                return Ok(BoundedLine::Line);
            }
            reader.consume(take);
            buf.clear();
            return Ok(BoundedLine::OversizedSkipped);
        }
        let len = available.len();
        if buf.len() + len <= max_bytes {
            buf.extend_from_slice(available);
            reader.consume(len);
        } else {
            reader.consume(len);
            buf.clear();
            loop {
                let tail = match reader.fill_buf() {
                    Ok(slice) => slice,
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(err) => return Err(err),
                };
                if tail.is_empty() {
                    return Ok(BoundedLine::OversizedSkipped);
                }
                if let Some(pos) = tail.iter().position(|&b| b == b'\n') {
                    reader.consume(pos + 1);
                    return Ok(BoundedLine::OversizedSkipped);
                }
                let n = tail.len();
                reader.consume(n);
            }
        }
    }
}

fn extract_display_path(data: &Value, prefix: &str) -> Option<String> {
    let raw_path = decode_payload(data.get("path")?)?;
    let rel = raw_path
        .strip_prefix("./")
        .or_else(|| raw_path.strip_prefix(".\\"))
        .unwrap_or(&raw_path)
        .replace('\\', "/");
    Some(if prefix.is_empty() {
        rel
    } else {
        format!("{prefix}/{rel}")
    })
}

/// rg 的 JSON 载荷字段：正常是 `text`，非 UTF-8 行是 base64 的 `bytes`
/// （rg 对非法 UTF-8 数据走 base64，解码后按 UTF-8 宽松处理）。
fn decode_payload(value: &Value) -> Option<String> {
    let object = value.as_object()?;
    if let Some(text) = object.get("text").and_then(Value::as_str) {
        return Some(text.to_string());
    }
    let encoded = object.get("bytes").and_then(Value::as_str)?;
    let decoded = base64::engine::general_purpose::STANDARD.decode(encoded).ok()?;
    Some(String::from_utf8_lossy(&decoded).into_owned())
}

/// match/context 事件 → { path, line, text, is_context?, line_matches?, line_truncated? }。
/// 路径统一成相对沙箱根、正斜杠，rg 以 `.` 为搜索路径时输出带 `./`（Windows 下 `.\`）前缀，一并剥掉。
fn parse_match_row(data: &Value, prefix: &str, is_context: bool) -> Option<Value> {
    let display = extract_display_path(data, prefix)?;
    let line_number = data.get("line_number")?.as_u64()?;
    let raw_line = decode_payload(data.get("lines")?)?;
    if is_context {
        let (text, line_truncated) = clamp_line_centered(&raw_line, None);
        let mut row = json!({
            "path": display,
            "line": line_number,
            "text": text,
            "is_context": true,
        });
        if line_truncated {
            row["line_truncated"] = json!(true);
        }
        Some(row)
    } else {
        let submatches = data.get("submatches").and_then(Value::as_array);
        let first_start = submatches
            .and_then(|arr| arr.first())
            .and_then(|m| m.get("start"))
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        let submatch_count = submatches.map_or(1, |arr| arr.len().min(MAX_LINE_SUBMATCHES));
        let (text, line_truncated) = clamp_line_centered(&raw_line, first_start);
        let mut row = json!({
            "path": display,
            "line": line_number,
            "text": text,
            "line_matches": submatch_count,
        });
        if line_truncated {
            row["line_truncated"] = json!(true);
        }
        Some(row)
    }
}

/// rg 给的行带行尾换行，剥掉后超过 `MAX_LINE_CHARS` 时按首个匹配点居中切出 2,000 字符窗口
/// （严守 UTF-8 字符边界，两端按需补 `...`）；无匹配点（如上下文行）则保留行首 2,000 字符。
fn clamp_line_centered(raw: &str, first_match_byte_start: Option<usize>) -> (String, bool) {
    let line = raw.trim_end_matches(['\n', '\r']);
    // 字节数不超过字符上限时，字符数必然也不超过上限（ASCII/UTF-8 皆成立）
    if line.len() <= MAX_LINE_CHARS {
        return (line.to_string(), false);
    }
    let char_indices: Vec<usize> = line.char_indices().map(|(byte_idx, _)| byte_idx).collect();
    let char_count = char_indices.len();
    if char_count <= MAX_LINE_CHARS {
        return (line.to_string(), false);
    }

    let (start_char, end_char) = match first_match_byte_start {
        Some(byte_start) => {
            let match_char = char_indices
                .partition_point(|&b| b < byte_start)
                .min(char_count - 1);
            let half = MAX_LINE_CHARS / 2;
            let mut start = match_char.saturating_sub(half);
            let mut end = start + MAX_LINE_CHARS;
            if end > char_count {
                end = char_count;
                start = end.saturating_sub(MAX_LINE_CHARS);
            }
            (start, end)
        }
        None => (0, MAX_LINE_CHARS),
    };

    let start_byte = char_indices[start_char];
    let end_byte = if end_char < char_count {
        char_indices[end_char]
    } else {
        line.len()
    };
    let slice = &line[start_byte..end_byte];
    let mut out = String::with_capacity(slice.len() + 6);
    if start_char > 0 {
        out.push_str("...");
    }
    out.push_str(slice);
    if end_char < char_count {
        out.push_str("...");
    }
    (out, true)
}

/// rg 退出码 2 时区分「参数被拒」与「遍历容错」：只有参数错误（正则/glob
/// 语法、未知参数）才值得把整次搜索当失败。`--no-messages` 只吞遍历类
/// stderr，参数错误一定落在 stderr 上。
fn is_rg_argument_error(stderr: &str) -> bool {
    let lowered = stderr.to_lowercase();
    lowered.contains("regex parse error")
        || lowered.contains("error parsing regex")
        || lowered.contains("error parsing glob")
        || lowered.contains("unrecognized")
}

/// 参数被拒时把 stderr 原样透出方便改参数。
fn diagnose_rg_error(stderr: &str) -> String {
    let trimmed = stderr.trim();
    if trimmed.is_empty() {
        "ripgrep 异常退出（退出码 2）。请检查 pattern 是否是合法正则、glob 参数是否正确。".to_string()
    } else {
        format!("ripgrep 拒绝了搜索参数: {trimmed}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centered_window_preserves_multibyte_chinese_utf8_boundaries() {
        // 构造含 3 字节中文字符的超长行（共 3000+ 字符），命中词位于中间
        let prefix = "汉".repeat(1500);
        let needle = "目标关键字";
        let suffix = "字".repeat(1500);
        let line = format!("{prefix}{needle}{suffix}\r\n");
        let byte_start = prefix.len();

        let (window, truncated) = clamp_line_centered(&line, Some(byte_start));
        assert!(truncated);
        assert!(window.starts_with("..."));
        assert!(window.ends_with("..."));
        assert!(window.contains(needle));
        assert!(!window.contains('\u{FFFD}'));
        // 去掉两端 "..." 后字符数正好等于 MAX_LINE_CHARS
        let inner = window.strip_prefix("...").unwrap().strip_suffix("...").unwrap();
        assert_eq!(inner.chars().count(), MAX_LINE_CHARS);

        // 命中位于行尾附近：仅左侧补 "..."，右侧不补
        let near_end_prefix = "甲".repeat(2500);
        let near_end = format!("{near_end_prefix}尾标");
        let (end_win, end_trunc) = clamp_line_centered(&near_end, Some(near_end_prefix.len()));
        assert!(end_trunc);
        assert!(end_win.starts_with("..."));
        assert!(!end_win.ends_with("..."));
        assert!(end_win.ends_with("尾标"));

        // 命中位于行首附近：仅右侧补 "..."，左侧不补
        let near_start = format!("首标{}", "乙".repeat(2500));
        let (start_win, start_trunc) = clamp_line_centered(&near_start, Some(0));
        assert!(start_trunc);
        assert!(!start_win.starts_with("..."));
        assert!(start_win.ends_with("..."));
        assert!(start_win.starts_with("首标"));
    }

    #[test]
    fn grep_timeout_returns_explicit_error_not_empty_result() {
        let req = GrepRequest {
            id: 1,
            root: env!("CARGO_MANIFEST_DIR").to_string(),
            path: None,
            pattern: "fn".to_string(),
            glob: None,
            ignore_case: false,
            literal: false,
            hidden: true,
            output_mode: GrepOutputMode::Content,
            context: 0,
            max_results: 100,
            timeout_ms: Some(1),
        };
        let resp = run_grep_inner(&req, true);
        assert_eq!(resp["ok"], json!(false));
        let err = resp["error"].as_str().unwrap();
        assert!(err.contains("超时"), "实际: {err}");
        assert!(err.contains("path"), "实际: {err}");
    }
}
