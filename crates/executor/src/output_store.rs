//! 沙箱外统一流式输出落盘存储：`bash` 与 `job_start` 共用。
//!
//! 当常驻 `ExecutorClient` 通过 `NEXUS_OUTPUT_DIR` 传入落盘目录（通常在 `config.json`
//! 同级的 `logs/outputs/`）时，实时输出边写入内存头尾预览缓冲、边追加到独立落盘文件
//! （单条硬上限 10 MB）；未传环境变量（如 `probeExecutorHandshake` 探活或隔离单测）时
//! 退回纯内存 `HeadTailBuffer`，零磁盘扫描与零文件写入。

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::head_tail_buffer::{HeadTailBuffer, format_output_omission_marker};
use crate::string::{aligned_tail, decode_lossy_stream, truncated_prefix, utf8_straddle_skip};

/// 落盘目录环境变量名：由常驻 ExecutorClient 传入，临时探活进程不传
pub const OUTPUT_DIR_ENV: &str = "NEXUS_OUTPUT_DIR";
/// 单条任务/命令落盘硬上限（10 MB）
pub const MAX_SPILL_BYTES: u64 = 10 * 1024 * 1024;
/// 启动清理：超过 24 小时的旧落盘文件直接删除
pub const OUTPUT_RETENTION_SECS: u64 = 24 * 60 * 60;
/// 启动清理：最多保留最近 50 份落盘文件
pub const MAX_OUTPUT_FILES: usize = 50;

static FILE_SEQ: AtomicU64 = AtomicU64::new(1);
static OVERRIDE_OUTPUT_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();

/// 进程内模式显式注入落盘目录（避开 Rust 2024 `unsafe env::set_var`），并立即执行一次启动过期文件清理。
pub fn init_output_dir(dir: Option<PathBuf>) {
    let _ = OVERRIDE_OUTPUT_DIR.set(dir);
    startup_cleanup();
}

/// 读取常驻执行器配置的落盘目录；优先取 `init_output_dir` 注入值，否则读取 `NEXUS_OUTPUT_DIR`。
pub fn configured_output_dir() -> Option<PathBuf> {
    if let Some(override_dir) = OVERRIDE_OUTPUT_DIR.get() {
        return override_dir.clone();
    }
    let raw = std::env::var_os(OUTPUT_DIR_ENV)?;
    if raw.is_empty() {
        return None;
    }
    let trimmed = raw.to_string_lossy().trim().to_string();
    if trimmed.is_empty() {
        return None;
    }
    Some(PathBuf::from(trimmed))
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
    let mut removed = 0usize;
    let mut kept: Vec<(SystemTime, PathBuf)> = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("log") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        let expired = now.duration_since(mtime).is_ok_and(|age| age > max_age);
        if expired {
            if fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        } else {
            kept.push((mtime, path));
        }
    }

    // 最新的排前面；时间相同时按文件名倒序，确保确定性
    kept.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, path) in kept.into_iter().skip(max_files) {
        if fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

struct SpillWriter {
    path: PathBuf,
    file: File,
    written_bytes: u64,
    total_observed: u64,
    max_bytes: u64,
    cap_reached: bool,
}

impl SpillWriter {
    fn create(dir: &Path, max_bytes: u64) -> Option<Self> {
        fs::create_dir_all(dir).ok()?;
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let pid = std::process::id();
        let seq = FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("out-{ts}-{pid}-{seq}.log"));
        let mut opts = OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts.open(&path).ok()?;
        Some(Self {
            path,
            file,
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
        match &self.spill {
            Some(s) => s.written_bytes,
            None => self.preview.total_bytes() as u64,
        }
    }

    /// 命令迄今产生的全部观测字节数（含超 10 MB 停写后的字节）。
    pub fn total_observed_bytes(&self) -> u64 {
        match &self.spill {
            Some(s) => s.total_observed,
            None => self.preview.total_bytes() as u64,
        }
    }

    pub fn cap_reached(&self) -> bool {
        self.spill.as_ref().is_some_and(|s| s.cap_reached)
    }

    pub fn has_spill_file(&self) -> bool {
        self.spill.is_some()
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
            let path = spill.path;
            drop(spill.file);
            let _ = fs::remove_file(path);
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
            let snapshot_start = if offset >= tail_start {
                head_len + (offset - tail_start)
            } else {
                offset
            };
            let raw_end = if omitted > 0 && offset < head_len {
                offset.saturating_add(max_bytes).min(head_len)
            } else {
                offset.saturating_add(max_bytes).min(total)
            };
            let snapshot_end = if raw_end > tail_start {
                head_len + (raw_end - tail_start)
            } else {
                raw_end
            };
            let chunk = &snapshot[snapshot_start..snapshot_end];
            let skip = if omitted > 0 && offset == tail_start {
                chunk.len() - aligned_tail(chunk).len()
            } else {
                utf8_straddle_skip(&snapshot[..snapshot_end], snapshot_start)
            };
            let stream_limit = if omitted > 0 && offset < head_len {
                head_len
            } else {
                snapshot.len()
            };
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::FileTimes;

    fn temp_output_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "nexus-outstore-{tag}-{}-{}",
            std::process::id(),
            FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn spill_hard_cap_stops_writing_and_flags_cap_reached() {
        let dir = temp_output_dir("cap");
        // 用 1024 字节上限验证硬上限停写与分页读回（生产默认 MAX_SPILL_BYTES = 10 MB）
        let mut sink = OutputSink::new_with_spill_cap(256, Some(&dir), 1024);
        sink.push_chunk(&vec![b'A'; 600]);
        assert!(!sink.cap_reached());
        assert_eq!(sink.total_bytes(), 600);

        sink.push_chunk(&vec![b'B'; 600]);
        assert!(sink.cap_reached());
        assert_eq!(sink.total_bytes(), 1024);
        assert_eq!(sink.total_observed_bytes(), 1200);

        // 超过上限后再写不增加落盘字节
        sink.push_chunk(b"EXTRA_TAIL");
        assert_eq!(sink.total_bytes(), 1024);
        assert_eq!(sink.total_observed_bytes(), 1210);

        // 分段读回完整 1024 字节且标记 spill_capped=true
        let p1 = sink.read_slice(0, 600, false);
        assert_eq!(p1.output.len(), 600);
        assert!(p1.output.chars().all(|c| c == 'A'));
        assert_eq!(p1.next_offset, 600);
        assert!(p1.spill_capped);

        let p2 = sink.read_slice(p1.next_offset, 600, false);
        assert_eq!(p2.output.len(), 424);
        assert!(p2.output.chars().all(|c| c == 'B'));
        assert_eq!(p2.next_offset, 1024);
        assert_eq!(p2.total_bytes, 1024);
        assert_eq!(p2.omitted_bytes, 186);
        assert!(p2.spill_capped);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn spill_preserves_multibyte_utf8_across_page_boundaries() {
        let dir = temp_output_dir("utf8");
        let mut sink = OutputSink::new(64, Some(&dir));
        let payload = "中文边界测试".repeat(40);
        sink.push_chunk(payload.as_bytes());

        let mut offset = 0u64;
        let mut combined = String::new();
        for _ in 0..100 {
            let slice = sink.read_slice(offset, 17, false);
            combined.push_str(&slice.output);
            if slice.next_offset == offset || slice.next_offset >= slice.total_bytes {
                break;
            }
            offset = slice.next_offset;
        }
        assert_eq!(combined, payload);
        assert!(!combined.contains('\u{FFFD}'));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_removes_files_older_than_24h_and_excess_over_50() {
        let dir = temp_output_dir("cleanup");
        let now = SystemTime::now();

        // 2 个超过 24 小时的旧文件
        for i in 0..2 {
            let p = dir.join(format!("old-{i}.log"));
            let f = File::create(&p).unwrap();
            let old_time = now - Duration::from_secs(25 * 3600);
            f.set_times(FileTimes::new().set_modified(old_time)).unwrap();
        }
        // 55 个 24 小时内的新文件（应保留最新的 50 个，删除最旧的 5 个）
        for i in 0..55 {
            let p = dir.join(format!("fresh-{i:03}.log"));
            let f = File::create(&p).unwrap();
            let mtime = now - Duration::from_secs((55 - i) as u64 * 60);
            f.set_times(FileTimes::new().set_modified(mtime)).unwrap();
        }
        // 非 .log 文件不受影响
        fs::write(dir.join("keep.txt"), b"keep").unwrap();

        let removed = cleanup_output_dir(
            &dir,
            now,
            Duration::from_secs(OUTPUT_RETENTION_SECS),
            MAX_OUTPUT_FILES,
        );
        assert_eq!(removed, 7, "应删除 2 份超 24 小时 + 5 份超 50 份上限");

        assert!(!dir.join("old-0.log").exists());
        assert!(!dir.join("old-1.log").exists());
        assert!(!dir.join("fresh-000.log").exists());
        assert!(!dir.join("fresh-004.log").exists());
        assert!(dir.join("fresh-005.log").exists());
        assert!(dir.join("fresh-054.log").exists());
        assert!(dir.join("keep.txt").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_output_dir_uses_memory_only_without_creating_files() {
        let mut sink = OutputSink::new(16, None);
        assert!(!sink.has_spill_file());
        sink.push_chunk(b"0123456789abcdefghij");
        assert!(sink.is_preview_truncated());
        let slice = sink.read_slice(0, 100, false);
        assert_eq!(slice.output, "01234567");
        assert!(!slice.spill_capped);
    }

    #[test]
    fn streaming_total_lines_counts_without_rereading_disk() {
        let mut empty = OutputSink::new(64, None);
        assert_eq!(empty.total_lines(), 0);
        empty.push_chunk(b"");
        assert_eq!(empty.total_lines(), 0);

        let mut no_trailing = OutputSink::new(64, None);
        no_trailing.push_chunk(b"line1");
        assert_eq!(no_trailing.total_lines(), 1);
        no_trailing.push_chunk(b"\nline2");
        assert_eq!(no_trailing.total_lines(), 2);
        no_trailing.push_chunk(b"\n");
        assert_eq!(no_trailing.total_lines(), 2);

        let mut split_chunks = OutputSink::new(16, None);
        for i in 1..=100 {
            split_chunks.push_chunk(format!("L{i}\r\n").as_bytes());
        }
        assert_eq!(split_chunks.total_lines(), 100);
    }
}
