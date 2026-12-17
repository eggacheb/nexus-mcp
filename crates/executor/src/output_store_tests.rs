use std::collections::HashSet;
use std::fs::{self, File, FileTimes};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use super::*;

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
    let mut sink = OutputSink::new_with_spill_cap(256, Some(&dir), 1024);
    sink.push_chunk(&vec![b'A'; 600]);
    assert!(!sink.cap_reached());
    assert_eq!(sink.total_bytes(), 600);

    sink.push_chunk(&vec![b'B'; 600]);
    assert!(sink.cap_reached());
    assert_eq!(sink.total_bytes(), 1024);
    assert_eq!(sink.total_observed_bytes(), 1200);

    sink.push_chunk(b"EXTRA_TAIL");
    assert_eq!(sink.total_bytes(), 1024);
    assert_eq!(sink.total_observed_bytes(), 1210);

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

    for i in 0..2 {
        let p = dir.join(format!("old-{i}.log"));
        let f = File::create(&p).unwrap();
        let old_time = now - Duration::from_secs(25 * 3600);
        f.set_times(FileTimes::new().set_modified(old_time)).unwrap();
    }
    for i in 0..55 {
        let p = dir.join(format!("fresh-{i:03}.log"));
        let f = File::create(&p).unwrap();
        let mtime = now - Duration::from_secs((55 - i) as u64 * 60);
        f.set_times(FileTimes::new().set_modified(mtime)).unwrap();
    }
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
fn sweep_expired_spill_files_protects_active_entries_and_reclaims_stale() {
    let dir = temp_output_dir("sweep-protected");
    let now = SystemTime::now();
    let old_time = now - Duration::from_secs(8 * 86_400);

    let active_spill = dir.join("out-100-1-1.log");
    fs::write(&active_spill, vec![b'X'; 512]).unwrap();
    File::options()
        .write(true)
        .open(&active_spill)
        .unwrap()
        .set_times(FileTimes::new().set_modified(old_time))
        .unwrap();

    let expired_spill = dir.join("out-100-1-2.log");
    fs::write(&expired_spill, vec![b'Y'; 1024]).unwrap();
    File::options()
        .write(true)
        .open(&expired_spill)
        .unwrap()
        .set_times(FileTimes::new().set_modified(old_time))
        .unwrap();

    let fresh_spill = dir.join("out-200-1-3.log");
    fs::write(&fresh_spill, vec![b'Z'; 256]).unwrap();

    let mut protected = HashSet::new();
    protected.insert(active_spill.clone());

    let store = JobOutputStore::new(Some(dir.clone()));
    let (deleted, bytes) =
        store.sweep_expired_with_protected(Duration::from_secs(7 * 86_400), &protected);
    assert_eq!(deleted, 1);
    assert_eq!(bytes, 1024);
    assert!(active_spill.exists(), "保护集中的活跃任务溢出文件不能被误删");
    assert!(!expired_spill.exists(), "过期溢出文件应被清理");
    assert!(fresh_spill.exists(), "未过期溢出文件应保留");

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

#[test]
fn unregistered_active_output_sink_survives_zero_age_sweep_and_reads_intact() {
    let dir = temp_output_dir("live-unregistered");
    let now = SystemTime::now();
    let aged_mtime = now - Duration::from_secs(120);

    // 模拟长耗时同步 bash / job_start 入表间隙：仅创建 OutputSink，未注册进 JobRegistry
    let mut sink = OutputSink::new(64, Some(&dir));
    let payload = "同步长耗时命令未入JobRegistry溢出保护测试\n".repeat(32);
    sink.push_chunk(payload.as_bytes());
    assert!(sink.is_preview_truncated());
    let live_path = sink.spill_path().expect("应创建落盘文件").to_path_buf();

    // 将活跃落盘文件 mtime 拨回 120 秒前，验证超过 5 秒最小年龄后仍受 LIVE_SPILL_PATHS 保护
    File::options()
        .write(true)
        .open(&live_path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(aged_mtime))
        .unwrap();

    // 同目录放置：1) 大写后缀陈旧孤儿文件（应被大小写无关匹配清理）；2) < 5 秒新建文件（应受最小年龄保护）
    let stale_upper = dir.join("OUT-100-1-99.LOG");
    fs::write(&stale_upper, vec![b'S'; 768]).unwrap();
    File::options()
        .write(true)
        .open(&stale_upper)
        .unwrap()
        .set_times(FileTimes::new().set_modified(aged_mtime))
        .unwrap();

    let fresh_new = dir.join("out-200-1-100.log");
    fs::write(&fresh_new, vec![b'N'; 128]).unwrap();

    let store = JobOutputStore::new(Some(dir.clone()));
    let (deleted, reclaimed) = store.sweep_expired_spill_files(Duration::ZERO);
    assert_eq!(deleted, 1, "仅陈旧孤儿文件应被删除");
    assert_eq!(reclaimed, 768);
    assert!(!stale_upper.exists(), "大写 OUT-*.LOG 陈旧孤儿文件应被清理");
    assert!(fresh_new.exists(), "< 5s 新建文件不得被零阈值清扫误删");
    assert!(live_path.exists(), "未入 JobRegistry 的活跃 OutputSink 文件不得被误删");

    // cleanup_output_dir 同样必须保护 LIVE_SPILL_PATHS 与 < 5s 新建文件
    let removed_by_cleanup = cleanup_output_dir(&dir, SystemTime::now(), Duration::ZERO, 0);
    assert_eq!(removed_by_cleanup, 0);
    assert!(live_path.exists());
    assert!(fresh_new.exists());

    // 验证 read_slice 跨页完整可读且无损
    let mut offset = 0u64;
    let mut combined = String::new();
    while offset < sink.total_bytes() {
        let slice = sink.read_slice(offset, 97, true);
        assert!(!slice.output.is_empty(), "活跃落盘切片读取不得为空");
        combined.push_str(&slice.output);
        assert!(slice.next_offset > offset);
        offset = slice.next_offset;
    }
    assert_eq!(combined, payload);

    // 释放 OutputSink 后 RAII 自动注销，再次清扫即可回收已超龄的旧落盘文件
    drop(sink);
    let (deleted_after_drop, _) = store.sweep_expired_spill_files(Duration::ZERO);
    assert_eq!(deleted_after_drop, 1, "OutputSink Drop 后应解除保护并可被清扫");
    assert!(!live_path.exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn normalize_spill_path_key_handles_verbatim_slashes_and_platform_case() {
    let verbatim = PathBuf::from(r"\\?\D:\Github\Nexus-Mcp\logs\outputs\OUT-1-2-3.LOG");
    let slash_mix = PathBuf::from("D:/Github/Nexus-Mcp/logs/outputs/OUT-1-2-3.LOG/");
    assert_eq!(
        normalize_spill_path_key(&verbatim),
        normalize_spill_path_key(&slash_mix)
    );
    let unc = PathBuf::from(r"\\?\UNC\Srv\Share\logs\out-1.log");
    let unc_key = normalize_spill_path_key(&unc);
    assert!(unc_key.starts_with("//srv/share/") || unc_key.starts_with("//Srv/Share/"));
    #[cfg(windows)]
    {
        let lower = PathBuf::from("d:/github/nexus-mcp/logs/outputs/out-1-2-3.log");
        assert_eq!(
            normalize_spill_path_key(&verbatim),
            normalize_spill_path_key(&lower)
        );
    }
}
