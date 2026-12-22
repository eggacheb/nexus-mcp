//! 沙箱外统一流式输出落盘存储：`bash` 与 `job_start` 共用。
//!
//! 当常驻 `ExecutorClient` 通过 `NEXUS_OUTPUT_DIR` 传入落盘目录（通常在 `config.json`
//! 同级的 `logs/outputs/`）时，实时输出边写入内存头尾预览缓冲、边追加到独立落盘文件
//! （单条硬上限 10 MB）；未传环境变量（如 `probeExecutorHandshake` 探活或隔离单测）时
//! 退回纯内存 `HeadTailBuffer`，零磁盘扫描与零文件写入。

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::head_tail_buffer::{HeadTailBuffer, format_output_omission_marker};
use crate::string::{aligned_tail, decode_lossy_stream, truncated_prefix, utf8_straddle_skip};

/// 落盘目录环境变量名：由常驻 ExecutorClient 传入，临时探活进程不传
pub const OUTPUT_DIR_ENV: &str = "NEXUS_OUTPUT_DIR";
/// 单条任务/命令落盘硬上限（10 MB）
pub const MAX_SPILL_BYTES: u64 = 10 * 1024 * 1024;
/// `job_output(tail_only: true)` 单次尾窗字节预算（8 KiB）
pub const TAIL_ONLY_BYTES: usize = 8_192;
/// 启动清理：超过 24 小时的旧落盘文件直接删除
pub const OUTPUT_RETENTION_SECS: u64 = 24 * 60 * 60;
/// 启动清理：最多保留最近 50 份落盘文件
pub const MAX_OUTPUT_FILES: usize = 50;
/// 新建落盘文件最小保护期（5 秒），防止并发创建窗口或零阈值清扫误删刚落盘文件
const MIN_SPILL_PROTECT_AGE: Duration = Duration::from_secs(5);

static FILE_SEQ: AtomicU64 = AtomicU64::new(1);
static OVERRIDE_OUTPUT_DIR: RwLock<Option<Option<PathBuf>>> = RwLock::new(None);
static LIVE_SPILL_PATHS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn live_spill_paths() -> &'static Mutex<HashSet<String>> {
    LIVE_SPILL_PATHS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// 平台感知的溢出路径归一化键：统一斜杠为 `/`、剥离 `\\?\` 前缀，Windows 下转小写。
pub fn normalize_spill_path_key(path: &Path) -> String {
    let mut s = path.to_string_lossy().replace('\\', "/");
    if let Some(rest) = s.strip_prefix("//?/") {
        s = if rest.as_bytes().get(..4).is_some_and(|p| p.eq_ignore_ascii_case(b"unc/")) {
            format!("//{}", &rest[4..])
        } else {
            rest.to_string()
        };
    }
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    #[cfg(windows)]
    {
        s = s.to_lowercase();
    }
    s
}

fn is_spill_log_filename(fname: &str) -> bool {
    let b = fname.as_bytes();
    b.len() > 8 && b[..4].eq_ignore_ascii_case(b"out-") && b[b.len() - 4..].eq_ignore_ascii_case(b".log")
}

fn build_protected_lookup(extra: Option<&HashSet<PathBuf>>) -> (HashSet<String>, HashSet<String>) {
    let mut keys = live_spill_paths().lock().unwrap_or_else(|e| e.into_inner()).clone();
    for p in crate::jobs::active_spill_paths() {
        keys.insert(normalize_spill_path_key(&p));
    }
    for p in extra.into_iter().flatten() {
        keys.insert(normalize_spill_path_key(p));
    }
    let names = keys
        .iter()
        .filter_map(|k| k.rsplit('/').next())
        .filter(|n| !n.is_empty())
        .map(|n| n.to_ascii_lowercase())
        .collect();
    (keys, names)
}

fn is_protected_path(path: &Path, keys: &HashSet<String>, names: &HashSet<String>) -> bool {
    let key = normalize_spill_path_key(path);
    keys.contains(&key)
        || live_spill_paths().lock().unwrap_or_else(|e| e.into_inner()).contains(&key)
        || path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|f| names.contains(&f.to_ascii_lowercase()))
}

struct LiveSpillGuard(String);
impl LiveSpillGuard {
    fn register(path: &Path) -> Self {
        let key = normalize_spill_path_key(path);
        live_spill_paths().lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone());
        Self(key)
    }
}
impl Drop for LiveSpillGuard {
    fn drop(&mut self) {
        live_spill_paths().lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
    }
}

/// 进程内模式显式注入或更新落盘目录（避开 Rust 2024 `unsafe env::set_var` 与 `OnceLock` 初始化顺序锁死），
/// 并立即执行一次启动过期文件清理。
pub fn init_output_dir(dir: Option<PathBuf>) {
    let mut guard = OVERRIDE_OUTPUT_DIR
        .write()
        .unwrap_or_else(|e| e.into_inner());
    *guard = Some(dir);
    drop(guard);
    startup_cleanup();
}

/// 读取常驻执行器配置的落盘目录；优先取 `init_output_dir` 注入值，否则读取 `NEXUS_OUTPUT_DIR`。
pub fn configured_output_dir() -> Option<PathBuf> {
    if let Some(override_dir) = OVERRIDE_OUTPUT_DIR
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        return override_dir.clone();
    }
    let raw = std::env::var_os(OUTPUT_DIR_ENV)?;
    let lossy = raw.to_string_lossy();
    let trimmed = lossy.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

/// 常驻执行器启动时按需清理一次 `logs/outputs/`（无常驻空闲定时器）。
pub fn startup_cleanup() {
    if let Some(dir) = configured_output_dir() {
        let _ = cleanup_output_dir(
            &dir,
            SystemTime::now(),
            Duration::from_secs(OUTPUT_RETENTION_SECS),
            MAX_OUTPUT_FILES,
        );
    }
}

/// 清理落盘目录：删除早于 `max_age` 或超出最近 `max_files` 份的 `.log` 文件，返回删除数量。
pub fn cleanup_output_dir(
    dir: &Path,
    now: SystemTime,
    max_age: Duration,
    max_files: usize,
) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let (prot_keys, prot_names) = build_protected_lookup(None);
    let mut removed = 0usize;
    let mut kept: Vec<(SystemTime, PathBuf)> = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("log"))
            || is_protected_path(&path, &prot_keys, &prot_names)
        {
            continue;
        }
        let Some(mtime) = entry.metadata().ok().filter(|m| m.is_file()).and_then(|m| m.modified().ok())
        else {
            continue;
        };
        let Ok(age) = now.duration_since(mtime) else { continue };
        if age < MIN_SPILL_PROTECT_AGE {
            continue;
        }
        if age > max_age {
            if !is_protected_path(&path, &prot_keys, &prot_names) && fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        } else {
            kept.push((mtime, path));
        }
    }

    // 最新的排前面；时间相同时按文件名倒序，确保确定性
    kept.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, path) in kept.into_iter().skip(max_files) {
        if !is_protected_path(&path, &prot_keys, &prot_names) && fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

struct SpillWriter {
    path: PathBuf,
    file: File,
    _live_guard: LiveSpillGuard,
    written_bytes: u64,
    total_observed: u64,
    max_bytes: u64,
    cap_reached: bool,
}

impl SpillWriter {
    fn create(dir: &Path, max_bytes: u64) -> Option<Self> {
        fs::create_dir_all(dir).ok()?;
        let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
        let pid = std::process::id();
        let seq = FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("out-{ts}-{pid}-{seq}.log"));
        let live_guard = LiveSpillGuard::register(&path);
        let mut opts = OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            opts.share_mode(0x0000_0001 | 0x0000_0002);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts.open(&path).ok()?;
        Some(Self {
            path,
            file,
            _live_guard: live_guard,
            written_bytes: 0,
            total_observed: 0,
            max_bytes,
            cap_reached: false,
        })
    }

    fn push(&mut self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        self.total_observed = self.total_observed.saturating_add(chunk.len() as u64);
        if self.written_bytes >= self.max_bytes {
            self.cap_reached = true;
            return;
        }
        let remaining = (self.max_bytes - self.written_bytes).min(chunk.len() as u64) as usize;
        if self.file.write_all(&chunk[..remaining]).is_ok() {
            self.written_bytes += remaining as u64;
        }
        if remaining < chunk.len() {
            self.cap_reached = true;
        }
    }
}

pub struct ReadSlice {
    pub output: String,
    pub next_offset: u64,
    pub total_bytes: u64,
    pub omitted_bytes: u64,
    pub spill_capped: bool,
}

/// 统一输出汇聚器：同时维护内存头尾预览缓冲与可选的沙箱外落盘文件。
pub struct OutputSink {
    preview: HeadTailBuffer,
    spill: Option<SpillWriter>,
    newline_count: u64,
    has_any_bytes: bool,
    last_byte_was_newline: bool,
}

impl OutputSink {
    pub fn new(preview_max_bytes: usize, output_dir: Option<&Path>) -> Self {
        Self::new_with_spill_cap(preview_max_bytes, output_dir, MAX_SPILL_BYTES)
    }

    pub fn new_with_spill_cap(
        preview_max_bytes: usize,
        output_dir: Option<&Path>,
        max_spill_bytes: u64,
    ) -> Self {
        let spill = output_dir.and_then(|dir| SpillWriter::create(dir, max_spill_bytes));
        Self {
            preview: HeadTailBuffer::new(preview_max_bytes.max(1)),
            spill,
            newline_count: 0,
            has_any_bytes: false,
            last_byte_was_newline: false,
        }
    }

    pub fn push_chunk(&mut self, chunk: &[u8]) {
        if !chunk.is_empty() {
            self.has_any_bytes = true;
            self.newline_count = self
                .newline_count
                .saturating_add(chunk.iter().filter(|&&b| b == b'\n').count() as u64);
            self.last_byte_was_newline = chunk.last() == Some(&b'\n');
        }
        self.preview.push_chunk(chunk);
        if let Some(ref mut spill) = self.spill {
            spill.push(chunk);
        }
    }

    /// 流式统计的总行数（零额外读盘；空输出为 0，末尾无换行时计入末行）。
    pub fn total_lines(&self) -> u64 {
        if !self.has_any_bytes {
            0
        } else if self.last_byte_was_newline {
            self.newline_count
        } else {
            self.newline_count.saturating_add(1)
        }
    }

    /// 可供 `job_output` 偏移读取的总字节数（落盘模式为已落盘字节数，纯内存模式为总观测字节数）。
    pub fn total_bytes(&self) -> u64 {
        self.spill.as_ref().map_or(self.preview.total_bytes() as u64, |s| s.written_bytes)
    }

    /// 命令迄今产生的全部观测字节数（含超 10 MB 停写后的字节）。
    pub fn total_observed_bytes(&self) -> u64 {
        self.spill.as_ref().map_or(self.preview.total_bytes() as u64, |s| s.total_observed)
    }

    pub fn cap_reached(&self) -> bool {
        self.spill.as_ref().is_some_and(|s| s.cap_reached)
    }

    pub fn has_spill_file(&self) -> bool {
        self.spill.is_some()
    }

    pub fn spill_path(&self) -> Option<&Path> {
        self.spill.as_ref().map(|s| s.path.as_path())
    }

    pub fn is_preview_truncated(&self) -> bool {
        self.preview.omitted_bytes() > 0
    }

    /// 渲染内存头尾预览文本（与原有 `render_output` 语义一致，保证 UTF-8 边界合法）。
    pub fn render_preview(&mut self) -> String {
        let omitted = self.preview.omitted_bytes();
        if omitted == 0 {
            return String::from_utf8_lossy(&self.preview.to_bytes()).into_owned();
        }
        let head = truncated_prefix(self.preview.head_bytes(), self.preview.head_budget());
        let tail = String::from_utf8_lossy(aligned_tail(self.preview.tail_bytes())).into_owned();
        format!("{head}\n{}\n{tail}", format_output_omission_marker(omitted))
    }

    /// 小输出且无需转后台时立即清理临时落盘文件，不留无用文件。
    pub fn remove_spill_file(&mut self) {
        if let Some(spill) = self.spill.take() {
            let SpillWriter { path, file, _live_guard, .. } = spill;
            drop(file);
            let _ = fs::remove_file(path);
            drop(_live_guard);
        }
    }

    /// 按字节偏移分段读取输出：有落盘文件时从磁盘完整读取，否则退回内存 `HeadTailBuffer`。
    pub fn read_slice(&mut self, offset: u64, max_bytes: usize, is_running: bool) -> ReadSlice {
        if self.spill.is_some() {
            self.read_slice_from_spill(offset, max_bytes.max(1), is_running)
        } else {
            self.read_slice_from_memory(offset, max_bytes.max(1), is_running)
        }
    }

    /// 仅读取任务输出元数据（不读取正文，供 `tail_only + wait_for_exit` 运行期抑制正文时零磁盘读取返回）。
    pub fn snapshot_meta(&self) -> ReadSlice {
        if let Some(ref spill) = self.spill {
            let total = spill.written_bytes;
            let omitted = spill.total_observed.saturating_sub(spill.written_bytes);
            ReadSlice {
                output: String::new(),
                next_offset: total,
                total_bytes: total,
                omitted_bytes: omitted,
                spill_capped: spill.cap_reached,
            }
        } else {
            let total = self.preview.total_bytes() as u64;
            let omitted = self.preview.omitted_bytes() as u64;
            ReadSlice {
                output: String::new(),
                next_offset: total,
                total_bytes: total,
                omitted_bytes: omitted,
                spill_capped: false,
            }
        }
    }

    /// 读取末尾最多 `max_bytes` 字节的合法 UTF-8 尾窗，并将 `next_offset` 固定置为 `total_bytes`。
    pub fn read_tail(&mut self, max_bytes: usize, is_running: bool) -> ReadSlice {
        let cap = max_bytes.max(1);
        if let Some(ref spill) = self.spill {
            let total = spill.written_bytes;
            let omitted = spill.total_observed.saturating_sub(spill.written_bytes);
            if total == 0 {
                return ReadSlice {
                    output: String::new(),
                    next_offset: 0,
                    total_bytes: 0,
                    omitted_bytes: omitted,
                    spill_capped: spill.cap_reached,
                };
            }
            let tail_start = total.saturating_sub(cap as u64);
            let read_len = (total - tail_start) as usize;
            let mut window = vec![0u8; read_len];
            let actual_read = match File::open(&spill.path).and_then(|mut f| {
                f.seek(SeekFrom::Start(tail_start))?;
                read_exact_or_eof(&mut f, &mut window)
            }) {
                Ok(n) => n,
                Err(_) => {
                    return ReadSlice {
                        output: String::new(),
                        next_offset: total,
                        total_bytes: total,
                        omitted_bytes: omitted,
                        spill_capped: spill.cap_reached,
                    };
                }
            };
            window.truncate(actual_read);
            let output = decode_tail_window(&window, cap, is_running);
            ReadSlice {
                output,
                next_offset: total,
                total_bytes: total,
                omitted_bytes: omitted,
                spill_capped: spill.cap_reached,
            }
        } else {
            let total = self.preview.total_bytes();
            let omitted = self.preview.omitted_bytes();
            if total == 0 {
                return ReadSlice {
                    output: String::new(),
                    next_offset: 0,
                    total_bytes: 0,
                    omitted_bytes: omitted as u64,
                    spill_capped: false,
                };
            }
            let output = if omitted > 0 {
                let tail_bytes = self.preview.tail_bytes();
                let start = tail_bytes.len().saturating_sub(cap);
                decode_tail_window(&tail_bytes[start..], cap, is_running)
            } else {
                let head_len = self.preview.head_bytes().len();
                let tail_len = self.preview.tail_bytes().len();
                let take_len = total.min(cap);
                let from_tail = take_len.min(tail_len);
                let from_head = take_len - from_tail;
                let mut window = Vec::with_capacity(take_len);
                if from_head > 0 {
                    let head = self.preview.head_bytes();
                    window.extend_from_slice(&head[head_len - from_head..]);
                }
                if from_tail > 0 {
                    let tail = self.preview.tail_bytes();
                    window.extend_from_slice(&tail[tail_len - from_tail..]);
                }
                decode_tail_window(&window, cap, is_running)
            };
            ReadSlice {
                output,
                next_offset: total as u64,
                total_bytes: total as u64,
                omitted_bytes: omitted as u64,
                spill_capped: false,
            }
        }
    }

    fn read_slice_from_spill(&self, offset: u64, max_bytes: usize, is_running: bool) -> ReadSlice {
        let spill = self.spill.as_ref().expect("spill checked Some");
        let total = spill.written_bytes;
        let omitted = spill.total_observed.saturating_sub(spill.written_bytes);
        let clamped_offset = offset.min(total);
        if clamped_offset >= total {
            return ReadSlice {
                output: String::new(),
                next_offset: total,
                total_bytes: total,
                omitted_bytes: omitted,
                spill_capped: spill.cap_reached,
            };
        }

        // 前看最多 3 字节用于 utf8_straddle_skip，后看最多 4 字节用于跨页多字节字符完整性检查
        let lookbehind = clamped_offset.min(3);
        let read_start = clamped_offset - lookbehind;
        let raw_end = clamped_offset.saturating_add(max_bytes as u64).min(total);
        let lookahead_end = raw_end.saturating_add(4).min(total);
        let read_len = (lookahead_end - read_start) as usize;

        let mut window = vec![0u8; read_len];
        let actual_read = match File::open(&spill.path).and_then(|mut f| {
            f.seek(SeekFrom::Start(read_start))?;
            read_exact_or_eof(&mut f, &mut window)
        }) {
            Ok(n) => n,
            Err(_) => {
                return ReadSlice {
                    output: String::new(),
                    next_offset: clamped_offset,
                    total_bytes: total,
                    omitted_bytes: omitted,
                    spill_capped: spill.cap_reached,
                };
            }
        };
        window.truncate(actual_read);

        let local_start = (lookbehind as usize).min(window.len());
        let local_end = ((raw_end - read_start) as usize).min(window.len());
        let stream_limit = window.len();

        let skip = utf8_straddle_skip(&window[..local_end], local_start);
        let (decoded, consumed) = decode_utf8_window(
            &window,
            local_start,
            local_end,
            stream_limit,
            skip,
            is_running && raw_end == total,
        );

        let next_offset = clamped_offset + (skip + consumed) as u64;
        ReadSlice {
            output: decoded,
            next_offset,
            total_bytes: total,
            omitted_bytes: omitted,
            spill_capped: spill.cap_reached,
        }
    }

    fn read_slice_from_memory(
        &mut self,
        offset: u64,
        max_bytes: usize,
        is_running: bool,
    ) -> ReadSlice {
        let total = self.preview.total_bytes();
        let head_len = self.preview.head_bytes().len();
        let tail_len = self.preview.tail_bytes().len();
        let tail_start = total - tail_len;
        let omitted = self.preview.omitted_bytes();
        let snapshot = self.preview.to_bytes();

        let offset = offset.min(total as u64) as usize;
        let (output, next_offset) = if omitted > 0 && offset >= head_len && offset < tail_start {
            (
                format_output_omission_marker(tail_start - offset),
                tail_start as u64,
            )
        } else {
            let snapshot_start =
                if offset >= tail_start { head_len + (offset - tail_start) } else { offset };
            let limit_end = if omitted > 0 && offset < head_len { head_len } else { total };
            let raw_end = offset.saturating_add(max_bytes).min(limit_end);
            let snapshot_end =
                if raw_end > tail_start { head_len + (raw_end - tail_start) } else { raw_end };
            let chunk = &snapshot[snapshot_start..snapshot_end];
            let skip = if omitted > 0 && offset == tail_start {
                chunk.len() - aligned_tail(chunk).len()
            } else {
                utf8_straddle_skip(&snapshot[..snapshot_end], snapshot_start)
            };
            let stream_limit =
                if omitted > 0 && offset < head_len { head_len } else { snapshot.len() };
            let (decoded, consumed) = decode_utf8_window(
                &snapshot,
                snapshot_start,
                snapshot_end,
                stream_limit,
                skip,
                is_running && raw_end == total,
            );
            (decoded, (offset + skip + consumed) as u64)
        };

        ReadSlice {
            output,
            next_offset,
            total_bytes: total as u64,
            omitted_bytes: omitted as u64,
            spill_capped: false,
        }
    }
}

/// 跨页安全解码 UTF-8 窗口：对落在页尾的多字节字符通过前看最多 4 字节判断其完整性，
/// 既不把合法中文打碎成 U+FFFD，也不在非 UTF-8 字节或流末尾卡死偏移。
fn decode_utf8_window(
    window: &[u8],
    start: usize,
    end: usize,
    stream_limit: usize,
    skip: usize,
    hold_trailing_incomplete: bool,
) -> (String, usize) {
    let aligned_start = (start + skip).min(end);
    let aligned = &window[aligned_start..end];
    let (mut decoded, mut consumed) = decode_lossy_stream(aligned, true);
    if consumed < aligned.len() {
        let tail_lead = aligned_start + consumed;
        let look_end = stream_limit.min(tail_lead + 4);
        let next_valid_char = if end < stream_limit {
            match std::str::from_utf8(&window[tail_lead..look_end]) {
                Ok(s) => s.chars().next(),
                Err(err) if err.valid_up_to() > 0 => {
                    std::str::from_utf8(&window[tail_lead..tail_lead + err.valid_up_to()])
                        .ok()
                        .and_then(|s| s.chars().next())
                }
                Err(_) => None,
            }
        } else {
            None
        };

        if let Some(ch) = next_valid_char {
            if skip + consumed == 0 {
                decoded.push(ch);
                consumed = ch.len_utf8();
            }
        } else if !hold_trailing_incomplete {
            let (lossy_text, lossy_consumed) = decode_lossy_stream(aligned, false);
            decoded = lossy_text;
            consumed = lossy_consumed;
        }
    }
    (decoded, consumed)
}

fn decode_tail_window(window: &[u8], max_bytes: usize, is_running: bool) -> String {
    let aligned = aligned_tail(window);
    if aligned.is_empty() {
        return String::new();
    }
    let mut decoded = decode_lossy_stream(aligned, is_running).0;
    if decoded.len() > max_bytes {
        let start = decoded.ceil_char_boundary(decoded.len() - max_bytes);
        decoded.drain(..start);
    }
    decoded
}

fn read_exact_or_eof(file: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = file.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

/// 面向后台治理巡检的溢出落盘文件管理器。
#[derive(Debug, Clone, Default)]
pub struct JobOutputStore {
    output_dir: Option<PathBuf>,
}

impl JobOutputStore {
    pub fn new(output_dir: Option<PathBuf>) -> Self {
        Self { output_dir }
    }

    pub fn current() -> Self {
        Self { output_dir: configured_output_dir() }
    }

    /// 合并 `LIVE_SPILL_PATHS` 与 `JobRegistry` 保护集，删除 `output_dir` 下超过 `max_age` 的 `out-*.log`。
    pub fn sweep_expired_spill_files(&self, max_age: Duration) -> (u64, u64) {
        let protected = crate::jobs::active_spill_paths();
        self.sweep_expired_with_protected(max_age, &protected)
    }

    pub fn sweep_expired_with_protected(
        &self,
        max_age: Duration,
        protected: &HashSet<PathBuf>,
    ) -> (u64, u64) {
        let Some(entries) = self.output_dir.as_ref().and_then(|dir| fs::read_dir(dir).ok()) else {
            return (0, 0);
        };
        let (prot_keys, prot_names) = build_protected_lookup(Some(protected));
        let now = SystemTime::now();
        let mut deleted_files = 0u64;
        let mut reclaimed_bytes = 0u64;

        for entry in entries.flatten() {
            let path = entry.path();
            let Some(fname) = path.file_name().and_then(|n| n.to_str()) else { continue };
            if !is_spill_log_filename(fname) || is_protected_path(&path, &prot_keys, &prot_names) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let Ok(mtime) = meta.modified() else { continue };
            let Ok(age) = now.duration_since(mtime) else { continue };
            if age < MIN_SPILL_PROTECT_AGE {
                continue;
            }
            if (max_age.is_zero() || age > max_age) && !is_protected_path(&path, &prot_keys, &prot_names) {
                let len = meta.len();
                if fs::remove_file(&path).is_ok() {
                    deleted_files += 1;
                    reclaimed_bytes = reclaimed_bytes.saturating_add(len);
                }
            }
        }

        (deleted_files, reclaimed_bytes)
    }
}

pub fn sweep_expired_spill_files(max_age: Duration) -> (u64, u64) {
    JobOutputStore::current().sweep_expired_spill_files(max_age)
}

#[cfg(test)]
#[path = "output_store_tests.rs"]
mod tests;
