# 架构深化 v2（Architecture Deepening v2）规格

Status: ready-for-agent

## Problem Statement

随着安全门禁、四态隧道、工具体验升级与 macOS 跨平台支持连续落地，维护者与 AI Agent 在修改协议层与执行层热点区域时面临四个集中摩擦点：

1. **协议层入口混载与策略泄漏**：`mcpService` 单文件膨胀至千行以上，把四级入口门禁、配对锁、Host/Origin 校验、错误令牌锁定、会话内存表与 7 天持久化恢复全揉在同一闭包里，并把 `preserveSessions` 策略参数泄漏给面板层——稍有漏传或判断顺序写反，就会把正在进行的云端连接器会话锁死在 404 循环里。
2. **面板层重复编排异构隧道**：命名隧道、临时隧道与 Tailscale Funnel 三套渠道接口互不统一，面板不得不在模式切换、启停、关停、状态聚合、公网地址读取与配置重载 6 处重复写四态分支并托管 Tailscale 探测缓存。
3. **执行层协议运行时与工具处理器耦合**：执行层入口单文件超过 1400 行，把 stdio 双车道调度、优雅关停状态机、Shell 环境构建与 7 个文件/进程处理器全部平铺在一起，且关停路径硬编码绑定全局 `stdin()/stdout()` 与全局静态 `STDIN_CLOSED`，导致关停死锁无法通过单元测试直接暴露（本次曾被 Windows Job Object 掩盖直到 macOS CI 才发现）。
4. **协议层与执行层之间 IPC 接口过浅**：执行器客户端对外仅暴露弱类型 `request<T>(Record<string, unknown>)` 透传接口，9 个工具的 IPC 字段拼装、超时余量计算与 Shell 参数组装全部散落在工具注册层，缺乏编译期契约校验。

## Solution

在不改变任何对外 MCP 协议行为、面板 API 契约、配置文件格式与跨平台红线的前提下，分 4 块垂直切片将上述浅包装与巨型闭包收拢为窄接口、厚实现的深模块（deep modules）：

1. **协议层拆出 `IngressGuard` 与 `SessionRegistry`**：把四级安全门禁管道与会话全生命周期（内存实例 + 7 天持久化索引 + 空闲释放保留索引 + 旧头重 `initialize` + 恢复态 `GET` 回 405）各自收敛为独立深模块，使面板重启/重载默认保留会话索引，消除跨缝隙策略泄漏。
2. **隧道编排收拢进 `TunnelCoordinator`**：在面板与三种隧道渠道之间建立统一 `TunnelAdapter` 缝隙（seam），由 `TunnelCoordinator` 统一承接四态单通道互斥、动态公网域名同步、Tailscale 探测缓存与优雅关停，面板退回薄 HTTP 路由壳。
3. **执行层拆出 `runtime` 与独立处理器模块**：将双车道 `LanePool` 与优雅关停状态机抽成泛型 `BufRead`/`Write` 驱动的深模块 `runtime`，去除全局静态 `STDIN_CLOSED` 依赖，将文件与 Shell 处理器分别收敛到独立模块，使执行层关停与并发行为可直接经内存管道毫秒级验证。
4. **深化 `ExecutorClient` 为强类型客户端接口**：将 9 个工具的 IPC 请求/响应类型、超时预算与 Shell 组装收回 `ExecutorClient`，工具注册层只负责 MCP Schema 声明、服务日志摘要与返回文本排版。

## User Stories

1. 作为维护者，我想让入口门禁的四级顺序铁律与 `invalid_token` 滑动窗锁定收敛在单一 `IngressGuard` 模块内，以便修改某一级门禁或单测门禁顺序时不再牵动 HTTP 路由与会话代码。
2. 作为维护者，我想让会话内存表、7 天持久化落盘、空闲释放、旧头重试 `initialize` 与恢复态 `GET -> 405` 全部收敛在 `SessionRegistry` 模块内，以便面板重启/重载默认不破坏正在进行的云端连接器会话。
3. 作为维护者，我想通过单一 `TunnelCoordinator` 接口编排命名隧道、临时隧道、Tailscale Funnel 与无隧道四态，以便面板路由不再在 6 处重复写渠道分支，且新增或调整渠道时只改对应 adapter。
4. 作为维护者，我想在 `cargo test` 中通过内存管道直接测试执行层的双车道分发与 `EOF` 优雅关停，以便任何关停死锁在本地 Windows 就能毫秒级变红，而不必等到 macOS CI 才暴露。
5. 作为维护者，我想把执行层 1400 行的单体入口按「协议运行时 / 文件工具 / Shell 工具」清晰分层，以便后续排查或修改单个工具时具备高局部性（locality）。
6. 作为维护者，我想让协议层调用执行层时经过强类型的 `ExecutorClient` 接口，以便改动任何 IPC 字段名或返回结构时由 TypeScript 在编译期一次性拦住漏改。

## Implementation Decisions

### 1. 候选 01：`IngressGuard` + `SessionRegistry`（协议层）

- **遵循 ADR-0012**：严格保持既定公网中间件顺序铁律（入口门禁 → 配对锁 → OAuth 端点 → `/health` → 静态图标 → Host/Origin 校验 → 无凭据已知 `sid` `DELETE` 兼容 → 鉴权与 `invalid_token` 独立防爆破锁）。
- **`IngressGuard` 职责与接口**：
  - 内部封装 Google CIDR 匹配、UA 校验、公网 `/health` 探针头校验、配对锁判定、`/mcp` Host/Origin 同源校验、`invalid_token` 按 IP 滑动窗锁定与拦截计数（公网静态图标 404 不计入拦截计数）。
  - 对外暴露分阶段接口（入口门禁、配对锁、`/mcp` Host/Origin 校验、鉴权与防爆破、同步动态公网域名列表、查询拦截计数与 CIDR 后台刷新启停），由 `mcpService` 按 ADR-0012 完整 8 步顺序装配，并在阶段 ③ 与 ④ 之间穿插 `SessionRegistry` 的无凭据已知 `sid` `DELETE` 兼容路径。
  - 依赖通过参数注入（配置引用、时钟函数、`isPairingOpen` / `validateAccessToken` / `wwwAuthenticate` 回调、`GoogleCidrMatcher`），不绑定 `http.Server`。
- **`SessionRegistry` 职责与接口**：
  - 内部封装 `sessions` 内存表、`persistedSessions` 持久化表（7 天 TTL、500 条上限按最近活跃淘汰、60 秒节流刷盘）、空闲扫描（30 分钟只释放内存实例不遗忘持久化索引）、恢复态 `POST` 透明执行、恢复态 `GET` 回 `405`（`Allow: POST, DELETE`）、未知/旧 `sid` 带 `initialize` 忽略旧头签发新会话、以及显式 `DELETE` / `revokeAll` 遗忘。
  - 默认停机接口 `stop()` 在释放内存会话前刷盘保存最新 `persistedSessions` 并保留索引，不再把 `preserveSessions` 策略参数泄漏给面板调用方；显式清空全部会话统一走 `revokeAll()`。
- **`mcpService` 角色**：退回薄 HTTP 装配层，负责 `http.createServer` 生命周期、路由分发到 `IngressGuard` / `OAuthProvider` / `SessionRegistry` / 图标与 `/health`。

### 2. 候选 02：`TunnelCoordinator` + `TunnelAdapter`（协议层）

- **遵循 ADR-0004 与 ADR-0010**：面板继续拥有隧道生命周期与四态单通道互斥语义，切往新渠道前必须先停旧渠道。
- **内部适配器缝隙（`TunnelAdapter`）**：统一命名隧道（`TunnelManager`）、临时隧道（`QuickTunnelManager`）与 Tailscale Funnel（`tailscale`）三种真实变体（满足双适配器以上真缝隙原则）的启停、状态与公网地址获取接口。
- **`TunnelCoordinator` 深模块接口**：由 `index.ts` 构造单一实例并注入 `startPanel`（含 `autoStartIfConfigured()`），对外只暴露 `switchMode`、`start`、`stop`、`reloadConfig`、`status`、`activePublicUrl`、`detectTailscale`、`shutdown(includeTunnel)`，内部集中负责：
  - 单通道互斥切换与配置持久化；
  - 每次渠道变化后自动向 `McpService` 同步动态公网域名（`setDynamicPublicUrls`）；
  - Tailscale 探测缓存（保留 3 秒节流与 `approvalUrl` 防覆盖保护）与四态状态灯聚合（移除 `status.ts` 中的 `tunnelStatus()` 四态分支并导出 `probeMetrics`，保留其余既有探测与运行身份导出）；
  - 面板退出与服务关停时的隧道清理或守护取消（`includeTunnel=false` 时绝不停命名隧道，仅取消其自动重启计划，遵守 ADR-0004 / ADR-0009）。
- **`panel` 角色**：移除所有四态 `if/else` 隧道分支与 `lastTailscale` 闭包状态，路由处理器只做参数校验、调 `TunnelCoordinator` 与写服务日志。

### 3. 候选 03：执行层 `runtime` + 独立处理器模块（Rust 执行层）

- **遵循 ADR-0001、ADR-0011 与 ADR-0013**：执行层仍是唯一接触沙箱磁盘与子进程的层，保持双车道（`control` / `ordinary`）多路复用、按文件写锁、45 秒自动转后台与输出落盘语义不变。
- **`runtime` 深模块**：
  - 以泛型 `R: BufRead` 与 `W: Write + Send + 'static` 为公开缝隙，对外提供单一 `run(reader, writer, dispatcher, on_shutdown)`（或等价紧凑接口），封装 `LanePool`、本地 `Arc<AtomicBool>` 取消令牌与 `writer` 线程生命周期。
  - 关停不变量收敛在 `runtime` 内：`reader` EOF 或写失败 → 置位取消令牌 → 立即触发后台任务树杀回调 → 消费并关闭双车道（释放所有 `out_tx`） → 回收 `writer` 线程 → 二次兜底树杀。
  - 去除全局静态 `STDIN_CLOSED`，改为按 `runtime` 实例透传 `Arc<AtomicBool>` 取消令牌到 `shell_ops` 与 `jobs.rs`（`wait_for_job_progress`），保证单测并发隔离且 EOF 时立即唤醒 `wait_ms` 等待。
- **工具处理器拆分**：
  - 文件操作（`read` / `write` / `edit` / `glob` / `grep`）收敛进独立模块，复用既有 `sandbox`、`edit_match`、`glob_search`、`grep_search`、`file_lock`。
  - Shell 与进程操作（`bash`、Shell 环境/PATH 补齐、流排空、进程树杀）收敛进独立模块，接入 `jobs`、`command_policy`、`output_store`。
  - `main.rs` 精简为薄入口并保留必要的 `pub(crate)` 重导出以兼容既有内部模块与 `main_tests.rs`。

### 4. 候选 04：强类型 `ExecutorClient`（协议层）

- **协议契约收敛**：在 `executor` 模块中定义 9 个工具的强类型请求参数与响应结构体（`read`、`write`、`edit`、`glob`、`grep`、`bash`、`jobStart`、`jobOutput`、`jobKill`），将 IPC `op` 名称映射、默认 `deadlineMs` 超时余量计算（含 `bash`、`job_output` 与 `grep` 300 秒下载预算，并支持可选 `deadlineMs` 覆盖）、Shell 参数封装与执行层 `ok: false` 统一抛 `Error` 收敛进 `ExecutorClient` 方法；`getExecutor()` 单例不缓存 `AppConfig` 快照，每次调用按最新配置动态解析 Shell。
- **保留兼容边界**：IPC 多路复用按 `id` 路由、`closeExecutor()`、`probeExecutorHandshake()` 与测试依赖导出（如 `crashHelperBinaryPath`）保持原语义，`tests/mcp.test.ts` 同步迁移到强类型方法；`tools` 层只保留 MCP 工具描述、Zod 参数校验、服务日志摘要打点与面向模型的文本格式化。

## Testing Decisions

- **好测试标准**：只断言通过公开缝隙可观察的行为与不变量（HTTP 状态码、JSON-RPC 响应、持久化文件结果、进程退出与日志脱敏），不探测私有字段或内部 helper 实现细节；继续遵守 `vitest --pool=vmThreads`（禁用 `.toBeInstanceOf(Error)`）、跨平台清理先 `await exit` 再 `rmSync` 与隔离 `mkdtempSync` 约定。
- **三个公开测试缝隙**：
  1. **缝隙 1 · 既有端到端入口（零行为回退总闸）**：复用 `tests/http.test.ts`、`tests/security-hardening.test.ts`、`tests/panel.test.ts`、`tests/tunnel.test.ts`、`tests/mcp.test.ts`、`tests/jobs.test.ts`、`tests/bash.test.ts`、`tests/log.test.ts`、`tests/observability.test.ts`，验证重构前后全部对外行为等价。
  2. **缝隙 2 · 协议层新深模块公开接口（纯内存单测）**：为 `IngressGuard`、`SessionRegistry` 与 `TunnelCoordinator` 新增纯内存单元测试（注入时钟 / 临时目录 / 内存 stub adapter），毫秒级验证门禁顺序铁律、`invalid_token` 滑动窗、7 天会话恢复 / 405 SSE / 旧头重 `initialize`、四态单通道互斥与动态公网域名同步。
  3. **缝隙 3 · 执行层 `runtime::run` 泛型 I/O 缝隙（纯 Rust 单测）**：在 `crates/executor` 中使用内存管道/游标直接测试双车道无队头阻塞与 `EOF` 优雅关停不死锁（毫秒级退出且触发关停回调），同时保留既有 `main_tests.rs` 与 `jobs_tests.rs` 覆盖全部文件与 Shell 处理器。
- **全量验收门禁**：每张票完成后必须通过 `npm run typecheck` 与 `npm run check`（`build` + `lint:rs` + `test:vitest` + `test:rs` + `smoke`）。

## Out of Scope

- 不修改任何面向用户的 MCP 工具名称、参数 Schema、返回格式或错误文案语义。
- 不修改 `config.json`、`oauth-store.json`、`sessions-store.json` 的磁盘格式与迁移兼容性。
- 不触碰 `crates/tray/`（托盘宿主与热切换逻辑保持不动）或打包/安装脚本（`scripts/package.ts`、`scripts/deploy-local.mjs`、`scripts/release.mjs`）。
- 不新增新的外部依赖，不启用日常 GitHub Actions CI（遵守 ADR-0003 / ADR-0014）。

## Further Notes

- 候选 01–04 拆分后的具体新文件名（如 `src/ingressGuard.ts`、`src/sessionRegistry.ts`、`src/tunnelCoordinator.ts`、`crates/executor/src/runtime.rs`、`fs_ops.rs`、`shell_ops.rs`）沿用仓库现有命名风格即可，暂未在规格中锁死。
- 复盘环境改进已于 `9cddd80` 独立提交，与本规格的 4 张架构深化实现票互不混杂。
