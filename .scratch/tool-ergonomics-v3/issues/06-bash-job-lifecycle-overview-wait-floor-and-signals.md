# 06: `bash`/后台任务续读闭环、任务概览与信号/行数增强

**What to build:** 打通 `bash` 超时转后台到 `job_output` 的精确无重复续读闭环，为 `job_output` 增加省略 `job_id` 时的活跃/近期任务概览、严守 ADR-0011 双车道的运行中默认 5s 等待下限与分页字节进度，并发上限报错自带活跃任务清单，并补齐流式 `total_lines`、Unix 信号 `128+sig (SIGNAME)`、`（无输出）` 标注、`GIT_TERMINAL_PROMPT=0` 与 `head_tail_buffer` 中文省略标记。

**Blocked by:** 01: 协议层 `instructions`、9 工具注解与描述防截断, 02: 报错相对路径统一、全工具路径建议与 4 KB 截断保护

**Status:** ready-for-agent

- [ ] `bash` 超时自动转后台（`promoted_to_job: true`）时在单次 `sink.lock()` 内原子拍取 `is_preview_truncated()`、`render_preview()` 与 `total_bytes()`：预览未截断时 `next_offset = total_bytes()`，已截断时 `next_offset = 0` 并说明；`note` 给出带 `offset=<next_offset>`、`wait_ms`、`wait_for_exit: true` 的下一步调用示例，并明确警告「切勿在任务仍在运行时重复启动同一命令」
- [ ] `job_output` 的 `job_id` 改为可选（同步更新 `job_output` 工具描述，注明默认 5s 等待与省略 `job_id` 可查概览）：省略 `job_id` 时在入口分流至独立概览子函数（不与单任务 `offset`/`wait_ms` 逻辑纠缠）并走 `control` 车道，返回当前运行中与近期已完成任务的精简概览（含 `job_id`、状态、退出码/终止原因、已运行时长、总字节数、严守 `AGENTS.md` 脱敏规则截断的命令摘要，运行中优先排前）；无任务时返回清晰空提示
- [ ] `job_output` 传入 `job_id` 且未显式传 `wait_ms` 时：**协议层**一律显式下发 `wait_ms: 5_000`（不依赖协议层感知任务状态；已退出任务由**执行层**立刻返回，运行中任务温和等待最多 5s；同时**执行层** `is_control_request` 将带 `job_id` 且缺省 `wait_ms` 的 `job_output` 路由到 `ordinary` 车道，严防饿死 ADR-0011 `control` 车道）；显式传 `wait_ms: 0` 仍走 `control` 车道立刻返回（若为空输出则提示可传 `wait_ms` 或 `wait_for_exit: true`）
- [ ] `job_output` 分页尾注与退出头补齐总字节数与剩余进度（如 `已读 <next_offset> / <total_bytes> 字节，剩余约 <remain>`）
- [ ] `job_start` 与 `bash` 转后台触及 32 并发上限时，报错文本直接列出当前运行中的 `job_id`、已运行时长与脱敏命令摘要，便于模型立刻 `job_kill`
- [ ] `OutputSink` 在 `push_chunk` 时流式统计换行数（零额外读盘），截断头同时展示 `total_bytes` 与 `total_lines`
- [ ] 将 `terminated_reason` 调整为 `Option<String>`（或 `Cow<'static, str>`），Unix 平台通过 `#[cfg(unix)] ExitStatusExt::signal()` 透出 `128 + sig (SIGNAME)`；`bash` 与 `job_output` 已退出且输出为空时正文显示 `（无输出）`
- [ ] Shell 环境统一注入 `GIT_TERMINAL_PROMPT=0`（不注入 `CI=1`）；将 `head_tail_buffer` 省略字节标记统一为中文 `... 已省略 N 字节 ...`（与票 02 报错截断标记一致）
- [ ] Rust 单元测试（含 ADR-0011 `is_control_request` 路由、流式 `total_lines` 与 Unix 信号格式）与端到端用例（`tests/bash.test.ts`、`tests/jobs.test.ts`，以及同步为即刻空轮询用例显式补 `wait_ms: 0` 的 `tests/log.test.ts`、`tests/panel.test.ts`）全绿（端到端测 5s 默认等待可用 ~300ms 短任务快测），且 `cargo check --target aarch64-apple-darwin` 无警告

**References (只读参考，严禁修改 `cankaoproject/`):**
- `nexus-mcp/docs/research/mcp-agent-info-ergonomics.md`（§二 P1-1、§四 4.2、§五 #2/#4）
- `cankaoproject/opencode/packages/core/src/shell.ts` 与 `cankaoproject/opencode/packages/core/src/shell/result.ts`（流式零重扫行数统计、Unix `128 + sig (SIGNAME)`、`"(no output)"`）
- `cankaoproject/opencode/packages/core/src/tool/plugin/shell.ts`（转后台防重复启动提示）
- `cankaoproject/codex/codex-rs/core/src/unified_exec/{mod,process_manager}.rs`（`MIN_EMPTY_YIELD_TIME_MS = 5_000` 空轮询下限与防交互环境变量）
- `cankaoproject/codex/codex-rs/core/src/context/world_state/command_sessions.rs`（活跃/近期会话概览字段设计）
