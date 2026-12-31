//! 文件工具处理器：`read`、`write`、`edit`、`glob`、`grep`（统一对外入口，复用 `glob_search` 与 `grep_search`）。

pub(crate) use crate::glob_search::{GlobRequest, run_glob};
pub(crate) use crate::grep_search::{GrepRequest, run_grep};

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::edit_match::{
    CRLF, Match, MatchTier, find_occurrences, match_view_with_tier, miss_hint, region_replacement,
};
use crate::error_response;
use crate::file_lock;
use crate::media_ops::{MediaProbe, probe_open_file};
use crate::sandbox::{
    ReadTarget, list_sandbox_dir_entries, open_read_target, open_within_sandbox,
    resolve_write_target,
};
use crate::string::take_chars_and_bytes;

/// read 单次返回行数上限，与工具 schema 的 limit 上限一致（防御性重复）
const MAX_READ_LINES: u64 = 2_000;
/// read 目录模式未传 limit 时的默认返回项数
const DEFAULT_READ_DIR_LIMIT: u64 = 200;
/// read 正 offset 超出文件末尾时自动回退读取的末尾最大行数
const BEYOND_EOF_FALLBACK_LINES: u64 = 100;
/// read 单行自身超过 max_output_bytes 时位于首行的字符摘录上限
const SINGLE_LINE_EXCERPT_CHARS: usize = 2_000;
/// read 的 max_output_bytes 缺省值，与配置 maxOutputBytes 的默认值一致
const DEFAULT_READ_MAX_OUTPUT_BYTES: u64 = 64 * 1024;
/// read / edit 文本文件整文件读入内存上限（32 MiB），防止大文件触发 OOM
const MAX_TEXT_READ_BYTES: usize = 32 * 1024 * 1024;
const UTF8_BOM: &[u8; 3] = b"\xEF\xBB\xBF";
/// edit 未命中时执行 miss_hint 全文扫描的原始文件字节上限（1 MiB）
const EDIT_MISS_HINT_MAX_BYTES: usize = 1_048_576;
/// 单处 edit 成功后附带改动区间前后各 2 行的上下文行数
const EDIT_SNIPPET_CONTEXT_LINES: u64 = 2;
/// edit 成功片段单行最大字符数（按 UTF-8 字符边界截断防刷屏）
const EDIT_SNIPPET_MAX_LINE_CHARS: usize = 200;
/// edit 多匹配失败时附带预览的最多处数（超限时取前 3 处 + 最后 2 处头尾采样）与单行最大字符数
const EDIT_MULTIMATCH_PREVIEW_LIMIT: usize = 5;
const EDIT_MULTIMATCH_HEAD_COUNT: usize = 3;
const EDIT_MULTIMATCH_TAIL_COUNT: usize = 2;
const EDIT_MULTIMATCH_PRE_CONTEXT_LINES: usize = 2;
const EDIT_MULTIMATCH_OUTER_SCAN_LIMIT: usize = 240;
const EDIT_MULTIMATCH_PREVIEW_CHARS: usize = 120;

/// read 请求体。path 由协议层解析成根目录内的绝对路径，root 是沙箱根；
/// 执行器仍做权威校验（词法 + 真实路径两道），不信任协议层的解析结果。
#[derive(Deserialize)]
pub(crate) struct ReadRequest {
    pub(crate) id: u64,
    pub(crate) path: String,
    pub(crate) root: String,
    pub(crate) offset: Option<i64>,
    pub(crate) limit: Option<u64>,
    #[serde(default = "default_read_max_output_bytes")]
    pub(crate) max_output_bytes: u64,
}

fn default_read_max_output_bytes() -> u64 {
    DEFAULT_READ_MAX_OUTPUT_BYTES
}

/// write 请求体。整文件覆盖写，内容按原样字节落盘（保留传入的换行风格）。
#[derive(Deserialize)]
pub(crate) struct WriteRequest {
    pub(crate) id: u64,
    pub(crate) path: String,
    pub(crate) root: String,
    pub(crate) content: String,
}

/// 单条多段 edit 片段（开启 deny_unknown_fields 拦截未知键与拼写错位）。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EditHunk {
    pub(crate) old_string: String,
    pub(crate) new_string: String,
    #[serde(default)]
    pub(crate) replace_all: bool,
}

/// edit 请求体。支持单段 `old_string`/`new_string` 或批量 `edits` 数组（二选一互斥）；
/// 匹配与行尾保真算法见 edit_match。
#[derive(Deserialize)]
pub(crate) struct EditRequest {
    pub(crate) id: u64,
    pub(crate) path: String,
    pub(crate) root: String,
    #[serde(default)]
    pub(crate) old_string: Option<String>,
    #[serde(default)]
    pub(crate) new_string: Option<String>,
    #[serde(default)]
    pub(crate) replace_all: Option<bool>,
    #[serde(default)]
    pub(crate) edits: Option<Vec<EditHunk>>,
}

/// read 与 edit 共用的 UTF-8 文本读取：先拦 NUL 二进制，再做 UTF-8 解码并识别单个前导 UTF-8 BOM。
struct Utf8FileText {
    raw: String,
    had_bom: bool,
}

impl Utf8FileText {
    fn text(&self) -> &str {
        if self.had_bom {
            &self.raw['\u{FEFF}'.len_utf8()..]
        } else {
            &self.raw
        }
    }
}

fn decode_utf8_text_bytes(
    bytes: Vec<u8>,
    display_path: &str,
    tool_name: &str,
    id: Option<u64>,
) -> Result<Utf8FileText, Value> {
    if bytes.contains(&0) {
        let size = bytes.len();
        return Err(error_response(
            id,
            format!(
                "文件包含 NUL 字节，疑似二进制文件（{size} 字节），{tool_name} 只支持 UTF-8 文本: {display_path}；如需查看文件类型或元信息，请用 bash（如 file / ls -lh）排查"
            ),
        ));
    }
    let raw = match String::from_utf8(bytes) {
        Ok(t) => t,
        Err(_) => {
            return Err(error_response(
                id,
                format!("文件不是有效的 UTF-8 文本，{tool_name} 只支持 UTF-8 编码: {display_path}"),
            ));
        }
    };
    let had_bom = raw.starts_with('\u{FEFF}');
    Ok(Utf8FileText { raw, had_bom })
}

fn read_utf8_text_file(
    canonical: &Path,
    display_path: &str,
    tool_name: &str,
    id: Option<u64>,
) -> Result<Utf8FileText, Value> {
    let file = match fs::File::open(canonical) {
        Ok(f) => f,
        Err(err) => return Err(error_response(id, format!("读取文件失败: {display_path} ({err})"))),
    };
    read_utf8_text_from_open_file(file, Vec::new(), display_path, tool_name, id)
}

fn read_utf8_text_from_open_file(
    file: fs::File,
    mut bytes: Vec<u8>,
    display_path: &str,
    tool_name: &str,
    id: Option<u64>,
) -> Result<Utf8FileText, Value> {
    if bytes.len() > MAX_TEXT_READ_BYTES {
        return Err(error_response(
            id,
            format!(
                "文本文件超过 {MAX_TEXT_READ_BYTES} 字节（32 MiB）上限，{tool_name} 拒绝整文件读入内存: {display_path}"
            ),
        ));
    }
    let limit = (MAX_TEXT_READ_BYTES - bytes.len() + 1) as u64;
    if let Ok(meta) = file.metadata() {
        let remaining = (meta.len() as usize)
            .saturating_sub(bytes.len())
            .min(MAX_TEXT_READ_BYTES - bytes.len() + 1);
        let _ = bytes.try_reserve(remaining);
    }
    if let Err(err) = file.take(limit).read_to_end(&mut bytes) {
        return Err(error_response(
            id,
            format!("读取文件失败: {display_path} ({err})"),
        ));
    }
    if bytes.len() > MAX_TEXT_READ_BYTES {
        return Err(error_response(
            id,
            format!(
                "文本文件超过 {MAX_TEXT_READ_BYTES} 字节（32 MiB）上限，{tool_name} 拒绝整文件读入内存: {display_path}；如需查看大文件局部内容，请改用 bash（如 head / tail / sed）或 grep"
            ),
        ));
    }
    decode_utf8_text_bytes(bytes, display_path, tool_name, id)
}

pub(crate) fn run_read(request: &ReadRequest) -> Value {
    let id = Some(request.id);
    match open_read_target(&request.root, &request.path, id) {
        Ok(ReadTarget::File {
            canonical,
            rel_path,
            auto_matched,
        }) => run_read_file(request, &canonical, &rel_path, auto_matched),
        Ok(ReadTarget::Dir {
            root_canonical,
            dir_canonical,
            rel_path,
        }) => run_read_dir(request, &root_canonical, &dir_canonical, &rel_path),
        Err(response) => response,
    }
}

fn run_read_dir(
    request: &ReadRequest,
    root_canonical: &Path,
    dir_canonical: &Path,
    rel_path: &str,
) -> Value {
    let id = Some(request.id);
    let raw_offset = request.offset.unwrap_or(1);
    if raw_offset == 0 {
        return error_response(id, "offset 不能为 0（目录模式仅支持正数，从 1 开始）");
    }
    if raw_offset < 0 {
        return error_response(id, "目录模式不支持负 offset（负偏移仅适用于文件）");
    }
    let raw_entries = match list_sandbox_dir_entries(root_canonical, dir_canonical) {
        Ok(entries) => entries,
        Err(err) => return error_response(id, format!("读取目录失败: {rel_path} ({err})")),
    };
    struct DirEntryItem {
        is_dir: bool,
        lower: String,
        display: String,
    }
    let mut items: Vec<DirEntryItem> = raw_entries
        .into_iter()
        .map(|(raw_name, is_dir)| {
            let lower = raw_name.to_lowercase();
            let display = if is_dir {
                format!("{raw_name}/")
            } else {
                raw_name
            };
            DirEntryItem {
                is_dir,
                lower,
                display,
            }
        })
        .collect();
    // 排序：目录优先 + 大小写不敏感字母序 + 原名稳定决胜
    items.sort_by(|a, b| {
        (!a.is_dir)
            .cmp(&(!b.is_dir))
            .then_with(|| a.lower.cmp(&b.lower))
            .then_with(|| a.display.cmp(&b.display))
    });

    let total = items.len() as u64;
    let offset = raw_offset as u64;
    let limit = request
        .limit
        .unwrap_or(DEFAULT_READ_DIR_LIMIT)
        .clamp(1, MAX_READ_LINES);
    if total == 0 || offset > total {
        return json!({
            "id": request.id,
            "ok": true,
            "kind": "directory",
            "entries": [],
            "total_entries": total,
            "start_entry": 0,
            "end_entry": 0,
            "omitted_entries": 0
        });
    }

    let selected_start = (offset - 1) as usize;
    let selected_end = (offset - 1).saturating_add(limit).min(total) as usize;
    let max_bytes = request.max_output_bytes.max(1) as usize;
    let mut page: Vec<String> = Vec::new();
    let mut bytes_used = 0usize;
    for item in &items[selected_start..selected_end] {
        let need = if page.is_empty() {
            item.display.len()
        } else {
            item.display.len() + 1
        };
        if !page.is_empty() && bytes_used + need > max_bytes {
            break;
        }
        bytes_used += need;
        page.push(item.display.clone());
    }
    let rendered = page.len();
    let end_entry = (selected_start + rendered) as u64;
    let omitted_entries = (selected_end - selected_start - rendered) as u64;
    json!({
        "id": request.id,
        "ok": true,
        "kind": "directory",
        "entries": page,
        "total_entries": total,
        "start_entry": offset,
        "end_entry": end_entry,
        "omitted_entries": omitted_entries
    })
}

fn run_read_file(
    request: &ReadRequest,
    canonical: &Path,
    rel_path: &str,
    auto_matched: bool,
) -> Value {
    let id = Some(request.id);
    if request.offset == Some(0) {
        return error_response(id, "offset 不能为 0（正数从 1 开始，负数表示从文件末尾倒数）");
    }
    let file = match probe_open_file(canonical, rel_path, id) {
        Ok(MediaProbe::Media {
            mime_type,
            bytes,
            dimensions,
        }) => {
            let mut resp = serde_json::Map::new();
            resp.insert("id".into(), json!(request.id));
            resp.insert("ok".into(), json!(true));
            resp.insert("kind".into(), json!("media"));
            resp.insert("mime_type".into(), json!(mime_type));
            resp.insert("bytes".into(), json!(bytes));
            if let Some((w, h)) = dimensions {
                resp.insert("width".into(), json!(w));
                resp.insert("height".into(), json!(h));
            }
            if auto_matched {
                resp.insert("auto_matched_path".into(), json!(rel_path));
            }
            return Value::Object(resp);
        }
        Ok(MediaProbe::NotMedia { file, prefix }) => {
            match read_utf8_text_from_open_file(file, prefix, rel_path, "read", id) {
                Ok(f) => f,
                Err(response) => return response,
            }
        }
        Err(response) => return response,
    };
    // 仅剥离文件开头单个前导 UTF-8 BOM（与 edit 保持一致），正文行内 \uFEFF 保留
    let text = file.text();
    let has_crlf = text.contains("\r\n");

    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len() as u64;
    let raw_offset = request.offset.unwrap_or(1);
    if total == 0 {
        let mut resp = serde_json::Map::new();
        resp.insert("id".into(), json!(request.id));
        resp.insert("ok".into(), json!(true));
        resp.insert("content".into(), json!(""));
        resp.insert("total_lines".into(), json!(0));
        resp.insert("start_line".into(), json!(0));
        resp.insert("end_line".into(), json!(0));
        resp.insert("omitted_lines".into(), json!(0));
        resp.insert("truncated_line_bytes".into(), json!(0));
        if file.had_bom {
            resp.insert("has_bom".into(), json!(true));
        }
        if has_crlf {
            resp.insert("has_crlf".into(), json!(true));
        }
        if auto_matched {
            resp.insert("auto_matched_path".into(), json!(rel_path));
        }
        return Value::Object(resp);
    }

    let limit = request.limit.unwrap_or(MAX_READ_LINES).clamp(1, MAX_READ_LINES);
    let (offset, effective_limit, offset_fallback_from): (u64, u64, Option<u64>) = if raw_offset < 0
    {
        (
            total.saturating_sub(raw_offset.unsigned_abs()) + 1,
            limit,
            None,
        )
    } else {
        let req_offset = raw_offset as u64;
        if req_offset > total {
            let tail_count = limit.min(BEYOND_EOF_FALLBACK_LINES);
            (
                total.saturating_sub(tail_count) + 1,
                tail_count,
                Some(req_offset),
            )
        } else {
            (req_offset, limit, None)
        }
    };
    let selected_start = (offset - 1) as usize;
    let selected_end = (offset - 1).saturating_add(effective_limit).min(total) as usize;

    // 逐行渲染行号；普通长行只要整行可放进 max_bytes 就完整返回；
    // 单行自身超过 max_bytes 时：位于中间行停在上一行并提示 offset=N，位于首行按 2000 字符 + 剩余字节双上限摘录
    let max_bytes = request.max_output_bytes.max(1) as usize;
    let mut content = String::new();
    let mut rendered = 0usize;
    let mut truncated_line_bytes: u64 = 0;
    let mut oversized_line_bytes: Option<u64> = None;
    let mut oversized_next_line: Option<u64> = None;
    for (index, line) in lines[selected_start..selected_end].iter().enumerate() {
        let number = selected_start + index + 1;
        let piece = format!("{number:>6}\t{line}\n");
        if content.len() + piece.len() > max_bytes {
            if rendered == 0 {
                let prefix = format!("{number:>6}\t");
                let budget = max_bytes
                    .saturating_sub(content.len())
                    .saturating_sub(prefix.len() + 1);
                let shown = take_chars_and_bytes(line, SINGLE_LINE_EXCERPT_CHARS, budget);
                truncated_line_bytes = line.len().saturating_sub(shown.len()) as u64;
                oversized_line_bytes = Some(line.len() as u64);
                content.push_str(&format!("{prefix}{shown}\n"));
                rendered = 1;
            } else if piece.len() > max_bytes {
                oversized_next_line = Some(number as u64);
            }
            break;
        }
        content.push_str(&piece);
        rendered += 1;
    }
    let omitted = (selected_end - selected_start - rendered) as u64;
    let end_line = (selected_start + rendered) as u64;
    let mut resp = serde_json::Map::new();
    resp.insert("id".into(), json!(request.id));
    resp.insert("ok".into(), json!(true));
    resp.insert("content".into(), json!(content.trim_end_matches('\n')));
    resp.insert("total_lines".into(), json!(total));
    resp.insert("start_line".into(), json!(offset));
    resp.insert("end_line".into(), json!(end_line));
    resp.insert("omitted_lines".into(), json!(omitted));
    resp.insert("truncated_line_bytes".into(), json!(truncated_line_bytes));
    if let Some(from) = offset_fallback_from {
        resp.insert("offset_fallback_from".into(), json!(from));
    }
    if let Some(orig_bytes) = oversized_line_bytes {
        resp.insert("oversized_line_bytes".into(), json!(orig_bytes));
    }
    if let Some(next_line) = oversized_next_line {
        resp.insert("oversized_next_line".into(), json!(next_line));
    }
    if file.had_bom {
        resp.insert("has_bom".into(), json!(true));
    }
    if has_crlf {
        resp.insert("has_crlf".into(), json!(true));
    }
    if auto_matched {
        resp.insert("auto_matched_path".into(), json!(rel_path));
    }
    Value::Object(resp)
}

pub(crate) fn run_write(request: &WriteRequest) -> Value {
    let target = match resolve_write_target(&request.root, &request.path, Some(request.id)) {
        Ok(t) => t,
        Err(response) => return response,
    };
    let _guard = file_lock::acquire(&target.lock_path);
    write_bytes(request, &target.write_path, &target.rel_path)
}

static ATOMIC_WRITE_SEQ: AtomicU64 = AtomicU64::new(1);

fn atomic_write_bytes(target: &Path, bytes: &[u8]) -> io::Result<()> {
    struct TempFileGuard {
        path: std::path::PathBuf,
        committed: bool,
    }
    impl Drop for TempFileGuard {
        fn drop(&mut self) {
            if !self.committed {
                let _ = fs::remove_file(&self.path);
            }
        }
    }

    let orig_perms = fs::metadata(target).ok().map(|m| m.permissions());
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let pid = std::process::id();

    let (part_path, mut file) = {
        let mut last_err = None;
        let mut opened = None;
        for _ in 0..5 {
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let seq = ATOMIC_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!(".nexus-tmp-{pid}-{ts}-{seq}.part"));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(f) => {
                    opened = Some((candidate, f));
                    break;
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    last_err = Some(err);
                }
                Err(err) => return Err(err),
            }
        }
        match opened {
            Some(pair) => pair,
            None => {
                return Err(last_err.unwrap_or_else(|| {
                    io::Error::new(io::ErrorKind::AlreadyExists, "failed to create unique temp file")
                }));
            }
        }
    };

    let mut guard = TempFileGuard {
        path: part_path.clone(),
        committed: false,
    };

    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);

    if let Some(perms) = orig_perms {
        let _ = fs::set_permissions(&part_path, perms);
    }

    let attempts = if cfg!(windows) { 5 } else { 1 };
    let mut last_err = None;
    for i in 0..attempts {
        match fs::rename(&part_path, target) {
            Ok(()) => {
                guard.committed = true;
                return Ok(());
            }
            Err(err) => {
                if i + 1 < attempts {
                    std::thread::sleep(std::time::Duration::from_millis(25));
                    last_err = Some(err);
                    continue;
                }
                return Err(err);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("rename failed")))
}

/// 整文件覆盖写：内容原样字节落盘，UTF-8 编码，换行风格保持传入形态；
/// 若覆盖的已有文件带 UTF-8 BOM 则自动保留单个 BOM，并回报新建/覆盖状态。
fn write_bytes(request: &WriteRequest, path: &Path, rel_path: &str) -> Value {
    let (existed, preserve_bom) = match fs::File::open(path) {
        Ok(mut f) => {
            let mut head = [0u8; 3];
            let n = f.read(&mut head).unwrap_or(0);
            (true, n == 3 && &head == UTF8_BOM)
        }
        Err(_) => (false, false),
    };
    let content_bytes = request.content.as_bytes();
    let need_bom = preserve_bom && !content_bytes.starts_with(UTF8_BOM);
    let (bytes_written, result) = if need_bom {
        let mut combined = Vec::with_capacity(UTF8_BOM.len() + content_bytes.len());
        combined.extend_from_slice(UTF8_BOM);
        combined.extend_from_slice(content_bytes);
        let len = combined.len();
        (len, atomic_write_bytes(path, &combined))
    } else {
        (content_bytes.len(), atomic_write_bytes(path, content_bytes))
    };
    // 与 read 保持一致：仅剥离单个前导 UTF-8 BOM 统计行数
    let lines_written = request
        .content
        .strip_prefix('\u{FEFF}')
        .unwrap_or(&request.content)
        .lines()
        .count() as u64;
    match result {
        Ok(()) => json!({
            "id": request.id, "ok": true,
            "created": !existed,
            "bytes_written": bytes_written,
            "lines_written": lines_written
        }),
        Err(err) => error_response(Some(request.id), format!("写入文件失败: {rel_path} ({err})")),
    }
}

/// 按 UTF-8 字符数截断单行文本；超过上限时保留前 `max_chars` 字符并附 `...`。
fn truncate_line_chars(line: &str, max_chars: usize) -> String {
    match line.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => format!("{}...", &line[..byte_idx]),
        None => line.to_string(),
    }
}

fn leading_indent_cols(line: &str) -> usize {
    let mut cols = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => cols += 1,
            '\t' => cols += 4,
            _ => break,
        }
    }
    cols
}

fn strip_visibility_and_qualifiers(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim_start();
        if let Some(rest) = trimmed.strip_prefix("pub(")
            && let Some(close_idx) = rest.find(')')
        {
            s = &rest[close_idx + 1..];
            continue;
        }
        let mut stripped_any = false;
        for kw in [
            "pub ",
            "export ",
            "default ",
            "async ",
            "unsafe ",
            "const ",
            "static ",
        ] {
            if let Some(rest) = trimmed.strip_prefix(kw) {
                s = rest;
                stripped_any = true;
                break;
            }
        }
        if stripped_any {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("extern ") {
            let after_ext = rest.trim_start();
            if let Some(q_rest) = after_ext.strip_prefix('"')
                && let Some(end_q) = q_rest.find('"')
            {
                s = &q_rest[end_q + 1..];
                continue;
            }
            s = after_ext;
            continue;
        }
        return trimmed;
    }
}

fn looks_like_outer_signature(trimmed: &str) -> bool {
    if trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.starts_with("/*")
        || trimmed.starts_with('*')
        || trimmed.starts_with('#')
    {
        return false;
    }
    let core = strip_visibility_and_qualifiers(trimmed);
    [
        "fn ",
        "impl ",
        "impl<",
        "mod ",
        "struct ",
        "enum ",
        "trait ",
        "function ",
        "function*",
        "class ",
        "def ",
        "func ",
        "describe(",
        "it(",
        "test(",
    ]
    .iter()
    .any(|prefix| core.starts_with(prefix))
}

fn format_single_match_preview_block(lines: &[&str], match_line_no: u64) -> String {
    let idx = (match_line_no.saturating_sub(1) as usize).min(lines.len().saturating_sub(1));
    let match_line = lines.get(idx).copied().unwrap_or("");
    let match_indent = leading_indent_cols(match_line);

    let mut pre_ctx: Vec<(usize, &str)> = Vec::with_capacity(EDIT_MULTIMATCH_PRE_CONTEXT_LINES);
    let mut cursor = idx;
    while cursor > 0 && pre_ctx.len() < EDIT_MULTIMATCH_PRE_CONTEXT_LINES {
        cursor -= 1;
        if !lines[cursor].trim().is_empty() {
            pre_ctx.push((cursor + 1, lines[cursor]));
        }
    }
    pre_ctx.reverse();

    let min_scan = idx.saturating_sub(EDIT_MULTIMATCH_OUTER_SCAN_LIMIT);
    let mut outer_sig: Option<(usize, &str)> = None;
    for scan in (min_scan..idx).rev() {
        let cand = lines[scan];
        let trimmed = cand.trim();
        if !looks_like_outer_signature(trimmed) {
            continue;
        }
        let cand_indent = leading_indent_cols(cand);
        if (match_indent > 0 && cand_indent < match_indent)
            || (match_indent == 0 && cand_indent == 0)
        {
            outer_sig = Some((scan + 1, trimmed));
            break;
        }
    }

    let mut block_lines: Vec<String> = Vec::with_capacity(4);
    if let Some((sig_no, sig_text)) = outer_sig
        && !pre_ctx.iter().any(|(ln, _)| *ln == sig_no)
    {
        let sig_preview = truncate_line_chars(sig_text, EDIT_MULTIMATCH_PREVIEW_CHARS);
        block_lines.push(format!("  [第 {match_line_no} 行 · 外层 {sig_no}: {sig_preview}]"));
    }
    for (ctx_no, ctx_line) in pre_ctx {
        let ctx_preview = truncate_line_chars(ctx_line, EDIT_MULTIMATCH_PREVIEW_CHARS);
        block_lines.push(format!("    {ctx_no}| {ctx_preview}"));
    }
    let match_preview = truncate_line_chars(match_line, EDIT_MULTIMATCH_PREVIEW_CHARS);
    block_lines.push(format!("  > {match_line_no}: {match_preview}"));
    block_lines.join("\n")
}

/// 生成单段与多段 `edit` 共用的多匹配行号摘要与「前置非空上下文 + 外层签名 + 头3尾2采样」预览段。
fn build_multimatch_preview_report(source: &str, matches: &[Match]) -> (String, String) {
    let total = matches.len();
    let line_summary = if total <= 10 {
        let shown: Vec<String> = matches
            .iter()
            .map(|m| line_number_at(source, m.start).to_string())
            .collect();
        format!("第 {} 行", shown.join("、"))
    } else {
        let head: Vec<String> = matches[..8]
            .iter()
            .map(|m| line_number_at(source, m.start).to_string())
            .collect();
        let tail: Vec<String> = matches[total - 2..]
            .iter()
            .map(|m| line_number_at(source, m.start).to_string())
            .collect();
        format!("第 {} … {} 行", head.join("、"), tail.join("、"))
    };

    let lines: Vec<&str> = source
        .split('\n')
        .map(|l| l.trim_end_matches('\r'))
        .collect();

    let preview_section = if total <= EDIT_MULTIMATCH_PREVIEW_LIMIT {
        let blocks: Vec<String> = matches
            .iter()
            .map(|m| {
                let ln = line_number_at(source, m.start);
                format_single_match_preview_block(&lines, ln)
            })
            .collect();
        format!(
            "全部 {total} 处匹配行及前置上下文预览：\n{}",
            blocks.join("\n")
        )
    } else {
        let mut blocks: Vec<String> =
            Vec::with_capacity(EDIT_MULTIMATCH_PREVIEW_LIMIT + 1);
        for m in &matches[..EDIT_MULTIMATCH_HEAD_COUNT] {
            let ln = line_number_at(source, m.start);
            blocks.push(format_single_match_preview_block(&lines, ln));
        }
        blocks.push(format!(
            "  ...（中间省略 {} 处匹配）...",
            total - EDIT_MULTIMATCH_PREVIEW_LIMIT
        ));
        for m in &matches[total - EDIT_MULTIMATCH_TAIL_COUNT..] {
            let ln = line_number_at(source, m.start);
            blocks.push(format_single_match_preview_block(&lines, ln));
        }
        format!(
            "匹配行及前置上下文预览（共 {total} 处，展示前 {EDIT_MULTIMATCH_HEAD_COUNT} 处 + 最后 {EDIT_MULTIMATCH_TAIL_COUNT} 处）：\n{}",
            blocks.join("\n")
        )
    };

    (line_summary, preview_section)
}

/// 渲染单处 `edit` 改动区间及前后各 2 行的带新行号紧凑片段（与 `read` 行号风格一致）。
fn build_edit_snippet(body: &str, start_line: u64, end_line: u64) -> Option<String> {
    let lines: Vec<&str> = body.lines().collect();
    let total = lines.len() as u64;
    if total == 0 || start_line == 0 {
        return None;
    }
    let ctx_start = start_line.saturating_sub(EDIT_SNIPPET_CONTEXT_LINES).max(1) as usize;
    let ctx_end = (end_line + EDIT_SNIPPET_CONTEXT_LINES).min(total) as usize;
    let mut rendered = Vec::with_capacity(ctx_end.saturating_sub(ctx_start - 1));
    for (offset, line) in lines[(ctx_start - 1)..ctx_end].iter().enumerate() {
        let number = ctx_start + offset;
        let text = truncate_line_chars(line, EDIT_SNIPPET_MAX_LINE_CHARS);
        rendered.push(format!("{number:>6}\t{text}"));
    }
    Some(rendered.join("\n"))
}

fn match_tier_rank(tier: MatchTier) -> u8 {
    match tier {
        MatchTier::Exact => 0,
        MatchTier::UnicodeNormalized => 1,
        MatchTier::TrailingWhitespace => 2,
    }
}

/// edit op：支持单段 `old_string` → `new_string` 或批量 `edits` 数组原子替换（二选一互斥）。
/// 匹配、行尾保真与失败提示见 edit_match 模块。只支持已存在的 UTF-8 文件。
pub(crate) fn run_edit(request: &EditRequest) -> Value {
    let id = Some(request.id);
    if let Some(ref edits) = request.edits {
        if request.old_string.is_some()
            || request.new_string.is_some()
            || request.replace_all.is_some()
        {
            return error_response(
                id,
                "参数 edits 与顶层 old_string / new_string / replace_all 互斥，请仅选择其一",
            );
        }
        if edits.is_empty() {
            return error_response(id, "参数 edits 不能为空数组");
        }
        return run_edit_multi(request, edits);
    }

    let Some(ref old_string) = request.old_string else {
        return error_response(id, "缺少必填字段 old_string（或改传 edits 数组）");
    };
    let Some(ref new_string) = request.new_string else {
        return error_response(id, "缺少必填字段 new_string（或改传 edits 数组）");
    };
    run_edit_single(
        request,
        old_string,
        new_string,
        request.replace_all.unwrap_or(false),
    )
}

fn run_edit_single(
    request: &EditRequest,
    old_string: &str,
    new_string: &str,
    replace_all: bool,
) -> Value {
    let id = Some(request.id);
    if old_string.is_empty() {
        return error_response(id, "old_string 不能为空；创建或覆盖整个文件请用 write");
    }
    if old_string == new_string {
        return error_response(id, "old_string 与 new_string 相同，没有可应用的改动");
    }
    let (canonical, rel_path) = match open_within_sandbox(&request.root, &request.path, id) {
        Ok(pair) => pair,
        Err(response) => return response,
    };
    let _guard = file_lock::acquire(&canonical);
    let file = match read_utf8_text_file(&canonical, &rel_path, "edit", id) {
        Ok(f) => f,
        Err(response) => return response,
    };
    let raw_byte_len = file.raw.len();
    let orig_had_bom = file.had_bom;
    let source = file.text();

    // 只差 \r 的请求是在改行尾本身，按原样字节处理；其余都走 LF 视图匹配
    let endings_only = old_string.replace('\r', "") == new_string.replace('\r', "");
    let (matches, match_tier): (Vec<Match>, MatchTier) = if endings_only {
        (find_occurrences(source, old_string), MatchTier::Exact)
    } else {
        match_view_with_tier(source, old_string)
    };
    let replacements = matches.len();
    if replacements == 0 {
        let mut message = format!(
            "在 {rel_path} 中找不到 old_string，可能是缩进或空白差异（old_string 必须与文件内容完全一致，包括缩进）。"
        );
        if raw_byte_len > EDIT_MISS_HINT_MAX_BYTES {
            message.push_str("\n\n文件较大已跳过近似行扫描，请用 grep 定位后重试。");
        } else if let Some(hint) = miss_hint(source, old_string, new_string) {
            message.push_str(&format!("\n\n{hint}"));
        }
        return error_response(id, message);
    }
    if replacements > 1 && !replace_all {
        let (line_summary, preview_section) = build_multimatch_preview_report(source, &matches);
        return error_response(
            id,
            format!(
                "old_string 匹配到 {replacements} 处（{line_summary}），要求唯一。请补充上下文让它只匹配一处，或把 replace_all 设为 true 替换全部。\n\n{preview_section}"
            ),
        );
    }
    let replacement_lf = new_string.replace(CRLF, "\n");
    let mut replaced = source.to_string();
    let selected = if replace_all {
        &matches[..]
    } else {
        &matches[..1]
    };
    // 倒序替换，前面的偏移不受影响；记录首处替换后的字节长度用于基于新 body 重算行号区间
    let mut first_replacement_len = 0usize;
    for (idx, matched) in selected.iter().enumerate().rev() {
        let text = if endings_only {
            new_string.to_string()
        } else {
            region_replacement(source, matched, &replacement_lf)
        };
        if idx == 0 {
            first_replacement_len = text.len();
        }
        replaced.replace_range(matched.start..matched.end, &text);
    }
    // 写回时规范为至多一个前导 UTF-8 BOM（折叠多个连续前导 \uFEFF，且非首行 \uFEFF 不误给文件头加 BOM），
    // 并用最终落盘字节与原始文件字节比对判定是否无实际改动
    let want_bom = orig_had_bom || replaced.starts_with('\u{FEFF}');
    let body = replaced.trim_start_matches('\u{FEFF}');
    let mut final_bytes =
        Vec::with_capacity(body.len() + if want_bom { UTF8_BOM.len() } else { 0 });
    if want_bom {
        final_bytes.extend_from_slice(UTF8_BOM);
    }
    final_bytes.extend_from_slice(body.as_bytes());
    if final_bytes.as_slice() == file.raw.as_bytes() {
        return error_response(
            id,
            if endings_only {
                format!("没有可应用的改动: {rel_path} 已经是这些行尾了。")
            } else {
                format!(
                    "没有可应用的改动: 这次编辑不会改变 {rel_path} 的内容。行尾跟随原文件；要改行尾本身，请在 old_string 或 new_string 里显式写 \\r。"
                )
            },
        );
    }
    if let Err(err) = atomic_write_bytes(&canonical, &final_bytes) {
        return error_response(id, format!("写入文件失败: {rel_path} ({err})"));
    }
    // 基于替换后的 body 计算首处改动的新行号区间，保证增删行后首行区间与新片段严格一致
    let total_lines = body.lines().count() as u64;
    let stripped_bom_bytes = replaced.len() - body.len();
    let first = &matches[0];
    let (start_line, end_line) = if total_lines == 0 {
        (0, 0)
    } else {
        let new_start = first.start.saturating_sub(stripped_bom_bytes).min(body.len());
        let new_end = (first.start + first_replacement_len)
            .saturating_sub(stripped_bom_bytes)
            .min(body.len());
        let s = line_number_at(body, new_start).min(total_lines);
        let mut e = line_number_at(body, new_end);
        if new_end > new_start && body[new_start..new_end].ends_with('\n') {
            e = e.saturating_sub(1);
        }
        (s, e.min(total_lines).max(s))
    };
    let mut resp = serde_json::Map::new();
    resp.insert("id".into(), json!(request.id));
    resp.insert("ok".into(), json!(true));
    resp.insert("replacements".into(), json!(replacements));
    resp.insert("start_line".into(), json!(start_line));
    resp.insert("end_line".into(), json!(end_line));
    resp.insert("total_lines".into(), json!(total_lines));
    if match_tier != MatchTier::Exact {
        resp.insert("match_tier".into(), json!(match_tier.as_str()));
    }
    if replacements == 1
        && let Some(snippet) = build_edit_snippet(body, start_line, end_line)
    {
        resp.insert("snippet".into(), json!(snippet));
    }
    Value::Object(resp)
}

fn run_edit_multi(request: &EditRequest, edits: &[EditHunk]) -> Value {
    let id = Some(request.id);
    for (idx, hunk) in edits.iter().enumerate() {
        if hunk.old_string.is_empty() {
            return error_response(
                id,
                format!("edits[{idx}] 的 old_string 不能为空；创建或覆盖整个文件请用 write"),
            );
        }
        if hunk.old_string == hunk.new_string {
            return error_response(
                id,
                format!("edits[{idx}] 的 old_string 与 new_string 相同，没有可应用的改动"),
            );
        }
    }

    let (canonical, rel_path) = match open_within_sandbox(&request.root, &request.path, id) {
        Ok(pair) => pair,
        Err(response) => return response,
    };
    let _guard = file_lock::acquire(&canonical);
    let file = match read_utf8_text_file(&canonical, &rel_path, "edit", id) {
        Ok(f) => f,
        Err(response) => return response,
    };
    let raw_byte_len = file.raw.len();
    let orig_had_bom = file.had_bom;
    let source = file.text();

    struct PlannedSpan {
        hunk_idx: usize,
        start: usize,
        end: usize,
        replacement: String,
    }

    let mut planned: Vec<PlannedSpan> = Vec::new();
    let mut worst_tier = MatchTier::Exact;
    let mut all_endings_only = true;

    for (idx, hunk) in edits.iter().enumerate() {
        let endings_only =
            hunk.old_string.replace('\r', "") == hunk.new_string.replace('\r', "");
        if !endings_only {
            all_endings_only = false;
        }
        let (matches, tier): (Vec<Match>, MatchTier) = if endings_only {
            (find_occurrences(source, &hunk.old_string), MatchTier::Exact)
        } else {
            match_view_with_tier(source, &hunk.old_string)
        };
        if matches.is_empty() {
            let mut message = format!(
                "edits[{idx}] 在 {rel_path} 中找不到 old_string，可能是缩进或空白差异（整批编辑已取消且未修改文件）。"
            );
            if raw_byte_len > EDIT_MISS_HINT_MAX_BYTES {
                message.push_str("\n\n文件较大已跳过近似行扫描，请用 grep 定位后重试。");
            } else if let Some(hint) = miss_hint(source, &hunk.old_string, &hunk.new_string) {
                message.push_str(&format!("\n\n{hint}"));
            }
            return error_response(id, message);
        }
        if matches.len() > 1 && !hunk.replace_all {
            let (line_summary, preview_section) = build_multimatch_preview_report(source, &matches);
            return error_response(
                id,
                format!(
                    "edits[{idx}] 的 old_string 匹配到 {} 处（{line_summary}），要求唯一（整批编辑已取消且未修改文件）。请补充上下文或在 edits[{idx}] 中把 replace_all 设为 true。\n\n{preview_section}",
                    matches.len()
                ),
            );
        }
        if match_tier_rank(tier) > match_tier_rank(worst_tier) {
            worst_tier = tier;
        }
        let replacement_lf = hunk.new_string.replace(CRLF, "\n");
        let selected = if hunk.replace_all {
            &matches[..]
        } else {
            &matches[..1]
        };
        for matched in selected {
            let text = if endings_only {
                hunk.new_string.clone()
            } else {
                region_replacement(source, matched, &replacement_lf)
            };
            planned.push(PlannedSpan {
                hunk_idx: idx,
                start: matched.start,
                end: matched.end,
                replacement: text,
            });
        }
    }

    planned.sort_by(|a, b| {
        a.start
            .cmp(&b.start)
            .then_with(|| a.end.cmp(&b.end))
            .then_with(|| a.hunk_idx.cmp(&b.hunk_idx))
    });
    for pair in planned.windows(2) {
        let prev = &pair[0];
        let curr = &pair[1];
        if prev.end > curr.start {
            let (first_idx, second_idx) = if prev.hunk_idx <= curr.hunk_idx {
                (prev.hunk_idx, curr.hunk_idx)
            } else {
                (curr.hunk_idx, prev.hunk_idx)
            };
            let prev_line = line_number_at(source, prev.start);
            let curr_line = line_number_at(source, curr.start);
            return error_response(
                id,
                format!(
                    "edits[{first_idx}] 与 edits[{second_idx}] 匹配的字节区间重叠（第 {prev_line} 行与第 {curr_line} 行），整批编辑已取消且未修改文件。"
                ),
            );
        }
    }

    let total_replacements = planned.len();
    let mut replaced = source.to_string();
    for span in planned.iter().rev() {
        replaced.replace_range(span.start..span.end, &span.replacement);
    }

    let want_bom = orig_had_bom || replaced.starts_with('\u{FEFF}');
    let body = replaced.trim_start_matches('\u{FEFF}');
    let mut final_bytes =
        Vec::with_capacity(body.len() + if want_bom { UTF8_BOM.len() } else { 0 });
    if want_bom {
        final_bytes.extend_from_slice(UTF8_BOM);
    }
    final_bytes.extend_from_slice(body.as_bytes());
    if final_bytes.as_slice() == file.raw.as_bytes() {
        return error_response(
            id,
            if all_endings_only {
                format!("没有可应用的改动: {rel_path} 已经是这些行尾了。")
            } else {
                format!(
                    "没有可应用的改动: 这次批量编辑不会改变 {rel_path} 的内容。行尾跟随原文件；要改行尾本身，请在 old_string 或 new_string 里显式写 \\r。"
                )
            },
        );
    }
    if let Err(err) = atomic_write_bytes(&canonical, &final_bytes) {
        return error_response(id, format!("写入文件失败: {rel_path} ({err})"));
    }

    let total_lines = body.lines().count() as u64;
    let mut resp = serde_json::Map::new();
    resp.insert("id".into(), json!(request.id));
    resp.insert("ok".into(), json!(true));
    resp.insert("hunks_applied".into(), json!(edits.len()));
    resp.insert("replacements".into(), json!(total_replacements));
    resp.insert("total_lines".into(), json!(total_lines));
    if worst_tier != MatchTier::Exact {
        resp.insert("match_tier".into(), json!(worst_tier.as_str()));
    }
    Value::Object(resp)
}

/// 字节偏移所在的行号（1 起）。offset 必须落在字符边界上（匹配区间保证如此）。
fn line_number_at(text: &str, offset: usize) -> u64 {
    text.as_bytes()[..offset]
        .iter()
        .filter(|&&b| b == b'\n')
        .count() as u64
        + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_snippet_truncation_and_write_lines_count_handle_boundaries() {
        let long_cn = "汉".repeat(250);
        let body = format!("l1\nl2\nl3\n{long_cn}\nl5\nl6\n");
        let snippet = build_edit_snippet(&body, 3, 4).expect("非空文件应产出片段");
        assert!(snippet.contains("     1\tl1"));
        assert!(snippet.contains("     6\tl6"));
        let line4 = snippet.lines().find(|l| l.starts_with("     4\t")).unwrap();
        assert!(line4.ends_with("..."));
        assert!(!line4.contains('\u{FFFD}'));
        assert!(build_edit_snippet("", 0, 0).is_none());

        // write 仅剥离单个前导 BOM 计行，与 read 口径一致
        let base = std::env::temp_dir().join(format!("nexus-fsops-t4-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let file = base.join("bom2.txt");
        let w = run_write(&WriteRequest {
            id: 1,
            root: base.to_string_lossy().into_owned(),
            path: file.to_string_lossy().into_owned(),
            content: "\u{FEFF}\u{FEFF}".into(),
        });
        assert_eq!(w["ok"], json!(true));
        assert_eq!(w["lines_written"], json!(1));
        let _ = fs::remove_dir_all(&base);
    }
}
