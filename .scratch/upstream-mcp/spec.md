# HTTP 上游 MCP 聚合代理 规格

Status: ready-for-agent

## Problem Statement

当前 `nexus-mcp` 仅暴露 9 个面向单个**沙箱根**的内置工具。当用户希望让云端 AI（如 Gemini 网页版、ChatGPT **连接器**）通过已配置好的**隧道**、**入口门禁**、**配对锁**、**会话**持久化与**临时媒体链**安全使用其他 MCP 服务（如 MarkItDown、Playwright、Context7、GitHub 等）时，无法在不放弃这套公网门面能力的前提下把外部 MCP 接入同一条连接器；若将第三方 `stdio` 进程管理、上游 OAuth 2.1 与复杂工具检索全部塞入 `nexus-mcp`，又会破坏 `ADR-0001`（**协议层**不碰本地进程）并把极简沙箱服务拖成重型代理。

## Solution

采用 **ADR-0017（仅聚合 HTTP 上游 MCP，不托管本地 stdio 子进程）** 的轻量路线：

- **协议层**新增轻量 HTTP **上游 MCP** 聚合能力，支持在 `config.json` 与本地**面板**中配置 0 到多个经 HTTP（默认 `streamable-http`，兼容旧版 `sse`）接入的**上游 MCP**（既可直连单个远程/本机 HTTP MCP，也可接入本机运行的外部聚合器，如零数据库文件模式的 `mcphub` 或 `mcpproxy-go`）。
- 完整保留 `nexus-mcp` 现有的**入口门禁**、**配对锁**、7 天**会话**持久化、**热切换**与内置 9 工具，同时在存在活跃公网**隧道**时自动将**上游 MCP** 返回的 `ImageContent` 转为内存型**临时媒体链**（规避 Gemini 网页版静默丢弃 `ImageContent`）。
- 配套提供外部聚合器可选快速部署指南（主推零数据库文件模式的 `mcphub` 分组方案，进阶附 `/mcp/$smart`，次选 `mcpproxy-go`），并同步更新 `README.md` 与相关用户指南。

## User Stories

1. 作为使用者，我想在 `config.json` 中配置一个或多个 HTTP **上游 MCP**（含 URL、静态 `headers`、传输类型、超时、前缀与 `allow`/`deny` 过滤），以便通过现有单个云端**连接器**同时使用内置 9 工具与外部 MCP 工具。
2. 作为使用者，我想直连单个 MCP 时通过可读的 `<upstreamId>__<toolName>` 命名空间让模型一眼区分工具归属，而在接入 `mcphub` 这类已自带子服务前缀的外部聚合器时支持设置 `prefix: ""` 避免双重前缀。
3. 作为使用者，我想让内置 9 个工具始终保持原名且优先级最高，且在**上游 MCP** 离线、超时、返回非法字符/超长工具名或断流假活时仅隔离故障上游，绝不阻断内置工具或其他健康上游。
4. 作为使用者，我想在 Gemini 网页版中也能看清 Playwright 等**上游 MCP** 返回的截图，以便在活跃公网**隧道**下由**协议层**自动将 `ImageContent` 转为一次性内存型**临时媒体链**，并能在**面板**自定义单张与总内存上限。
5. 作为使用者，我想在 Gemini 网页版中正常读取返回 `structuredContent` 的**上游 MCP** 结果，以便当上游返回 `structuredContent` 但缺少文本块时由**协议层**自动双写进 `TextContent`。
6. 作为使用者，我想在本地**面板**中查看每个**上游 MCP** 的连接状态与暴露工具数，并直接增删改配置、启停与配置热加载（不断**隧道**与活跃**会话**），同时保证上游 `headers` 密钥在**面板**中只写不回显且在**服务日志**中全程脱敏。
7. 作为本地调试者，我想在 `nexus-mcp --stdio` 模式下同样聚合已启用的**上游 MCP**，以便与 HTTP 模式行为一致并便于端到端测试。
8. 作为新用户，我想在 `README.md` 与 `docs/guides/` 中直接找到配置 HTTP **上游 MCP** 与快速部署外部聚合器（主推 `mcphub` 零数据库分组方案，次选 `mcpproxy-go`）的清晰文档，以便按需快速上手。

## Implementation Decisions

### 1. 配置模型与校验（对齐 `ADR-0017`）
- `AppConfig` 新增可选字段：
  - `upstreams?: Record<string, UpstreamConfig>`：键为可读的 `upstreamId`（推荐直接命名为具体 MCP 名称，如 `markitdown`、`github`、`mcphub`；须满足 `^[a-zA-Z0-9_-]{1,32}$`）。
  - 单条 `UpstreamConfig`：`url`（必填）、`enabled`（默认 `true`）、`transport`（`"streamable-http"` | `"sse"`，默认 `"streamable-http"`）、`headers`（`Record<string, string>`，仅静态头）、`timeoutMs`（单次调用超时，省略时默认沿用 `config.defaultTimeoutMs`）、`prefix`（可选字符串；省略时默认使用 `upstreamId`，显式 `""` 表示免前缀）、`allow`（可选通配白名单数组）、`deny`（可选通配黑名单数组）。
  - `upstreamMedia?: { maxImageMb?: number; maxTotalMb?: number }`：内存型**临时媒体链**上限配置，默认 `{ maxImageMb: 20, maxTotalMb: 128 }`；校验范围 `maxImageMb` 为 `1..40`、`maxTotalMb` 为 `1..512` 且 `maxTotalMb >= maxImageMb`。
- **协议与安全校验**：
  - `url` 仅允许 `https://` 或基于 `new URL(url).hostname` 严格匹配的本机回环 `http://127.0.0.1` / `http://localhost` / `http://[::1]`（防止 `http://localhost.evil.com` 等域名伪造），拒绝非回环明文 `http://`、其他协议（`file:`、`javascript:` 等）以及内嵌凭据（`parsed.username !== ""` 或 `parsed.password !== ""`），形状错误启动即报错或在面板保存时原子拒绝；运行时上游自定义 `fetch` 固定禁用 HTTP 30x 自动重定向（`redirect: "error"` 或对 3xx 直接拒绝，防止重定向绕过白名单及跨源泄露自定义静态头）。
  - `headers` 校验：头名须匹配 HTTP token 字符集 `/^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/` 且按小写去重（大小写冲突键原子拒绝）；头值禁止 `\r`、`\n`、`\0` 及非打印字符（`^[\t\x20-\x7E]*$`）；禁止覆盖协议保留头（`host`、`content-length`、`transfer-encoding`、`connection`、`content-type`、`accept`、`mcp-session-id`、`mcp-protocol-version`、`last-event-id`）；单上游最多 `32` 个头、单头名 ≤ `256` 字节、单头值 ≤ `4096` 字节、头总计 ≤ `16 KiB`。
  - `prefix` 允许省略、显式 `""` 或 `<= 24` 字符；非空时先清洗非 `[a-zA-Z0-9_-]`，若非空输入清洗后为空则校验拒绝。
  - 严禁将下游 OAuth Access Token 透传给**上游 MCP**；上游仅携带自身配置的静态 `headers`。
  - `saveConfig` 保留未知键并整块覆盖 `upstreams` / `upstreamMedia`（当两字段或其中单个上游被移除时须从磁盘彻底删除，绝不经 `{...raw}` 浅合并复活旧键）。

### 2. 工具命名空间、冲突消解与过滤
- **内置工具优先**：内置 9 个工具保持原名与原行为不变，任何**上游 MCP** 工具不得覆盖内置工具。
- **命名清洗与截断**：
  - 拼接规则：当 `prefix !== ""` 时拼为 `${prefix}__${toolName}`，否则取 `toolName`。
  - 字符清洗：将非 `[a-zA-Z0-9_-]` 字符替换为 `_`（对齐 Gemini / ChatGPT / Claude 最大公约数，避免 `.`、`:`、`/`）。
  - 长度上限：暴露名上限 **48 字符**（为云端**连接器**自身前缀留足 ≤64 字符余量）；超长时截断前缀并拼接 `_` + 基于完整原名（`${upstreamId}:${originalToolName}`）计算的 **6 位确定性 SHA-256 hex 短哈希**。
  - 撞名处理：维护内存双向路由映射 `exposedName <-> (upstreamId, originalToolName)`；若清洗/截断后与内置工具或先加载的上游工具撞名，跳过冲突项并记 `warn` 日志，绝不静默覆盖。
- **工具过滤**：锁定为**大小写敏感的 `*` 通配语法**，按**上游原始工具名**匹配；`deny` 优先于 `allow`（`allow` 省略或空数组 `[]` 均视为不限制，非空时仅放行命中项）；过滤在 `tools/list` 隐藏与 `tools/call` 入口拦截**双向生效**（同时屏蔽被禁用上游的全部调用）。

### 3. 上游连接池、容错隔离与 SDK 原生协议透传
- **职责拆分与共享单连接**：
  - 模块单向依赖拆分：`src/proxy.ts` 收口 `mergeNoProxyEnv()`、`isLoopbackUrl()` 与零依赖流式 `createDirectFetch()`；独立纯逻辑 `CircuitBreaker` 模块（可注入时钟，无 I/O）；`UpstreamManager` 仅负责多上游编排、共享单客户端（按需惰性建连 + 单飞重连）与生命周期管理。
  - 使用 `@modelcontextprotocol/sdk` `Client` + `StreamableHTTPClientTransport`（显式提高 `maxRetries` 并设置退避，重连耗尽时销毁重建以规避 `typescript-sdk#2098` 代理空闲断流假活；已持有 `sessionId` 收到上游重启引发的 HTTP `404` 时，触发 single-flight 销毁旧客户端、重新 `initialize` 并自动透明重试至多 `1` 次，新 session 仍 `404` 则停试并计熔断失败）；`transport === "sse"` 时走 `SSEClientTransport`。
  - 为每上游维护独立三态熔断器（默认连续失败 `3` 次进入 `open`，冷却 `30s` 进入 `half-open`；`half-open` 仅允许首个请求原子获取 `probeInFlight = true` 试探，其余并发快速失败；试探成功 `1` 次恢复 `closed`，试探失败立即回 `open` 并重置 `30s` 冷却；传输层重连耗尽或单次操作超时失败计为 `1` 次失败）。对外暴露健康态枚举 `ready | degraded | open | disconnected`（`degraded` 覆盖 `closed` 且 `consecutiveFailures > 0` 或 `half-open` 试探中）及 `lastSyncedAt: number | null`（区分「待机未拉取」与「异常断连」）。
  - **同进程停服与重启生命周期**：`UpstreamManager` 提供无锁幂等的 `stop()` / `start(latestConfig)` 基础原语（并发锁由控制面统一持有）——`stop()` 标记停服、中止未决 single-flight、带单上游超时（如 `3s`）并发执行 `terminateSession()` + `client.close()` 并清空实例与缓存；同进程再次 `start(latestConfig)` 时清除停服标记、重置所有上游熔断态与工具缓存，以最新内存配置重新允许惰性建连。
- **部分成功（Partial Success）、冷启动兜底与目录缓存**：
  - `tools/list` 聚合时对每个启用的上游施加独立短超时（如 3–5 秒）并发拉取与缓存；单上游离线、超时或熔断时仅跳过并记录降级状态，**绝不阻塞内置 9 工具或其他健康上游**；单上游工具数量设保护上限（`500`），畸形 `inputSchema` 跳过并记 `warn`。
  - **冷启动直接 `tools/call`**：若持久化恢复会话或客户端未先发 `tools/list` 而直接调用上游工具且缓存为空/未命中，优先按工具名 `prefix` 定向 single-flight 刷新对应单个上游（仅在存在 `prefix: ""` 上游且无法定位时回退并发全量刷新，并各自受自身超时与熔断器约束），仍未命中则返回工具不存在错误。
  - 上游主动发来 `notifications/tools/list_changed` 或配置热加载完成后，刷新对应目录缓存并向所有活跃内存下游**会话**扇出 `notifications/tools/list_changed`（单会话失败隔离；持久化恢复会话与不监听 SSE 的云端**连接器**仍需手动刷新）。
- **SDK 原生 `Server` 透传（SDK v1.x 兼容）**：
  - 因 SDK v1.x 高层 `McpServer.registerTool()` 不接受原始 JSON Schema，协议层在 `src/server.ts` 显式声明 `capabilities: { tools: { listChanged: true } }`，并在 `registerTools()` 注册完内置 9 工具后通过受保护读取器（缺失即报错）捕获并外层包装 `McpServer` 原生 `tools/list` / `tools/call` handler（内置 9 工具原样委托给原 handler，完整保留 Zod 校验、`createToolError` 报错收敛钩子与注解，并配 Vitest 契约回归测试），未命中内置工具时再路由至 `UpstreamManager`；包装层预留结果转换钩子供 `02` 号票感知活跃公网隧道与 `--stdio`；同时 `SessionRegistry` 的 `createSession` 与 `handleResumedPost` 均注入共享 `UpstreamManager`：
    - `tools/list` 原样透传上游 `inputSchema`、`description`、`annotations`（并确保无参对象具备合法 `type: "object"`）。
    - `tools/call` 将调用路由到对应上游原始 `toolName`，透传 `extra.signal` 实现级联取消，原样保留上游 `CallToolResult`（含 `isError: true`），捕获传输层网络/超时异常转为带上游名称的 `isError: true` 可读错误而非裸 `-32603`。
    - **本机回环绕过环境代理与全上游禁 30x（SEA 零依赖）**：在 `src/index.ts` 启动入口（`applyMacOsSystemProxy()` 之后、首次 `fetch` 之前）跨平台无条件复用 `src/proxy.ts` 既有的 `mergeNoProxyEnv(process.env)`（同步更新 `NO_PROXY` 与小写 `no_proxy`）；所有上游均不裸用默认 `fetch`——对本机回环上游传入在 `src/proxy.ts` 基于 Node 内置 `node:http`/`node:https` 实现的零依赖流式 `createDirectFetch()`（严禁新增 `undici` 依赖或 Node 私有 API；通过 `Readable.toWeb(res)` 构造标准 `Response` 以支持 SSE 流，并在 `init?.signal` 中止时立即 `req.destroy()`，同时固定拒绝 3xx），对非回环远程 `https://` 上游统一传入 `createNoRedirectFetch()`（基于全局 `fetch` 强制 `redirect: "error"` / 拒绝 3xx），确保两类上游 100% 禁用 HTTP 30x 自动重定向。
    - **`structuredContent` 双写兜底**：若上游结果含 `structuredContent` 且原始 `content`（转换图片前）无任何文本块，自动将 `JSON.stringify(structuredContent)` 作为 `TextContent` 补入 `content`（兼容 Gemini 网页版）。
    - 首期仅聚合 Tools，不代理 Resources / Prompts。
  - `--stdio` 模式与 HTTP 模式共用同一套 `createServer` + `UpstreamManager` 生命周期（退出关闭上游客户端时以 `Promise.allSettled` + `Promise.race` 限超时如 `2s`，定时器须在 `finally` 中 `clearTimeout` 并调用 `.unref()`，防止挂死 SSE 或定时器滞留事件循环）。

### 4. 上游 `ImageContent` 自动转内存型临时媒体链
- 扩展 `MediaLinkStore` 支持两种条目形态：现有磁盘型（`kind: "file"`，供内置 `read` 经执行层按需读取）与新增内存型（`kind: "buffer"`，存 `Buffer` + `mimeType` + `bytes`），并**隔离两类条目的数量配额**（防止上游图片驱逐内置 `read` 媒体链）。
- 内存型条目复用同一套 256-bit 随机一次性令牌、180 秒 TTL、消费即焚、`/media/<token>` 入口门禁（带 `X-Content-Type-Options: nosniff`，响应 `Content-Type` 严格取自魔数嗅探出的规范 MIME）与 `/media/***` 日志脱敏；在 `stop()` 与 `revokeAllAuth()` 时统一清空。
- 内存预算按 `config.upstreamMedia`（默认单张 20 MiB、总预算 128 MiB）严格执行：
  - 总内存预算超限时先清过期项、再按最旧淘汰（仅淘汰 `kind: "buffer"`）；面板热调小上限时立即触发淘汰。
  - 仅在存在活跃公网**隧道**（即 `issueMediaLink` 可签发公网地址）时拦截上游返回的 `ImageContent`：先对声明 `mimeType` 小写归一化并剥离 `;` 后参数，非光栅白名单（如 `image/svg+xml`）直接原样透传不建链；对光栅候选执行两阶段 Base64 预检——先校验原始字符串硬长度上限防清洗期 OOM，再仅剥离 ASCII 空白并校验严格匹配 `/^[A-Za-z0-9+/]*={0,2}$/` 且长度为 4 的倍数（明确拒绝 `data:...;base64,` 前缀），精确估算字节数后解码并二次校验 `buf.byteLength <= maxBytes`，最后严格校验 PNG / JPEG / WebP / GIF 魔数：
    - 合法光栅图片且 ≤ 单张上限：写入内存型**临时媒体链**，将该 `ImageContent` 块替换为含魔数嗅探规范 MIME、字节数、一次性下载 URL、180 秒有效期与「查看后删除临时副本」指引的 `TextContent`（多图逐张转换，单张超限或超总预算仅降级该张，不回滚已生成链接）。
    - 光栅图片超过单张上限、Base64 格式非法或魔数校验失败：不中断本次工具调用，将该块替换为可读降级说明 `TextContent`。
  - 无活跃公网**隧道**或 `--stdio` 模式下：原样透传 `ImageContent` 不做转换。

### 5. 控制面热加载与全局密钥脱敏
- **全局日志脱敏**：扩展 `log.ts` 的密钥获取回调（新增 `getSecrets?: () => string[]` 并通过闭包动态读取 `config` 以兼容 `replaceConfigInPlace`，与调用方传入的 `extraSecret` 合并去重、按长度降序替换），除 `config.token` 外动态纳入所有已配置**上游 MCP** 的 `headers` 敏感值（自动提取 `Bearer <token>` 裸令牌，跳过 `Accept`、`Content-Type`、`User-Agent` 等非凭证头及 `< 6` 字符短值避免误伤时间戳/状态码）；上游 URL 写日志前剥离查询串与 URL 凭据，且上游日志与异常堆栈/错误信息绝不输出 `"Authorization"` 字样（不区分大小写，对齐 `tests/http.test.ts` 契约），确保服务日志、错误文本与 `/api/logs` 绝不泄露上游密钥。
- **面板管理与增量热加载**：
  - 面板拆出 `src/panelUpstreams.ts` 与 `McpService` 的受控 `upstreams` 子门面，遵循既有 `127.0.0.1` + `no-store` + `POST` + `Content-Type: application/json` 约定（写端点按单条上游增量提交以适配 `MAX_BODY_BYTES = 64 * 1024`），并引入覆盖「`service.start()` / `service.stop()` / 磁盘读写 → 内存配置与脱敏集 → `UpstreamManager.reconcile()` → `list_changed` 扇出」全链路的进程内统一配置互斥锁（`POST /api/settings`、`/api/root`、上游端点、`POST /api/service { action: "reload" }` 与启停共用）及单调递增 `generation` 版本号（`stop()` 与每次 reload 均递增）防重入乱序与旧回调污染：
    - 展示每条**上游 MCP** 的启用状态、连接状态（`ready`/`degraded`/`open`/`disconnected`）、`lastSyncedAt`、已暴露工具数（过滤后数量；禁用/停服/未拉取为 `0`）、最近错误摘要，以及 `upstreamMedia` 单张/总内存上限配置；返回给前端的 `url` 剥离或掩码查询串参数值，前端渲染上游名称与错误摘要强制使用 `textContent` / HTML 转义防 XSS。
    - 支持增、删、改、启停单个**上游 MCP** 与「立即刷新工具目录」动作；返回给前端的配置中，`headers` 值一律掩码（仅返回键名与是否已设置标记，新建态空值拒收、编辑态省略/留空保持原值、输入新值覆盖、显式 `null` 删除该键，绝不回显明文）；`url` 对齐编辑态防误写契约——前端仅在用户显式修改 `url` 时提交 `url` 字段（省略即保留原 `url`），后端对提交值等于当前脱敏展示值时按未修改处理或拒绝覆盖，避免掩码回传破坏查询串；当 `service.isRunning() === false` 时允许校验落盘并更新内存配置与脱敏集（跳过 `UpstreamManager.reconcile()` 与 `list_changed` 扇出，不建连），手动刷新（或对 `enabled: false` 上游刷新）返回 `409 Conflict`。
    - 保存时先全量校验再原子写盘，运行态下经统一 `reloadRuntimeConfig()` 管线由 `UpstreamManager` 执行**增量 Diff 热加载**：变更 `url`/`transport`/`headers`/`enabled` 须销毁并重建客户端，变更 `prefix`/`allow`/`deny` 仅原地重建路由与过滤缓存并推 `list_changed`，变更 `timeoutMs` 仅影响后续调用且不推 `list_changed`；切换时先原子替换路由表与客户端引用、标记旧实例 `retired`（回调不写新缓存/新熔断器）再带 `3s` 超时上限宽限关闭旧客户端；未变更上游、**隧道**与活跃**会话**全部保持不断；短超时返回后仍在后台完成建连且 `generation` 仍匹配的上游写入缓存并补发 `notifications/tools/list_changed`。
    - 面板「可用工具」区域同步区分内置 9 工具与当前已聚合的上游工具（或展示汇总），保持 `panelPage.ts` 通过 `TOOL_SUMMARY` 渲染内置 9 工具以维持 `tests/panel.test.ts` 既有契约。

### 6. 文档与外部聚合器快速部署指南
- 新增 `docs/guides/upstream-mcp.md`（或同级指南）：
  - 说明 `nexus-mcp` 直接配置远程/本机 HTTP **上游 MCP** 的字段、`prefix` / `prefix: ""` 命名规则、`allow`/`deny` 过滤与内存型**临时媒体链**上限配置。
  - 提供外部聚合器可选快速部署指南：**主推 `samanhappy/mcphub` 零数据库文件模式**（`npm i -g @samanhappy/mcphub && mcphub`，需 Node ≥ 22；注明 Windows 遇 `better-sqlite3`/`bcrypt` 原生依赖编译失败时改用官方单行 `docker run`；注明首次登录 `admin` 密码为启动日志随机值而非 `admin123`；在 `mcphub` 中文 Web 界面贴标准 `mcpServers` JSON、建 Group 控单组 10–15 个工具；注明关闭 MCP 鉴权须在 Keys 页关闭 **Enable Bearer Authentication** 而非仅影响 Web 界面的 **Skip Authentication**；填 `http://localhost:3000/mcp/<group>` 并设 `prefix: ""`，提醒默认单连字符 `-` 分隔符及单服路由设 `prefix: ""` 时撞名内置 9 工具会被屏蔽）；**进阶选配**附 PostgreSQL + `pgvector` + Embedding API Key 开启 `/mcp/$smart` 说明；**次选**附 `smart-mcp-proxy/mcpproxy-go`（零数据库单二进制 + 本地 BM25 固定元工具 `/mcp`，注明 `review approve <name> --yes` 默认仅放行只读工具、写操作须加 `--all`，以及 `/mcp` 同时支持 `Authorization: Bearer <mcp_agt_...>` 与 `X-API-Key`）。
- 同步更新 `README.md`、`docs/guides/configuration.md`、`docs/guides/client-setup.md`、`docs/guides/troubleshooting.md` 与 `AGENTS.md`（入口链接、新配置段参考、云端接入补充、上游常见故障排障与仓库模块速览）。

## Testing Decisions

好测试只断言外部可观察行为（MCP 协议往返、HTTP 状态码与响应体、日志输出、持久化配置），不耦合内部私有状态。复用代码库既有最高层测试缝隙：

1. **主端到端缝隙（真实 MCP `Client` + 既有 `startServer` + 本地桩上游 HTTP MCP）**：参照 `tests/media-link.test.ts`、`tests/mcp.test.ts` 与 `tests/http.test.ts`，在测试中起真实 `@modelcontextprotocol/sdk` 本地桩上游（覆盖 `StreamableHTTPServerTransport` 与 `SSEServerTransport`），通过真实 `StreamableHTTPClientTransport` 与 `StdioClientTransport` 验收：
   - 工具聚合命名空间（内置 9 工具不变与优先、`<upstreamId>__<toolName>`、`prefix: ""`、非法字符清洗、48 字符截断 + 6 位确定性哈希、撞名跳过记 `warn`、`allow`/`deny` 双向拦截）
   - 透传语义（原始 `inputSchema` / `annotations` / `isError`、`structuredContent` 双写 `TextContent`、`AbortSignal` 级联取消、静态 `headers` 发送且绝不透传下游 OAuth Token、拒绝 30x 重定向）
   - 容错隔离（单上游离线/超时/熔断时 `tools/list` 部分成功不阻断内置工具与健康上游、断流与上游重启 `404` 会话失效自动恢复、`stop()`→`start()` 同进程重启复位）
   - 上游 `ImageContent` 自动转内存型**临时媒体链**（有活跃隧道时 `/media/<token>` 以魔数嗅探 MIME 无损拉取 + 消费即焚 + 单张/总预算上限与降级；无隧道与 `--stdio` 原样透传）
2. **控制面与日志脱敏缝隙（既有 `panelUrl` HTTP API + `/api/logs`）**：参照 `tests/panel.test.ts` 与 `tests/log.test.ts`，验收上游配置 CRUD 校验（协议白名单、禁内嵌凭据、`headers` 合法性与保留头黑名单、`upstreamMedia` 范围校验）、`headers` 密文与 `url` 查询串不回显、保存后增量热加载（不断活跃会话并推送 `notifications/tools/list_changed`）、内存上限热调整以及 `/api/logs` 全程脱敏。
3. **纯时钟/边界辅助单测（仅 2 处）**：针对 `MediaLinkStore` 内存型条目的 180 秒 TTL 过期与字节/数量预算淘汰，以及 `CircuitBreaker` 三态与 `half-open` 单探针门控，采用可注入时钟单测避免干等。

## Out of Scope

- 不在 `nexus-mcp` 内派生或托管任何第三方本地 `stdio` 子进程（严守 `ADR-0001` 与 `ADR-0017`）。
- 不内置上游 OAuth 2.1 客户端流程（需要上游 OAuth 的第三方 MCP 交由外部聚合器处理）。
- 不内置 BM25 / 向量语义工具检索引擎或沙箱 Code Mode。
- 首期不代理 MCP `Resources`、`Prompts` 或反向请求（`sampling` / `elicitation` / `roots`）。
- 首期不做多子路径独立端点（如 `/mcp/<id>`），仅在单一 `/mcp` 聚合暴露。

## Further Notes

- 关联领域文档：`GLOSSARY.md`（**上游 MCP**、**临时媒体链**）、`docs/adr/0001-protocol-layer-touches-no-fs.md`、`docs/adr/0016-temporary-media-link.md`、`docs/adr/0017-http-only-upstream-aggregation.md`。
- 调研依据：`docs/research/mcp-aggregation-and-proxy.md`、`docs/research/companion-mcp-gateways.md`。
- 本地只读参考仓（严格只读、禁止在其中修改或执行构建）：`../cankaoproject/mcphub`、`../cankaoproject/mcpproxy-go`（用于核对外部聚合器实际端点行为与文档准确性）。
- 测试与构建纪律遵循 `AGENTS.md`：改完 `src/` 须先构建再跑 `vitest --pool=vmThreads`，断言异常只检查 `message` 字符串不使用 `.toBeInstanceOf(Error)`，所有测试须通过 `NEXUS_MCP_CONFIG` 与独立临时目录隔离机器状态，严禁读取仓库根 `config.json`。
