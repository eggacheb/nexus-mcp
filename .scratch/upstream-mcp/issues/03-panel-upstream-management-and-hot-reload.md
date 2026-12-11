# 03: 面板上游 MCP 管理表单、状态展示与增量热加载

**What to build:** 让使用者可以直接在本地浏览器**面板**中查看所有**上游 MCP** 的健康状态与暴露工具数，免重启完成增、删、改、启停、手动刷新工具目录与调整上游图片内存上限，并在保存后通过增量 Diff 热加载平滑生效（不断**隧道**与活跃**会话**）且向活跃会话推送 `notifications/tools/list_changed`。

**Blocked by:** `01-upstream-config-manager-and-tool-proxy`, `02-upstream-image-memory-media-link`

**Status:** done

## 参考上下文

- 规格文档：`.scratch/upstream-mcp/spec.md`
- 关联 ADR：`docs/adr/0017-http-only-upstream-aggregation.md`
- 既有实现参考：`src/panel.ts`、`src/panelPage.ts`、`tests/panel.test.ts`

## 验收清单

- [x] 拆出独立 `src/panelUpstreams.ts` 与 `McpService` 受控 `upstreams` 子门面；面板状态与上游管理 API（遵循 `127.0.0.1` + `Cache-Control: no-store`）返回每条**上游 MCP** 的配置摘要（`url` 剥离或掩码查询串参数值）、启用态、连接健康态（复用 `01` 暴露的 `ready` / `degraded` / `open` / `disconnected` 枚举与 `lastSyncedAt: number | null`）、已暴露工具数（过滤后数量；禁用/停服/未拉取固定为 `0`）、最近错误摘要以及 `upstreamMedia` 当前配置；所有 `headers` 密钥值一律掩码不回显明文（仅返回键名与已设置标记）
- [x] 支持经面板 `POST` + `Content-Type: application/json` 写端点（按单条上游增量提交以适配 `blockUnsafeWrite` 与 `MAX_BODY_BYTES = 64 * 1024`，避免无请求体的 `DELETE`，并统一经 `McpService.upstreams` 操作）增、删、改、启停**上游 MCP**（`headers` 契约：新建态空值拒收；编辑态省略/留空保持原值、输入新值覆盖、显式 `null` 删除该键；同步复用 `01` 的 `headers` 合法性、保留头黑名单与配额校验；`url` 编辑态契约：前端仅在显式修改 `url` 时提交，省略即保留原 `url`，后端对提交值等于当前脱敏展示值时按未修改处理或拒绝覆盖）、热修改 `upstreamMedia` 内存上限（`1..40 MiB` / `1..512 MiB` 且 `maxTotalMb >= maxImageMb`）及触发「手动刷新上游目录」；明确停服态（`service.isRunning() === false`）契约：增删改允许锁内校验落盘并更新内存配置与脱敏集（跳过 `UpstreamManager.reconcile()` 与 `list_changed` 扇出，不建连），手动刷新（或对 `enabled: false` 上游刷新）返回 `409 Conflict`
- [x] 引入覆盖「`service.start()` / `service.stop()` / 磁盘读写 → 内存配置与脱敏集 → `UpstreamManager.reconcile()` → `list_changed` 扇出」全链路的进程内统一配置互斥锁（串行化 `/api/settings`、`/api/root`、上游端点、`POST /api/service { action: "reload" }` 与启停）及单调递增 `generation` 版本号（`stop()` 与每次 reload 均递增）防并发重入与旧回调污染；保存前执行全量校验（协议白名单、禁内嵌凭据、ID 规则、`headers`、`prefix`、内存上限），不合法则原子拒绝且不影响当前运行态；校验通过后原子写回 `config.json` 并经统一 `reloadRuntimeConfig()` 管线更新内存共享配置与 `log.ts` 脱敏集合（确保所有日志与报错不输出 `"Authorization"` 字样）
- [x] 运行态下经统一 `reloadRuntimeConfig()` 管线触发 `UpstreamManager` 增量 Diff 配置热加载：显式区分「销毁重建客户端」（`url` / `transport` / `headers` / `enabled`）与「原地更新不断连」（`prefix` / `allow` / `deny` 重建路由过滤缓存并推 `list_changed`；`timeoutMs` 仅影响后续调用不推 `list_changed`）；切换时先原子替换路由表与客户端引用、标记旧实例 `retired`（回调不污染新缓存/新熔断器）再带 `3s` 超时上限宽限关闭旧客户端；未变更上游、公网**隧道**与活跃下游**会话**均保持不断；热调整 `upstreamMedia` 上限时立即应用新预算；既有 `POST /api/service { action: "reload" }` 同步复用同一管线（沿用 `01` 短超时部分成功语义即时返回，后台建连就绪且 `generation` 仍匹配时写入缓存并补发 `notifications/tools/list_changed`）；变更完成后复用 `01` 号票通道向所有活跃内存下游会话扇出 `notifications/tools/list_changed`（持久化恢复会话与不监听 SSE 的云端**连接器**仍需手动刷新）
- [x] 更新 `panelPage.ts` 前端页面提供清晰的「上游 MCP」管理卡片（列表、状态徽标、增删改表单、密文占位提示、刷新按钮、内存上限设置与聚合工具概览），渲染远端上游名称与错误摘要强制使用 `textContent` / HTML 转义防 XSS，并保持内置 9 工具继续由 `TOOL_SUMMARY` 渲染以确保 `tests/panel.test.ts` 契约全绿
- [x] 补齐面板 API、密文与查询串不回显、并发 reload 锁、增量热加载不断会话、`list_changed` 通知与 `/api/logs` 脱敏的端到端 `vitest` 验收（遵循 `AGENTS.md` 先构建再 `vitest --pool=vmThreads`、禁 `.toBeInstanceOf(Error)` 与 `NEXUS_MCP_CONFIG` 隔离），并确保 `npm run check` 全绿

## Comments

- 新增 `src/panelUpstreams.ts` 与 `tests/panel-upstreams.test.ts`，更新 `src/upstreamManager.ts`、`src/mcpService.ts`、`src/panel.ts`、`src/panelPage.ts`。
- 首轮双轴审查发现 1 项 Major（`extractErrorMessage` 与 `listUpstreamsSnapshot` 补齐 `redactText` 脱敏）及 4 项 Minor（禁用上游不误推 `list_changed`、慢握手后台 `refreshEntry` 超时与成功门控、停服态 `{ stopped: true }`、面板 `hdrPatch` 大小写墓碑清理与服务按钮联动 `loadUpstreams()`），均已修复并补充 `blockUnsafeWrite`（403/415）与 `lastError` 脱敏回归测试。
- 聚焦双轴复审（Standards + Spec）均返回 `No mandatory findings`，`npm run check` 全绿（29 组 TS 测试共 323 个用例 + Rust 全量测试 + smoke 通过）。
