# 03: 执行层拆分 runtime 深模块与独立文件/Shell 处理器

**What to build:** 将 `crates/executor/src/main.rs`（1440 行）拆分为泛型 `BufRead`/`Write` 驱动的 `runtime` 深模块与独立的文件/Shell 处理器模块，去除全局静态 `STDIN_CLOSED` 耦合（含 `jobs.rs`），使执行层双车道分发与 `EOF` 优雅关停不死锁可在 `cargo test` 中经内存管道毫秒级直接验证。

**Blocked by:** None (可立即开工)

**Status:** done

## 验收清单

- [x] 抽出 `crates/executor/src/runtime.rs` 深模块，以泛型 `R: BufRead`、`W: Write + Send + 'static` 为公开缝隙封装 `LanePool`（`control` / `ordinary` 双车道，遵循 ADR-0011）、实例级 `Arc<AtomicBool>` 取消令牌与 `writer` 线程生命周期。
- [x] `runtime` 内部固化关停顺序不变量：`reader` EOF 或写失败 → 置位实例取消令牌 → 立即调用后台任务树杀回调 → 消费并关闭双车道（释放全部 `out_tx`） → 回收 `writer` 线程 → 二次兜底调用树杀回调；彻底移除全局静态 `STDIN_CLOSED`，并将实例级取消令牌同步透传到 `shell_ops`（`bash` 轮询）与 `crates/executor/src/jobs.rs`（`wait_for_job_progress`，含 `#[cfg(test)]` 的 `JobRegistry::output()` 默认未取消令牌），保证 EOF 时 `job_output(wait_ms=...)` 立即唤醒不阻塞关停。
- [x] 将文件工具处理器（`read` / `write` / `edit` / `glob` / `grep`）与 Shell/进程处理器（`bash`、Shell 环境与 PATH 补齐、流排空、进程树杀）分别收敛进独立模块（如 `fs_ops.rs` 与 `shell_ops.rs`）；`main.rs` 精简为薄入口并保留必要的 `pub(crate)` 重导出（或同步调整内部导入）以兼容 `jobs.rs`、`command_policy.rs`、`sandbox.rs`、`glob_search.rs`、`grep_search.rs` 及 `main_tests.rs`，保持 ADR-0001 / ADR-0013 / ADR-0014 语义不变且 Windows/Unix 条件编译零 `dead_code` 告警。
- [x] 在 `crates/executor` 新增基于标准库 `mpsc` 内存 `BufRead` 桩（不新增外部 crate）的 `runtime` 单元测试：验证 `EOF` 关停在毫秒级返回不死锁且触发关停回调、慢 `ordinary` 请求不阻塞并发 `control` 请求（无队头阻塞）、以及跨实例取消令牌互不干扰。
- [x] `npm run lint:rs`（`cargo clippy --all-targets -- -D warnings`）、`npm run test:rs` 与全量 `npm run check` 全部通过（含既有 `main_tests.rs`、`jobs_tests.rs` 与 `tests/jobs.test.ts` 关停耗时门禁）。

## Comments

- **runtime 深模块与去除全局 `STDIN_CLOSED`**：新建 `crates/executor/src/runtime.rs`，以泛型 `BufRead`/`Write` 驱动双车道 `LanePool` 与实例级 `Arc<AtomicBool>` 取消令牌并固化关停顺序不变量；`crates/executor/src/jobs.rs` 的 `handle_output` / `wait_for_job_progress` 与 `shell_ops.rs` 的 `run_bash` 均接收实例级取消令牌，彻底移除全局静态 `STDIN_CLOSED`。
- **处理器模块拆分与 `main.rs` 收薄**：新建 `crates/executor/src/fs_ops.rs` 与 `crates/executor/src/shell_ops.rs`，`crates/executor/src/main.rs` 精简至 150 行并保留必要 `pub(crate)` 重导出。
- **纯内存管道单测**：`runtime::tests` 新增 3 条用例（`eof_shutdown_returns_quickly_without_deadlock_and_triggers_callback`、`slow_ordinary_request_does_not_block_control_lane`、`cancel_tokens_are_isolated_across_runtime_instances`），毫秒级全绿。
- **跨平台 lint 与全量验证**：Windows `npm run lint:rs` 与 macOS 目标 `cargo clippy --target aarch64-apple-darwin --all-targets -- -D warnings` 均零告警，`npm run typecheck` 与 `npm run check` 全绿（22 个 vitest 文件 262 条用例 + 167 条 Rust 用例 + `smoke` 全部通过）。
- **8-subagent 复审收口**：修复 `crates/executor/src/runtime.rs` 读循环未检测 `cancel` 导致 `writer` 写失败后不提前退出触发关停的问题；加固 `cancel_tokens_are_isolated_across_runtime_instances` 并新增 `write_failure_stops_reader_loop_and_triggers_shutdown` 回归单测，Windows/macOS clippy 与全量门禁全绿（168 条 Rust 用例）。
