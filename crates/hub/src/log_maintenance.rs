//! 磁盘 `.log` 物理轮转截断与残留溢出文件度量/清扫引擎。
//!
//! 针对 Windows 托盘/守护进程长期持有的 `.log` 共享文件句柄，采用原地尾部保留截断（In-place Tail Truncation）：
//! `> 10 MiB` 时保留末尾 `2 MiB` 并对齐到 UTF-8 换行符边界，零 `rename`/`unlink`，100% 句柄安全。

use std::borrow::Cow;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

pub const LOG_TRUNCATE_THRESHOLD_BYTES: u64 = 10 * 1024 * 1024;
pub const LOG_KEEP_TAIL_BYTES: usize = 2 * 1024 * 1024;
const MAX_LINE_ALIGN_SCAN: usize = 64 * 1024;
const MAX_CONCURRENT_APPEND_BYTES: usize = 4 * 1024 * 1024;
const TMP_RESIDUAL_MAX_AGE_SECS: u64 = 3_600;
const DAY_SECS: u64 = 86_400;

static DISK_LOG_MUTEX: OnceLock<Mutex<()>> = OnceLock::new();

fn lock_disk_logs() -> MutexGuard<'static, ()> {
    DISK_LOG_MUTEX
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskLogStats {
    pub log_files_count: u64,
    pub disk_log_bytes: u64,
    pub spill_files_count: u64,
    pub spill_output_bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogSweepReport {
    pub deleted_log_files: u64,
    pub truncated_log_files: u64,
    pub deleted_spill_files: u64,
    pub reclaimed_bytes: u64,
}

fn is_top_level_log_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("log"))
}

fn is_spill_output_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.starts_with("out-") && name.ends_with(".log"))
}

fn is_residual_tmp_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.ends_with(".tmp") || name.contains(".tmp."))
}

/// 统计 `data_dir/logs/*.log`（非递归顶层 `.log`）以及 `data_dir/logs/outputs/out-*.log` 的文件数与字节数。
pub fn measure_disk_log_stats(data_dir: &Path) -> DiskLogStats {
    measure_log_dir_stats(&data_dir.join("logs"))
}

/// 针对已解析的 `log_dir`（兼容 `NEXUS_MCP_LOG_DIR` 覆盖）统计磁盘日志与溢出输出体积。
pub fn measure_log_dir_stats(log_dir: &Path) -> DiskLogStats {
    let mut stats = DiskLogStats::default();
    if let Ok(entries) = fs::read_dir(log_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !is_top_level_log_file(&path) {
                continue;
            }
            if let Ok(meta) = entry.metadata()
                && meta.is_file()
            {
                stats.log_files_count += 1;
                stats.disk_log_bytes = stats.disk_log_bytes.saturating_add(meta.len());
            }
        }
    }

    let outputs_dir = log_dir.join("outputs");
    if let Ok(entries) = fs::read_dir(outputs_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !is_spill_output_file(&path) {
                continue;
            }
            if let Ok(meta) = entry.metadata()
                && meta.is_file()
            {
                stats.spill_files_count += 1;
                stats.spill_output_bytes = stats.spill_output_bytes.saturating_add(meta.len());
            }
        }
    }

    stats
}

fn zero_log_in_place(path: &Path) -> bool {
    if let Ok(f) = OpenOptions::new().write(true).open(path)
        && f.set_len(0).is_ok()
    {
        let _ = f.sync_data();
        return true;
    }
    false
}

fn remove_or_zero_active_log(path: &Path, len: u64, report: &mut LogSweepReport) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Windows 下若存在共享句柄占用（无法独占 share_mode(0) 打开），严禁先 unlink 触发 STATUS_DELETE_PENDING，优先原地置零
        if OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(path)
            .is_err()
        {
            if len > 0 && zero_log_in_place(path) {
                report.truncated_log_files += 1;
                report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(len);
            }
            return;
        }
    }

    match fs::remove_file(path) {
        Ok(()) => {
            report.deleted_log_files += 1;
            report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(len);
        }
        Err(_) => {
            if len > 0 && zero_log_in_place(path) {
                report.truncated_log_files += 1;
                report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(len);
            }
        }
    }
}

/// 扫描 `data_dir/logs` 执行残留 `.tmp` 清理、过期 `.log` 删除/归零与 `> 10 MiB` -> `2 MiB` 原地尾部截断。
pub fn sweep_disk_logs(data_dir: &Path, log_retention_days: u32) -> LogSweepReport {
    sweep_disk_logs_in_dir(&data_dir.join("logs"), log_retention_days)
}

pub fn sweep_disk_logs_in_dir(log_dir: &Path, log_retention_days: u32) -> LogSweepReport {
    let _guard = lock_disk_logs();
    let mut report = LogSweepReport::default();
    let Ok(entries) = fs::read_dir(log_dir) else {
        return report;
    };

    let days = log_retention_days.clamp(1, 365);
    let max_age = Duration::from_secs((days as u64).saturating_mul(DAY_SECS));
    let tmp_max_age = Duration::from_secs(TMP_RESIDUAL_MAX_AGE_SECS);
    let now = SystemTime::now();

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        let len = meta.len();

        if is_residual_tmp_file(&path) {
            if now.duration_since(mtime).is_ok_and(|age| age > tmp_max_age)
                && fs::remove_file(&path).is_ok()
            {
                report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(len);
            }
            continue;
        }

        if !is_top_level_log_file(&path) {
            continue;
        }

        let is_expired = now.duration_since(mtime).is_ok_and(|age| age > max_age);
        if is_expired {
            remove_or_zero_active_log(&path, len, &mut report);
            continue;
        }

        if len > LOG_TRUNCATE_THRESHOLD_BYTES
            && let Some(reclaimed) = truncate_log_in_place_tail(&path, LOG_KEEP_TAIL_BYTES)
        {
            report.truncated_log_files += 1;
            report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(reclaimed);
        }
    }

    report
}

/// 显式清空磁盘 `.log`（用于 `POST /api/history/clear` 的 `"disk_logs"` 分类）：优先删除，被占用则原地截断为 0。
pub fn clear_disk_logs_in_dir(log_dir: &Path) -> LogSweepReport {
    let _guard = lock_disk_logs();
    let mut report = LogSweepReport::default();
    let Ok(entries) = fs::read_dir(log_dir) else {
        return report;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        if is_residual_tmp_file(&path) {
            if fs::remove_file(&path).is_ok() {
                report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(len);
            }
            continue;
        }
        if !is_top_level_log_file(&path) {
            continue;
        }
        remove_or_zero_active_log(&path, len, &mut report);
    }
    report
}

/// 裁剪尾部残缺的半个 UTF-8 多字节字符前缀，返回 `(裁剪后切片, 被裁剪的尾字节数)`。
fn split_incomplete_utf8_tail(buf: &[u8]) -> (&[u8], usize) {
    if buf.is_empty() {
        return (buf, 0);
    }
    let min_idx = buf.len().saturating_sub(3);
    let mut idx = buf.len() - 1;
    while idx > min_idx && (buf[idx] & 0xC0) == 0x80 {
        idx -= 1;
    }
    if (buf[idx] & 0xC0) != 0x80
        && let Err(err) = std::str::from_utf8(&buf[idx..])
        && err.valid_up_to() == 0
        && err.error_len().is_none()
    {
        return (&buf[..idx], buf.len() - idx);
    }
    (buf, 0)
}

fn align_tail_to_utf8_line(buf: &[u8]) -> (Cow<'_, str>, usize) {
    if buf.is_empty() {
        return (Cow::Borrowed(""), 0);
    }
    let scan_limit = buf.len().min(MAX_LINE_ALIGN_SCAN);
    let mut start = match buf[..scan_limit].iter().position(|&b| b == b'\n') {
        Some(nl_idx) if nl_idx + 1 < buf.len() => nl_idx + 1,
        _ => 0,
    };
    while start < buf.len() && (buf[start] & 0xC0) == 0x80 {
        start += 1;
    }
    let (trimmed, trimmed_tail_bytes) = split_incomplete_utf8_tail(&buf[start..]);
    (String::from_utf8_lossy(trimmed), trimmed_tail_bytes)
}

fn truncate_log_in_place_tail(path: &Path, keep_tail_bytes: usize) -> Option<u64> {
    let mut file = OpenOptions::new().read(true).write(true).open(path).ok()?;
    let orig_len = file.metadata().ok()?.len();
    if orig_len <= LOG_TRUNCATE_THRESHOLD_BYTES {
        return None;
    }

    let read_len = (keep_tail_bytes as u64).min(orig_len) as usize;
    let tail_offset = orig_len.saturating_sub(read_len as u64);
    file.seek(SeekFrom::Start(tail_offset)).ok()?;

    let mut raw_tail = vec![0u8; read_len];
    let mut filled = 0usize;
    while filled < read_len {
        match file.read(&mut raw_tail[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => return None,
        }
    }
    raw_tail.truncate(filled);
    let read_end_offset = tail_offset.saturating_add(filled as u64);

    let (aligned, trimmed_tail_bytes) = align_tail_to_utf8_line(&raw_tail);
    let ts = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    let banner = format!("[nexus log rotated at {ts}: truncated older bytes]\n");
    let base_new_len = (banner.len() + aligned.len()) as u64;
    if base_new_len >= orig_len {
        return None;
    }

    file.seek(SeekFrom::Start(0)).ok()?;
    file.write_all(banner.as_bytes()).ok()?;
    file.write_all(aligned.as_bytes()).ok()?;

    // set_len 前检查截断期间并发追加的增量字节 [orig_len..curr_len)（合并先前尾部半字符前缀），一并清洗写出
    let mut final_len = base_new_len;
    let mut effective_old_len = orig_len;
    if let Ok(curr_meta) = file.metadata() {
        let curr_len = curr_meta.len();
        if curr_len > read_end_offset {
            effective_old_len = curr_len;
            let delta_start = read_end_offset.saturating_sub(trimmed_tail_bytes as u64);
            let raw_delta_len = curr_len.saturating_sub(delta_start);
            let capped_delta_len = raw_delta_len.min(MAX_CONCURRENT_APPEND_BYTES as u64) as usize;
            let seek_pos = curr_len.saturating_sub(capped_delta_len as u64);
            if seek_pos >= base_new_len && file.seek(SeekFrom::Start(seek_pos)).is_ok() {
                let mut delta_buf = vec![0u8; capped_delta_len];
                let mut d_filled = 0usize;
                while d_filled < capped_delta_len {
                    match file.read(&mut delta_buf[d_filled..]) {
                        Ok(0) => break,
                        Ok(n) => d_filled += n,
                        Err(_) => break,
                    }
                }
                delta_buf.truncate(d_filled);
                if !delta_buf.is_empty() {
                    let mut d_start = 0usize;
                    if seek_pos > delta_start {
                        while d_start < delta_buf.len() && (delta_buf[d_start] & 0xC0) == 0x80 {
                            d_start += 1;
                        }
                    }
                    let (d_trimmed, _) = split_incomplete_utf8_tail(&delta_buf[d_start..]);
                    let clean_delta = String::from_utf8_lossy(d_trimmed);
                    if !clean_delta.is_empty()
                        && file.seek(SeekFrom::Start(base_new_len)).is_ok()
                        && file.write_all(clean_delta.as_bytes()).is_ok()
                    {
                        final_len = base_new_len.saturating_add(clean_delta.len() as u64);
                    }
                }
            }
        }
    }

    let _ = file.flush();
    file.set_len(final_len).ok()?;
    let _ = file.sync_data();

    Some(effective_old_len.saturating_sub(final_len))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{File, FileTimes};

    #[test]
    fn sweep_disk_logs_truncates_over_10mib_in_place_on_utf8_newline_and_cleans_stale() {
        let data_dir = std::env::temp_dir().join(format!(
            "nexus-log-maint-test-{}-{}",
            std::process::id(),
            crate::oauth::now_ms()
        ));
        let logs_dir = data_dir.join("logs");
        let outputs_dir = logs_dir.join("outputs");
        fs::create_dir_all(&outputs_dir).unwrap();

        // 1) 构造 > 10 MiB 的多行 UTF-8（含中文）日志文件
        let big_log = logs_dir.join("daemon.log");
        {
            let mut f = File::create(&big_log).unwrap();
            let mut line_no = 0u64;
            let mut written = 0usize;
            let target = (11 * 1024 * 1024) as usize;
            while written < target {
                line_no += 1;
                let line = format!(
                    "2026-12-16T00:00:00Z [INFO] line={line_no:07} 守护进程运行日志载荷测试段落 ABCDEFGHIJ\n"
                );
                f.write_all(line.as_bytes()).unwrap();
                written += line.len();
            }
            f.flush().unwrap();
        }
        let orig_big_len = fs::metadata(&big_log).unwrap().len();
        assert!(orig_big_len > LOG_TRUNCATE_THRESHOLD_BYTES);

        // 2) 构造超过 7 天的旧日志文件与超过 1 小时的残留 .tmp 文件
        let old_log = logs_dir.join("legacy.log");
        fs::write(&old_log, b"stale log content\n").unwrap();
        let old_mtime = SystemTime::now() - Duration::from_secs(9 * DAY_SECS);
        File::options()
            .write(true)
            .open(&old_log)
            .unwrap()
            .set_times(FileTimes::new().set_modified(old_mtime))
            .unwrap();

        let old_tmp = logs_dir.join("write.tmp.123");
        fs::write(&old_tmp, b"partial tmp").unwrap();
        let old_tmp_time = SystemTime::now() - Duration::from_secs(7_200);
        File::options()
            .write(true)
            .open(&old_tmp)
            .unwrap()
            .set_times(FileTimes::new().set_modified(old_tmp_time))
            .unwrap();

        // 3) 构造 spill 输出文件验证统计
        let spill = outputs_dir.join("out-999-1-1.log");
        fs::write(&spill, vec![b'S'; 4096]).unwrap();

        let pre_stats = measure_disk_log_stats(&data_dir);
        assert_eq!(pre_stats.log_files_count, 2);
        assert_eq!(pre_stats.spill_files_count, 1);
        assert_eq!(pre_stats.spill_output_bytes, 4096);

        let report = sweep_disk_logs(&data_dir, 7);
        assert_eq!(report.deleted_log_files, 1, "过期旧日志应被删除");
        assert_eq!(report.truncated_log_files, 1, ">10MiB 日志应原地截断");
        assert!(report.reclaimed_bytes > 8 * 1024 * 1024);
        assert!(!old_log.exists());
        assert!(!old_tmp.exists());

        let after_content = fs::read_to_string(&big_log).unwrap();
        assert!(
            after_content.starts_with("[nexus log rotated at "),
            "首行应包含轮转标记"
        );
        assert!(
            after_content.len() <= LOG_KEEP_TAIL_BYTES + 128,
            "截断后大小应约为 2 MiB: {}",
            after_content.len()
        );
        let second_line = after_content.lines().nth(1).unwrap_or("");
        assert!(
            second_line.starts_with("2026-12-16T00:00:00Z [INFO] line="),
            "第二行必须严格对齐到完整换行符起始边界，实际: {second_line}"
        );
        assert!(!after_content.contains('\u{FFFD}'), "不得破坏多字节 UTF-8");

        let _ = fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn giant_single_line_cjk_and_incomplete_utf8_tail_are_preserved_and_cleaned() {
        // 1) 超长单行中文（> 64 KiB 搜索窗口后才有换行）+ 首部孤立续字节 + 中间非法字节 + 尾部残缺半个汉字
        let cjk_chunk = "守护进程超长单行中文日志载荷测试段落";
        let mut raw = vec![0xB8, 0xAD]; // 首部孤立 UTF-8 续字节
        while raw.len() < MAX_LINE_ALIGN_SCAN + 8_192 {
            raw.extend_from_slice(cjk_chunk.as_bytes());
        }
        raw.push(0xFF); // 中间非法单字节
        raw.extend_from_slice("换行前中文\n换行后尾部段落".as_bytes());
        let full_char = "中".as_bytes(); // [0xE4, 0xB8, 0xAD]
        raw.extend_from_slice(&full_char[..2]); // 尾部残缺 2 字节 UTF-8 前缀

        let (aligned, trimmed_bytes) = align_tail_to_utf8_line(&raw);
        assert_eq!(trimmed_bytes, 2, "应精确识别并裁剪尾部 2 字节残缺汉字前缀");
        assert!(
            aligned.len() > MAX_LINE_ALIGN_SCAN,
            "超过 64KiB 才有换行时不应丢弃前半段超长单行内容"
        );
        assert!(
            aligned.starts_with("守护进程"),
            "首部孤立续字节应被跳过并对齐到首个完整汉字"
        );
        assert!(
            aligned.ends_with("换行后尾部段落"),
            "尾部残缺半个 UTF-8 字符应被干净裁剪而非变成乱码"
        );
        assert!(
            aligned.contains('\u{FFFD}'),
            "中间非法字节应经 from_utf8_lossy 清洗为替换符"
        );

        // 2) > 10 MiB 纯单行中文无换行日志文件 + 尾部残缺 UTF-8 字节原地截断端到端验证
        let data_dir = std::env::temp_dir().join(format!(
            "nexus-log-maint-cjk-{}-{}",
            std::process::id(),
            crate::oauth::now_ms()
        ));
        let logs_dir = data_dir.join("logs");
        fs::create_dir_all(&logs_dir).unwrap();
        let single_line_log = logs_dir.join("giant_single_line.log");
        {
            let mut f = File::create(&single_line_log).unwrap();
            let block = cjk_chunk.repeat(512);
            let mut written = 0usize;
            let target = (10 * 1024 * 1024 + 512 * 1024) as usize;
            while written < target {
                f.write_all(block.as_bytes()).unwrap();
                written += block.len();
            }
            // 追加残缺的半个中文字符（仅 1 个前导字节 0xE6）
            f.write_all(&[0xE6]).unwrap();
            f.flush().unwrap();
        }

        let rep = sweep_disk_logs(&data_dir, 7);
        assert_eq!(rep.truncated_log_files, 1);
        let rotated = fs::read_to_string(&single_line_log).unwrap();
        assert!(rotated.starts_with("[nexus log rotated at "));
        assert!(
            rotated.len() >= LOG_KEEP_TAIL_BYTES - 16 && rotated.len() <= LOG_KEEP_TAIL_BYTES + 128,
            "无换行超长单行截断后仍应保留约 2 MiB 尾部: {}",
            rotated.len()
        );
        assert!(
            !rotated.contains('\u{FFFD}'),
            "首尾多字节边界裁剪后不得产生任何 UTF-8 替换损坏符"
        );

        let _ = fs::remove_dir_all(&data_dir);
    }
}
