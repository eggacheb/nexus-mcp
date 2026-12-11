# 01: 上游 MCP 配置、协议层聚合与核心透传

**What to build:** 让使用者可以在 `config.json` 中配置一个或多个 HTTP **上游 MCP**（默认 `streamable-http`，支持 `sse` 兜底），通过现有 `/mcp` 与 `--stdio` 入口将内置 9 工具与启用的上游工具统一暴露给云端**连接器**或本地客户端，同时具备协议白名单、命名空间与冲突消解、`allow`/`deny` 双向拦截、共享单连接与三态熔断、部分成功故障隔离、`structuredContent` 兼容双写及全局上游密钥脱敏。

**Blocked by:** None (可立即开工)

**Status:** done

## 参考上下文

- 规格文档：`.scratch/upstream-mcp/spec.md`
- 关联 ADR：`docs/adr/0001-protocol-layer-touches-no-fs.md`、`docs/adr/0017-http-only-upstream-aggregation.md`
- 本地只读参考仓（严格只读、禁止在其中修改或执行构建）：`../cankaoproject/mcphub`、`../cankaoproject/mcpproxy-go`（可按需核对 `mcphub` 与 `mcpproxy-go` 的实际 Streamable HTTP 端点行为与响应结构）

## 验收清单

- [x] `config.json` 支持可选 `upstreams` 映射（`url`、`enabled`、`transport`、`headers`、`timeoutMs` 默认沿用 `config.defaultTimeoutMs`、`prefix` 允许省略/`""`/`<= 24` 字符且非空输入清洗后不得为空、`allow`、`deny`），校验 `upstreamId` 合法性（`^[a-zA-Z0-9_-]{1,32}$`）、协议白名单（仅放行 `https://` 或基于 `new URL(url).hostname` 严格匹配的 `127.0.0.1` / `localhost` / `[::1]`，拒绝内嵌凭据 `username`/`password`）与 `headers` 合法性（头名匹配 HTTP token 正则且小写去重、头值禁 `\r`/`\n`/`\0` 及非打印字符、禁覆盖 `host`/`content-length`/`transfer-encoding`/`connection`/`content-type`/`accept`/`mcp-session-id`/`mcp-protocol-version`/`last-event-id`、单上游 ≤ `32` 头、单头值 ≤ `4096` 字节、总计 ≤ `16 KiB`），非法配置启动即报错；`saveConfig` 整块覆盖/彻底删除已移除的 `upstreams` 或单个上游（不经 `{...raw}` 浅合并复活旧键）
- [x] 模块单向拆分为 `src/proxy.ts`（`src/index.ts` 启动入口在 `applyMacOsSystemProxy()` 之后、首次 `fetch` 之前跨平台无条件复用既有 `mergeNoProxyEnv(process.env)` 同步更新 `NO_PROXY`/`no_proxy`；新增 `isLoopbackUrl()`、基于 Node 内置 `node:http`/`node:https` 的零依赖流式 `createDirectFetch()` 供本机回环上游使用，以及 `createNoRedirectFetch()` 供非回环远程 `https://` 上游使用——严禁新增 `undici` 或 Node 私有 API，`Readable.toWeb(res)` 支持 SSE 流且 `signal` 中止立即 `req.destroy()`，两类上游均固定 `redirect: "error"` / 拒绝 3xx 防止重定向 SSRF 与跨源泄露静态头）、独立纯逻辑可注入时钟 `CircuitBreaker` 与 `UpstreamManager`；`UpstreamManager` 维护跨会话共享单客户端（惰性建连、单飞重连），支持 `streamable-http`（提高重试上限、耗尽销毁重建，且已持有 `sessionId` 收到上游重启 HTTP `404` 时 single-flight 重建并透明重试至多 `1` 次，新 session 仍 `404` 则停试计失败）与 `sse`；三态熔断器连错 `3` 次开路、`30s` 半开（仅单探针 `probeInFlight = true` 通过，其余并发快速失败；试探成功 `1` 次闭合，失败立即回 `open` 并重置 `30s`；重连耗尽或单次超时计 `1` 次失败），暴露 `ready | degraded | open | disconnected`（`degraded` 覆盖 `closed` 且 `consecutiveFailures > 0` 或 `half-open`）与 `lastSyncedAt: number | null`；提供无锁幂等的 `stop()`（带 `3s` 单上游超时并发关闭并清缓存）与 `start(latestConfig)` 基础重启复位原语（跨端点互斥锁编排统一归 `03`）
- [x] `src/server.ts` 显式声明 `capabilities: { tools: { listChanged: true } }`，在 `registerTools()` 注册完内置 9 工具后通过受保护读取器（缺失即报错）捕获并外层包装 `McpServer` 原生 `tools/list` / `tools/call` handler（内置 9 工具原样委托以保留 Zod 校验、`createToolError` 报错收敛与注解，并配 Vitest 契约回归测试），在包装层预留结果转换钩子供 `02` 号票接入；`SessionRegistry` 的 `createSession()` 与 `handleResumedPost()` 均注入共享 `UpstreamManager`；上游工具默认 `<upstreamId>__<toolName>`、支持 `prefix: ""`、非 `[a-zA-Z0-9_-]` 清洗为 `_`、超 48 字符截断并拼接 6 位确定性 SHA-256 hex 短哈希、撞名跳过并记 `warn` 日志
- [x] `allow` / `deny` 锁定为大小写敏感的 `*` 通配语法、按**上游原始工具名**匹配，遵循 `deny` 优先于 `allow`（`allow` 省略或 `[]` 均视为不限制），在 `tools/list` 隐藏与 `tools/call` 入口拦截双向生效，被禁用上游的调用一律拒绝
- [x] `tools/list` 聚合对每个上游施加独立短超时并发拉取与缓存（单上游设 `500` 工具上限，畸形 `inputSchema` 跳过并记 `warn`），遵循部分成功语义：单上游离线、超时或熔断时仅跳过降级，绝不阻断内置 9 工具或其他健康上游；冷启动跳过 `tools/list` 直接 `tools/call` 且缓存未命中时，优先按 `prefix` 定向 single-flight 刷新对应单上游（仅在存在 `prefix: ""` 无法定位时回退并发全量）；收到上游主动推送的 `notifications/tools/list_changed` 时刷新对应目录缓存并向所有活跃内存下游**会话**扇出 `notifications/tools/list_changed`（跳过 `session.closed` 并以 `try/catch` 隔离单会话异常；持久化恢复会话在 `GET /mcp` 返回 `405` 属预期边界）
- [x] `tools/call` 路由至上游原始 `toolName`，原样透传 `inputSchema` / `annotations` / `isError`，级联透传 `AbortSignal`，仅携带上游自身静态 `headers`（严禁透传下游 OAuth Token），传输层网络/超时异常转为带上游名称的 `isError: true` 可读错误；当上游返回 `structuredContent` 且原始 `content`（图片转换前）无文本块时自动双写序列化 JSON 至 `TextContent`
- [x] `--stdio` 模式与 HTTP 模式共用同一套聚合逻辑并在退出时以 `Promise.allSettled` + `Promise.race` 限超时（如 `2s`，定时器须在 `finally` 中 `clearTimeout` + `.unref()`）关闭上游客户端防阻塞 `process.exit(0)`；`log.ts` 的 `getSecrets` 通过闭包动态读取 `config`（兼容 `replaceConfigInPlace`）并与调用方 `extraSecret` 合并按长度降序脱敏，提取 `Bearer <token>` 裸令牌并跳过 `Accept`/`Content-Type`/`User-Agent` 等非凭证头与 `< 6` 字符短值；上游 URL 写日志前剥离查询串与 URL 凭据，且上游日志与异常堆栈/报错绝不输出 `"Authorization"` 字样（不区分大小写），确保服务日志、错误文本与 `/api/logs` 零密钥泄露
- [x] 补齐 `CircuitBreaker` 可注入时钟单测与端到端 `vitest` 验收（真实 `@modelcontextprotocol/sdk` 本地桩上游覆盖 Streamable HTTP、SSE、30x 重定向拒绝与 `404` 会话重建，及真实 HTTP / stdio MCP 客户端；遵循 `AGENTS.md` 契约：改完 `src/` 先构建再跑 `vitest --pool=vmThreads`、断言异常不用 `.toBeInstanceOf(Error)`、全程 `NEXUS_MCP_CONFIG` 隔离并覆盖内置 9 工具回归），确保 `npm run check` 全绿

## Comments

- **实现与测试映射**：
  - 验收项 1：`src/config.ts` 实现 `upstreams` 校验与 `saveConfig` 整块覆盖删键；由 `tests/upstream-config-proxy.test.ts` 覆盖合法加载、非法 ID/协议/内嵌凭据/保留头/配额（32 头 / 4096 字节 / 16 KiB）/prefix 拒绝及持久化删键。
  - 验收项 2：`src/proxy.ts`、`src/circuitBreaker.ts`、`src/upstreamManager.ts`、`src/index.ts` 实现 `isLoopbackUrl`、`createDirectFetch`、`createNoRedirectFetch`、三态熔断、`withSessionRetry` + `resetClientOn404` 单飞 404 重建、`retireEntries` 与 `start()`/`stop()` 原语；由 `tests/circuit-breaker.test.ts`、`tests/upstream-config-proxy.test.ts` 与 `tests/upstream.test.ts` 覆盖。
  - 验收项 3–6：`src/server.ts`、`src/sessionRegistry.ts`、`src/mcpService.ts`、`src/upstreamManager.ts` 完成 `capabilities.tools.listChanged`、原生 handler 包装（含结果转换钩子预留）、命名清洗/48 字符截断哈希/撞名跳过、`allow`/`deny` 双向拦截、部分成功、冷启动定向刷新、`list_changed` 扇出与 `structuredContent` 双写；由 `tests/upstream.test.ts` 端到端覆盖。
  - 验收项 7–8：`src/index.ts`（`--stdio` 2s 限时退出清理）与 `src/log.ts`（动态 `getSecrets`、长度降序脱敏、URL 查询串剥离与零 `"Authorization"` 输出）；全量 `npm run check`（26 个 TS 测试文件 312 用例 + Rust 全量 + smoke）全绿通过。
- **双轴审查与聚焦复核结论**：
  - 初审（Standards + Spec 双只读子代理）指出 3 项 Mandatory（`start()` 复用前未退役旧条目、并发 404 `resetClient()` 竞态、重连耗尽未计熔断失败）及若干边界测试与文案建议，已全部修复。
  - 聚焦复核（Focused Standards + Spec 双只读子代理）均返回 **No mandatory findings**，Ticket 01 收敛完成。
