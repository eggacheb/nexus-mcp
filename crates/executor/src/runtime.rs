//! 执行层协议运行时：泛型 `BufRead`/`Write` 驱动的双车道调度与优雅关停状态机（ADR-0011）。

use std::borrow::Cow;
use std::collections::VecDeque;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;

use serde::Deserialize;
use serde_json::Value;

/// 双车道各自默认最大并发工作线程数（ADR-0011）
const DEFAULT_LANE_MAX_WORKERS: usize = 16;

/// 仅提取路由所需的最小字段，避免在单线程读循环里为大请求体（如数 MB write）完整构建 serde_json::Value。
/// `op` 使用 `Cow<str>` 兼容含 Unicode 转义的合法 JSON；`job_id`/`wait_ms` 仅在 `job_output` 时读取，避免非预期类型干扰其他 op 路由。
#[derive(Deserialize)]
struct LaneProbe<'a> {
    #[serde(borrow)]
    op: Option<Cow<'a, str>>,
    job_id: Option<Value>,
    wait_ms: Option<Value>,
}

/// 判断请求是否归入 control 车道：ping、job_kill、list_dir、省略 job_id 的 job_output 概览，
/// 以及显式 `wait_ms: 0` 的 job_output；独立于 ordinary 车道，确保慢请求打满槽位时不会饿死控制与健康指令。
/// 带 job_id 且缺省 wait_ms 或 wait_ms > 0 的 job_output 一律走 ordinary 车道（ADR-0011）。
pub(crate) fn is_control_request(line: &str) -> bool {
    let Ok(probe) = serde_json::from_str::<LaneProbe<'_>>(line) else {
        return true;
    };
    match probe.op.as_deref() {
        Some("ping") | Some("job_kill") | Some("list_dir") => true,
        Some("job_output") => {
            let has_job_id = probe
                .job_id
                .as_ref()
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !has_job_id {
                true
            } else {
                probe.wait_ms.as_ref().and_then(Value::as_u64) == Some(0)
            }
        }
        _ => false,
    }
}

struct LaneState {
    queue: VecDeque<String>,
    active_workers: usize,
    idle_workers: usize,
    closed: bool,
}

/// 确保工作线程无论正常退出还是 panic 都会递减活跃槽位计数，避免并发槽位永久泄漏。
struct WorkerGuard {
    shared: Arc<(Mutex<LaneState>, Condvar)>,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        let (lock, _) = &*self.shared;
        if let Ok(mut state) = lock.lock() {
            state.active_workers = state.active_workers.saturating_sub(1);
        }
    }
}

/// 纯标准库惰性线程池：按需拉起最多 `max_workers` 条工作线程，所有响应经 `out_tx` 顺序写回。
struct LanePool<F> {
    shared: Arc<(Mutex<LaneState>, Condvar)>,
    max_workers: usize,
    out_tx: mpsc::Sender<Value>,
    cancel: Arc<AtomicBool>,
    dispatcher: Arc<F>,
    handles: Vec<thread::JoinHandle<()>>,
}

impl<F> LanePool<F>
where
    F: Fn(&str, &AtomicBool) -> Value + Send + Sync + 'static,
{
    fn new(
        max_workers: usize,
        out_tx: mpsc::Sender<Value>,
        cancel: Arc<AtomicBool>,
        dispatcher: Arc<F>,
    ) -> Self {
        Self {
            shared: Arc::new((
                Mutex::new(LaneState {
                    queue: VecDeque::new(),
                    active_workers: 0,
                    idle_workers: 0,
                    closed: false,
                }),
                Condvar::new(),
            )),
            max_workers: max_workers.max(1),
            out_tx,
            cancel,
            dispatcher,
            handles: Vec::new(),
        }
    }

    fn submit(&mut self, line: String) {
        let should_spawn = {
            let (lock, cvar) = &*self.shared;
            let mut state = lock.lock().expect("车道锁不应中毒");
            if state.closed {
                return;
            }
            state.queue.push_back(line);
            let spawn =
                state.queue.len() > state.idle_workers && state.active_workers < self.max_workers;
            if spawn {
                state.active_workers += 1;
            }
            cvar.notify_one();
            spawn
        };
        if should_spawn {
            self.handles.retain(|h| !h.is_finished());
            let shared = Arc::clone(&self.shared);
            let out_tx = self.out_tx.clone();
            let cancel = Arc::clone(&self.cancel);
            let dispatcher = Arc::clone(&self.dispatcher);
            let handle = thread::spawn(move || {
                let _guard = WorkerGuard {
                    shared: Arc::clone(&shared),
                };
                let (lock, cvar) = &*shared;
                loop {
                    let task = {
                        let mut state = lock.lock().expect("车道锁不应中毒");
                        loop {
                            if cancel.load(Ordering::Acquire) {
                                break None;
                            }
                            if let Some(line) = state.queue.pop_front() {
                                break Some(line);
                            }
                            if state.closed {
                                break None;
                            }
                            state.idle_workers += 1;
                            state = cvar.wait(state).expect("车道条件变量不应中毒");
                            state.idle_workers = state.idle_workers.saturating_sub(1);
                        }
                    };
                    let Some(line) = task else {
                        break;
                    };
                    if cancel.load(Ordering::Acquire) {
                        break;
                    }
                    let response = dispatcher(&line, cancel.as_ref());
                    if cancel.load(Ordering::Acquire) {
                        break;
                    }
                    if out_tx.send(response).is_err() {
                        break;
                    }
                }
            });
            self.handles.push(handle);
        }
    }

    fn shutdown(mut self) {
        {
            let (lock, cvar) = &*self.shared;
            let mut state = lock.lock().expect("车道锁不应中毒");
            state.closed = true;
            state.queue.clear();
            cvar.notify_all();
        }
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
        // self 随方法结束被 drop，连同内部持有的 out_tx 一并释放，避免 writer.join() 死锁
    }
}

/// 驱动执行层主循环（默认双车道各 16 并发）。
pub(crate) fn run<R, W, F, S>(reader: R, writer: W, dispatcher: F, on_shutdown: S)
where
    R: BufRead,
    W: Write + Send + 'static,
    F: Fn(&str, &AtomicBool) -> Value + Send + Sync + 'static,
    S: Fn() + Send + Sync + 'static,
{
    run_with_workers(
        reader,
        writer,
        DEFAULT_LANE_MAX_WORKERS,
        dispatcher,
        on_shutdown,
    );
}

/// 驱动执行层主循环，支持指定单车道最大并发数（用于测试验证无队头阻塞）。
fn run_with_workers<R, W, F, S>(
    reader: R,
    mut writer: W,
    max_workers: usize,
    dispatcher: F,
    on_shutdown: S,
) where
    R: BufRead,
    W: Write + Send + 'static,
    F: Fn(&str, &AtomicBool) -> Value + Send + Sync + 'static,
    S: Fn() + Send + Sync + 'static,
{
    let cancel = Arc::new(AtomicBool::new(false));
    let on_shutdown = Arc::new(on_shutdown);
    let (out_tx, out_rx) = mpsc::channel::<Value>();
    let writer_cancel = Arc::clone(&cancel);
    let writer_on_shutdown = Arc::clone(&on_shutdown);
    let writer_handle = thread::spawn(move || {
        while let Ok(response) = out_rx.recv() {
            if writer_cancel.load(Ordering::Acquire) {
                break;
            }
            if writeln!(writer, "{response}")
                .and_then(|_| writer.flush())
                .is_err()
            {
                writer_cancel.store(true, Ordering::Release);
                // 即使主线程仍阻塞在同步 BufRead 上且对端未关闭 stdin，写失败也要立即树杀后台任务
                writer_on_shutdown();
                break;
            }
        }
    });

    let dispatcher = Arc::new(dispatcher);
    let mut control_lane = LanePool::new(
        max_workers,
        out_tx.clone(),
        Arc::clone(&cancel),
        Arc::clone(&dispatcher),
    );
    let mut ordinary_lane = LanePool::new(
        max_workers,
        out_tx.clone(),
        Arc::clone(&cancel),
        Arc::clone(&dispatcher),
    );

    // 注：基于标准库同步阻塞 BufRead；若 writer 先失败，读循环在收到后续输入或对端关闭（EOF）时感知 cancel 并退出。
    for line in reader.lines() {
        match line {
            Ok(line) => {
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if is_control_request(trimmed) {
                    control_lane.submit(trimmed.to_string());
                } else {
                    ordinary_lane.submit(trimmed.to_string());
                }
            }
            Err(_) => break,
        }
    }

    // reader EOF 或写响应失败意味着协议层已离开：
    // 1) 立即置位实例取消令牌并先树杀已在跑的后台任务，不让慢 bash 拖慢后台清理；
    // 2) 关闭双车道（消费 self 释放其持有的 out_tx）并回收 writer 线程；
    // 3) 二次兜底调用关停回调，清理关停收尾瞬间由 bash 转入的后台任务。
    cancel.store(true, Ordering::Release);
    on_shutdown();
    control_lane.shutdown();
    ordinary_lane.shutdown();
    drop(out_tx);
    let _ = writer_handle.join();
    on_shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{self, Read};
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    /// 纯标准库内存 BufRead 桩：由 mpsc 通道逐行喂入请求，发送端 drop 即模拟 EOF。
    struct ChannelBufReader {
        rx: mpsc::Receiver<String>,
        buf: Vec<u8>,
        pos: usize,
        on_read: Option<mpsc::Sender<()>>,
    }

    impl ChannelBufReader {
        fn new(rx: mpsc::Receiver<String>) -> Self {
            Self {
                rx,
                buf: Vec::new(),
                pos: 0,
                on_read: None,
            }
        }

        fn with_read_signal(rx: mpsc::Receiver<String>, on_read: mpsc::Sender<()>) -> Self {
            Self {
                rx,
                buf: Vec::new(),
                pos: 0,
                on_read: Some(on_read),
            }
        }
    }

    impl Read for ChannelBufReader {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let available = self.fill_buf()?;
            if available.is_empty() {
                return Ok(0);
            }
            let n = available.len().min(out.len());
            out[..n].copy_from_slice(&available[..n]);
            self.consume(n);
            Ok(n)
        }
    }

    impl BufRead for ChannelBufReader {
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            if self.pos >= self.buf.len() {
                self.buf.clear();
                self.pos = 0;
                if let Ok(line) = self.rx.recv() {
                    self.buf.extend_from_slice(line.as_bytes());
                    if let Some(tx) = &self.on_read {
                        let _ = tx.send(());
                    }
                }
            }
            Ok(&self.buf[self.pos..])
        }

        fn consume(&mut self, amt: usize) {
            self.pos = (self.pos + amt).min(self.buf.len());
        }
    }

    /// 内存 Write 桩：每写完一行就通过 mpsc 发回，便于测试断言实时响应顺序。
    struct LineCaptureWriter {
        tx: mpsc::Sender<String>,
        partial: Vec<u8>,
        on_drop: Option<Box<dyn FnOnce() + Send>>,
    }

    impl LineCaptureWriter {
        fn new(tx: mpsc::Sender<String>) -> Self {
            Self {
                tx,
                partial: Vec::new(),
                on_drop: None,
            }
        }

        fn with_on_drop(tx: mpsc::Sender<String>, on_drop: impl FnOnce() + Send + 'static) -> Self {
            Self {
                tx,
                partial: Vec::new(),
                on_drop: Some(Box::new(on_drop)),
            }
        }
    }

    impl Drop for LineCaptureWriter {
        fn drop(&mut self) {
            if let Some(cb) = self.on_drop.take() {
                cb();
            }
        }
    }

    impl Write for LineCaptureWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.partial.extend_from_slice(buf);
            while let Some(pos) = self.partial.iter().position(|&b| b == b'\n') {
                let line = String::from_utf8_lossy(&self.partial[..pos]).into_owned();
                self.partial.drain(..=pos);
                let _ = self.tx.send(line);
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn eof_shutdown_returns_quickly_without_deadlock_and_triggers_callback() {
        let (in_tx, in_rx) = mpsc::channel::<String>();
        let (out_tx, _out_rx) = mpsc::channel::<String>();
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (shutdown1_tx, shutdown1_rx) = mpsc::channel::<()>();
        let shutdown1_rx = Arc::new(Mutex::new(shutdown1_rx));
        let events: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
        let events_worker = Arc::clone(&events);
        let events_writer = Arc::clone(&events);
        let events_shutdown = Arc::clone(&events);
        let shutdown_calls = Arc::new(AtomicUsize::new(0));
        let shutdown_ref = Arc::clone(&shutdown_calls);

        let runner = thread::spawn(move || {
            run(
                ChannelBufReader::new(in_rx),
                LineCaptureWriter::with_on_drop(out_tx, move || {
                    events_writer.lock().unwrap().push("writer_dropped");
                }),
                move |_line, cancel| {
                    let _ = entered_tx.send(());
                    // 严格验证：即使 worker 等待 shutdown_1 完成才退出，首次 on_shutdown 也必须先于车道关闭执行（不死锁）
                    shutdown1_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(2))
                        .expect("首次 on_shutdown 必须先于车道关闭执行");
                    assert!(
                        cancel.load(Ordering::Acquire),
                        "触发 on_shutdown 前必须已置位实例取消令牌"
                    );
                    events_worker.lock().unwrap().push("worker_cancelled");
                    json!({ "id": 1, "ok": true })
                },
                move || {
                    let idx = shutdown_ref.fetch_add(1, Ordering::SeqCst);
                    if idx == 0 {
                        events_shutdown.lock().unwrap().push("shutdown_1");
                        let _ = shutdown1_tx.send(());
                    } else {
                        events_shutdown.lock().unwrap().push("shutdown_2");
                    }
                },
            );
        });

        in_tx
            .send("{\"id\":1,\"op\":\"bash\"}\n".to_string())
            .unwrap();
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("阻塞中的 worker 应已启动");

        let started = Instant::now();
        drop(in_tx);
        runner.join().expect("EOF 关停不应死锁");
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_secs(1),
            "EOF 关停应在毫秒级完成，实际耗时 {elapsed:?}"
        );
        assert_eq!(shutdown_calls.load(Ordering::SeqCst), 2);
        let trace = events.lock().unwrap().clone();
        assert_eq!(
            trace,
            vec!["shutdown_1", "worker_cancelled", "writer_dropped", "shutdown_2"]
        );
    }

    #[test]
    fn slow_ordinary_request_does_not_block_control_lane() {
        let (in_tx, in_rx) = mpsc::channel::<String>();
        let (out_tx, out_rx) = mpsc::channel::<String>();
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));

        let runner = thread::spawn(move || {
            run_with_workers(
                ChannelBufReader::new(in_rx),
                LineCaptureWriter::new(out_tx),
                1,
                move |line, _cancel| {
                    let v: Value = serde_json::from_str(line).unwrap();
                    if v["op"] == "bash" {
                        let _ = entered_tx.send(());
                        let _ = release_rx
                            .lock()
                            .unwrap()
                            .recv_timeout(Duration::from_secs(5));
                        json!({ "id": v["id"], "ok": true, "op": "bash" })
                    } else {
                        json!({ "id": v["id"], "ok": true, "pong": true })
                    }
                },
                || {},
            );
        });

        // 1) 发送占满 ordinary 车道（max_workers=1）的慢请求
        in_tx
            .send("{\"id\":1,\"op\":\"bash\"}\n".to_string())
            .unwrap();
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("慢 ordinary 请求应已进入执行");

        // 2) 在慢请求尚未释放前发送 control 车道的 ping，必须立即返回
        in_tx
            .send("{\"id\":2,\"op\":\"ping\"}\n".to_string())
            .unwrap();
        let first_line = out_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("control 车道 ping 不应被 ordinary 慢请求阻塞");
        let first_json: Value = serde_json::from_str(&first_line).unwrap();
        assert_eq!(first_json["id"], 2);
        assert_eq!(first_json["pong"], true);

        // 3) 释放慢请求并关闭输入触发优雅关停
        let _ = release_tx.send(());
        let second_line = out_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("释放后 ordinary 请求应返回");
        let second_json: Value = serde_json::from_str(&second_line).unwrap();
        assert_eq!(second_json["id"], 1);

        drop(in_tx);
        runner.join().expect("runtime 线程应干净退出");
    }

    #[test]
    fn cancel_tokens_are_isolated_across_runtime_instances() {
        let (in_a_tx, in_a_rx) = mpsc::channel::<String>();
        let (in_b_tx, in_b_rx) = mpsc::channel::<String>();
        let (out_a_tx, _out_a_rx) = mpsc::channel::<String>();
        let (out_b_tx, out_b_rx) = mpsc::channel::<String>();
        let (a_entered_tx, a_entered_rx) = mpsc::channel::<()>();
        let a_saw_cancel = Arc::new(AtomicBool::new(false));
        let a_saw_cancel_ref = Arc::clone(&a_saw_cancel);

        let runner_a = thread::spawn(move || {
            run(
                ChannelBufReader::new(in_a_rx),
                LineCaptureWriter::new(out_a_tx),
                move |_line, cancel| {
                    let _ = a_entered_tx.send(());
                    while !cancel.load(Ordering::Acquire) {
                        thread::sleep(Duration::from_millis(5));
                    }
                    a_saw_cancel_ref.store(true, Ordering::Release);
                    json!({ "ok": true })
                },
                || {},
            );
        });

        let runner_b = thread::spawn(move || {
            run(
                ChannelBufReader::new(in_b_rx),
                LineCaptureWriter::new(out_b_tx),
                |_line, cancel| json!({ "ok": true, "cancelled": cancel.load(Ordering::Acquire) }),
                || {},
            );
        });

        // 先等实例 A 进入 dispatcher 轮询 cancel，再 EOF 关停实例 A
        in_a_tx
            .send("{\"id\":1,\"op\":\"bash\"}\n".to_string())
            .unwrap();
        a_entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("实例 A 应已进入 dispatcher");
        drop(in_a_tx);
        runner_a.join().expect("实例 A 应退出");

        assert!(
            a_saw_cancel.load(Ordering::Acquire),
            "实例 A EOF 关停后其取消令牌必须置为 true"
        );

        // 实例 A 关停后，实例 B 的取消令牌必须仍为 false 且可正常处理请求
        in_b_tx
            .send("{\"id\":2,\"op\":\"ping\"}\n".to_string())
            .unwrap();
        let line_b = out_b_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("实例 B 不应受实例 A EOF 影响");
        let json_b: Value = serde_json::from_str(&line_b).unwrap();
        assert_eq!(json_b["cancelled"], false);

        drop(in_b_tx);
        runner_b.join().expect("实例 B 应干净退出");
    }

    #[test]
    fn write_failure_stops_reader_loop_and_triggers_shutdown() {
        struct FailingWriter {
            on_drop: mpsc::Sender<()>,
        }
        impl Write for FailingWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        impl Drop for FailingWriter {
            fn drop(&mut self) {
                let _ = self.on_drop.send(());
            }
        }

        let (in_tx, in_rx) = mpsc::channel::<String>();
        let (writer_dropped_tx, writer_dropped_rx) = mpsc::channel::<()>();
        let shutdown_calls = Arc::new(AtomicUsize::new(0));
        let shutdown_ref = Arc::clone(&shutdown_calls);
        let dispatch_count = Arc::new(AtomicUsize::new(0));
        let dispatch_ref = Arc::clone(&dispatch_count);

        let runner = thread::spawn(move || {
            run(
                ChannelBufReader::new(in_rx),
                FailingWriter {
                    on_drop: writer_dropped_tx,
                },
                move |_line, _cancel| {
                    dispatch_ref.fetch_add(1, Ordering::SeqCst);
                    json!({ "ok": true })
                },
                move || {
                    shutdown_ref.fetch_add(1, Ordering::SeqCst);
                },
            );
        });

        // 1) 发送第一条请求，等待 writer_handle 在 BrokenPipe 置位 cancel、立即触发树杀并退出时 drop FailingWriter
        in_tx
            .send("{\"id\":1,\"op\":\"ping\"}\n".to_string())
            .unwrap();
        writer_dropped_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("writer 写失败后应置位 cancel 并退出线程");
        assert!(
            shutdown_calls.load(Ordering::SeqCst) >= 1,
            "写失败时即使 stdin 未 EOF 且无后续输入，也必须立即触发后台任务树杀回调"
        );

        // 2) 在不关闭 in_tx（未 EOF）的情况下再送一行：读循环应感知 cancel 立刻退出并触发关停回调
        let _ = in_tx.send("{\"id\":2,\"op\":\"ping\"}\n".to_string());
        let started = Instant::now();
        runner.join().expect("写失败后 runtime 应退出而不死等 EOF");
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(shutdown_calls.load(Ordering::SeqCst) >= 2);
        assert_eq!(dispatch_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn queued_request_is_not_dispatched_after_cancel_on_eof() {
        let (in_tx, in_rx) = mpsc::channel::<String>();
        let (out_tx, _out_rx) = mpsc::channel::<String>();
        let (read_tx, read_rx) = mpsc::channel::<()>();
        let (first_started_tx, first_started_rx) = mpsc::channel::<()>();
        let (first_done_tx, first_done_rx) = mpsc::channel::<()>();
        let first_done_rx = Arc::new(Mutex::new(first_done_rx));
        let shutdown_calls = Arc::new(AtomicUsize::new(0));
        let shutdown_ref = Arc::clone(&shutdown_calls);
        let second_dispatched = Arc::new(AtomicBool::new(false));
        let second_dispatched_ref = Arc::clone(&second_dispatched);

        let runner = thread::spawn(move || {
            run_with_workers(
                ChannelBufReader::with_read_signal(in_rx, read_tx),
                LineCaptureWriter::new(out_tx),
                1,
                move |line, cancel| {
                    let parsed: Value = serde_json::from_str(line).unwrap();
                    if parsed["id"] == 1 {
                        let _ = first_started_tx.send(());
                        while !cancel.load(Ordering::Acquire) {
                            thread::sleep(Duration::from_millis(5));
                        }
                        let _ = first_done_tx.send(());
                    } else {
                        second_dispatched_ref.store(true, Ordering::SeqCst);
                    }
                    json!({ "id": parsed["id"], "ok": true })
                },
                move || {
                    if shutdown_ref.fetch_add(1, Ordering::SeqCst) == 0 {
                        // 在双车道关闭（queue.clear）之前等 worker 结束第 1 条任务并回到出队循环，确定性命中 cancel 守卫
                        let _ = first_done_rx
                            .lock()
                            .unwrap()
                            .recv_timeout(Duration::from_secs(2));
                    }
                },
            );
        });

        in_tx
            .send("{\"id\":1,\"op\":\"bash\"}\n".to_string())
            .unwrap();
        read_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        first_started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("第 1 条慢请求应已进入 worker");

        // 第 2 条请求在单 worker 忙碌时排入队列，确认读线程已消费后再 EOF 置位 cancel
        in_tx
            .send("{\"id\":2,\"op\":\"write\"}\n".to_string())
            .unwrap();
        read_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(in_tx);

        runner.join().expect("runtime 应干净退出");
        assert!(
            !second_dispatched.load(Ordering::SeqCst),
            "EOF 置位 cancel 后，队列中尚未执行的请求不得再被派发"
        );
    }

    #[test]
    fn lane_pool_expands_up_to_max_workers_and_reclaims_slots() {
        let (in_tx, in_rx) = mpsc::channel::<String>();
        let (out_tx, out_rx) = mpsc::channel::<String>();
        let (both_entered_tx, both_entered_rx) = mpsc::channel::<u64>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let in_flight_ref = Arc::clone(&in_flight);
        let max_in_flight_ref = Arc::clone(&max_in_flight);

        let runner = thread::spawn(move || {
            run_with_workers(
                ChannelBufReader::new(in_rx),
                LineCaptureWriter::new(out_tx),
                2,
                move |line, _cancel| {
                    let parsed: Value = serde_json::from_str(line).unwrap();
                    let id = parsed["id"].as_u64().unwrap();
                    let cur = in_flight_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    max_in_flight_ref.fetch_max(cur, Ordering::SeqCst);
                    if id <= 2 {
                        let _ = both_entered_tx.send(id);
                        let _ = release_rx.lock().unwrap().recv_timeout(Duration::from_secs(2));
                    }
                    in_flight_ref.fetch_sub(1, Ordering::SeqCst);
                    json!({ "id": id, "ok": true })
                },
                || {},
            );
        });

        // 连续提交 3 条 ordinary 请求，max_workers = 2：前两条必须并发进入，第 3 条等待槽位回收后再执行
        in_tx.send("{\"id\":1,\"op\":\"bash\"}\n".to_string()).unwrap();
        in_tx.send("{\"id\":2,\"op\":\"bash\"}\n".to_string()).unwrap();
        in_tx.send("{\"id\":3,\"op\":\"bash\"}\n".to_string()).unwrap();

        let first = both_entered_rx.recv_timeout(Duration::from_secs(2)).expect("worker 1 应启动");
        let second = both_entered_rx.recv_timeout(Duration::from_secs(2)).expect("worker 2 应扩容并行启动");
        assert_ne!(first, second);
        assert_eq!(max_in_flight.load(Ordering::SeqCst), 2, "并发槽位上限不得超过 max_workers=2");

        // 放行两条慢请求，第 3 条随后复用槽位完成
        let _ = release_tx.send(());
        let _ = release_tx.send(());

        let mut ids = Vec::new();
        for _ in 0..3 {
            let line = out_rx.recv_timeout(Duration::from_secs(2)).expect("应收到全部 3 条响应");
            let parsed: Value = serde_json::from_str(&line).unwrap();
            ids.push(parsed["id"].as_u64().unwrap());
        }
        ids.sort_unstable();
        assert_eq!(ids, vec![1, 2, 3]);
        assert!(max_in_flight.load(Ordering::SeqCst) <= 2);

        drop(in_tx);
        runner.join().expect("runtime 应干净退出");
    }

    #[test]
    fn is_control_request_handles_escaped_op_and_non_u64_wait_ms() {
        // 含 Unicode 转义的 bash 仍属 ordinary 车道，不得因借用反序列化失败误入 control
        assert!(!is_control_request(r#"{"id":1,"op":"\u0062ash","command":"sleep 5"}"#));
        // 非 job_output 请求若带非 u64 的 wait_ms，不得整体失败误入 control
        assert!(!is_control_request(r#"{"id":2,"op":"bash","wait_ms":"bad"}"#));
        // 合法 control 请求仍命中
        assert!(is_control_request(r#"{"id":3,"op":"\u0070ing"}"#));
        assert!(is_control_request(r#"{"id":4,"op":"job_output"}"#));
        assert!(is_control_request(r#"{"id":5,"op":"job_output","job_id":"job-1","wait_ms":0}"#));
        // 带 job_id 且省略 wait_ms 或 wait_ms > 0 走 ordinary 车道（ADR-0011）
        assert!(!is_control_request(r#"{"id":6,"op":"job_output","job_id":"job-1"}"#));
        assert!(!is_control_request(r#"{"id":7,"op":"job_output","job_id":"job-1","wait_ms":500}"#));
        assert!(!is_control_request(r#"{"id":8,"op":"job_output","job_id":"job-1","wait_ms":"bad"}"#));
    }
}
