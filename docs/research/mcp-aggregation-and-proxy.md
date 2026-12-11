# MCP 聚合与代理架构调研（面向 nexus-mcp）

> 调研日期：2026-12-10
> 调研范围：MCP 协议规范与 TypeScript SDK、主流开源 MCP 聚合器/网关、跨平台进程生命周期与安全隔离、主流 Web AI 客户端（Gemini / ChatGPT / Claude）兼容性约束。
> 资料原则：仅采信一手官方文档、规范、仓库源码与安全公告；官方未披露细节标注「未确认」。

---

## 1. 结论速览（对 nexus-mcp 的关键设计约束）

1. **SDK v1.x 无法用高层 `McpServer.registerTool()` 透传原始 JSON Schema**：`nexus-mcp` 当前使用 `@modelcontextprotocol/sdk ^1.32.2`（v1 维护线），其高层 `McpServer.registerTool()` 强制要求 Zod schema，传入上游原始 JSON Schema 会直接抛错；无损透传必须下沉至底层 `Server`（或 `mcpServer.server.setRequestHandler` 混合逃生舱）。
2. **主流 Web AI 客户端基本不支持 `notifications/tools/list_changed` 自动热刷新**：Gemini Web 生产端快照锁定工具列表（开发者模式需手动点 `Sync schema`），ChatGPT Web 需手动点 `Refresh`，Claude Web 连接器自动刷新未确认。若走「直出平铺」，每次增删上游 MCP 都需要去云端连接器手动重同步；若走「元工具按需发现」，对外工具表固定不变，面板热增删上游对云端零感知。
3. **工具数天花板与命名最大公约数**：Gemini API 建议单次活跃工具控制在 10–20 个（受限解码状态机过大会触发 `400 INVALID_ARGUMENT`），Claude 超 30–50 个工具准确率明显退化；跨平台工具名最大公约数为 `^[a-zA-Z0-9_-]{1,64}$`（禁止 `.`、`:`、`/`），考虑客户端还会拼接自身前缀，网关直出名建议控制在 **40–48 字符以内**、采用 `__` 分隔符 + 确定性短哈希截断。
4. **跨平台 `stdio` 与远程 HTTP 上游的高危坑点**：
   - Windows 上 Node 24 直接 `spawn` `.cmd`/`.bat` 会因 CVE-2024-27980 报 `EINVAL`，且 `cross-spawn < 7.1.0` 存在 CVE-2026-137199；最小环境变量白名单必须包含 `PATHEXT`/`COMSPEC`/`WINDIR`/`PROGRAMFILES(X86)`/`PROGRAMW6432`。
   - macOS 托盘/launchd 启动进程缺少 Homebrew/`~/.local/bin` 等 `PATH`，需启动时水合 login shell `PATH`。
   - `StreamableHTTPClientTransport` 默认 `maxRetries: 2` 在代理/隧道空闲断流后可能进入静默假活（`typescript-sdk#2098`），必须显式提高重试与熔断重建。
   - 严禁将下游 OAuth Token 透传给上游（Token Passthrough 禁令）；本地面板支持新增/编辑 `stdio` 命令时需防 XSS/CSRF 提权为本机 RCE。

---

## 2. MCP 协议与 `@modelcontextprotocol/sdk` 聚合代理机制

### 2.1 SDK 版本线锚定

- **SDK v1.x（维护线，最新 `1.32.2`）**：单包 `@modelcontextprotocol/sdk`，实现 MCP 规范至 `2025-11-25`（有状态 `Mcp-Session-Id` + `initialize` 握手），v2 发布后继续提供至少 6 个月修复与安全更新，不计划支持 `2026-07-28` 规范（[MCP TypeScript SDK v1 文档](https://ts.sdk.modelcontextprotocol.io/)、[Releases](https://github.com/modelcontextprotocol/typescript-sdk/releases)）。
- **SDK v2.x（稳定线，最新 `2.4.0`）**：拆分为 `@modelcontextprotocol/server`、`@modelcontextprotocol/client`、`@modelcontextprotocol/core`，默认向下兼容 2025-era，显式启用后支持 `2026-07-28` 无协议级 Session 规范（`server/discover`、`subscriptions/listen`）（[Releases](https://github.com/modelcontextprotocol/typescript-sdk/releases)、[Supporting protocol revision 2026-07-28](https://ts.sdk.modelcontextprotocol.io/v2/migration/support-2026-07-28)、[MCP 2026-07-28 Key Changes](https://modelcontextprotocol.io/specification/2026-07-28/changelog)）。

### 2.2 客户端 Transport 生命周期与关闭/重连语义

- `Client` 实例化后调用 `await client.connect(transport)` 隐式启动传输并完成握手，调用 `await client.close()` 会拆除传输并使在途请求以 `CONNECTION_CLOSED` reject（[Client v1 指南](https://ts.sdk.modelcontextprotocol.io/client.html)、[Connect to a server v2](https://ts.sdk.modelcontextprotocol.io/v2/clients/connect)）。
- **`StdioClientTransport`**：派生子进程，经 stdin/stdout 传输换行分隔 JSON-RPC；`close()` 按「关 stdin → `SIGTERM` → `SIGKILL`」回收子进程；无内建自动重启，需宿主监听 `onclose`/`onerror` 重建（[Client v1 指南](https://ts.sdk.modelcontextprotocol.io/client.html)、[Build your first client v2](https://ts.sdk.modelcontextprotocol.io/v2/get-started/first-client.html)）。
- **`StreamableHTTPClientTransport`**：关闭前应先调用 `await transport.terminateSession()`（发 `HTTP DELETE`）再 `client.close()`；支持断流重连与 `Last-Event-ID` 恢复，收到 `404` 过期会话需重新 `initialize`（[client/streamableHttp API](https://ts.sdk.modelcontextprotocol.io/v2/api/@modelcontextprotocol/client/client/streamableHttp.html)、[MCP 2025-11-25 Transports](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports)）。
- **`SSEClientTransport`（已废弃）**：官方建议先试 `StreamableHTTPClientTransport`，遇 4xx（`400`/`404`/`405`）再用全新 `Client` 回退至 `SSEClientTransport`（[client/sse API](https://ts.sdk.modelcontextprotocol.io/v2/api/@modelcontextprotocol/client/client/sse.html)）。

### 2.3 高层 `McpServer` vs 底层 `Server` 做透明代理

| 维度 | 高层 `McpServer`（`registerTool`） | 底层 `Server`（`setRequestHandler`） |
| :--- | :--- | :--- |
| **原始 JSON Schema 透传** | **v1.x 不支持**（1.28.0 起传原始 JSON Schema 直接抛错，[Issue #1585](https://github.com/modelcontextprotocol/typescript-sdk/issues/1585)）；v2.x 需用 `fromJsonSchema()` 且会触发本地 AJV 额外校验（[Schema libraries v2](https://ts.sdk.modelcontextprotocol.io/v2/advanced/schema-libraries.html)） | **v1.x / v2.x 均天然原样透传** `inputSchema` / `outputSchema` / `annotations` / `icons`，入参直接交上游校验 |
| **动态工具变更通知** | `RegisteredTool.remove()`/`update()`/`enable()`/`disable()` 自动发 `notifications/tools/list_changed`（v1.32.2 修复了连接后首次注册抛错，[Issue #893](https://github.com/modelcontextprotocol/typescript-sdk/issues/893)） | 构造时显式声明 `{ capabilities: { tools: { listChanged: true } } }`，变更时手动调 `server.sendToolListChanged()` |
| **错误处理陷阱** | 校验失败自动转为 `isError: true` | `tools/call` handler 未捕获异常会变成 JSON-RPC 协议错误（`-32603`），代理层必须显式捕获并保留上游 `CallToolResult`（含 `isError`） |
| **官方推荐与混合写法** | 可通过 `mcpServer.server.setRequestHandler(...)` 按方法下沉，保留内置工具用 `registerTool` | 官方 [Low-level Server 指南](https://ts.sdk.modelcontextprotocol.io/v2/advanced/low-level-server.html) 明确推荐：网关/动态计算工具集/转发代理应直接基于 `Server` |

### 2.4 规范级透传与多会话连接模型

- **Annotations / `structuredContent` / `isError`**：`ToolAnnotations` 仅为 hint，规范要求对不可信上游不得将其视为安全边界（[MCP 2025-11-25 Tools](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)）；带 `outputSchema` 时成功结果须返回 `structuredContent` 并同时在 `content` 中放序列化 JSON 以向后兼容；业务失败返回 `isError: true` 供模型自纠错。
- **`progress` 与 `cancellation`**：透传时需在下游 handler 读取 `extra._meta?.progressToken` 与 `extra.signal`，通过 `onprogress` 桥接上游进度通知，并将 `extra.signal` 传入上游 `client.callTool(..., { signal })` 实现级联取消（[Protocol v1 指南](https://ts.sdk.modelcontextprotocol.io/protocol.html)、[MCP 2025-11-25 Progress](https://modelcontextprotocol.io/specification/2025-11-25/basic/utilities/progress)）。
- **多下游会话 vs 上游连接模型**：
  - **共享单连接（推荐默认）**：适合本机单用户网关与 `stdio` 子进程（避免按会话重复派生进程爆炸）；需做好 `list_changed` 向所有活跃下游会话扇出、请求级 `progressToken`/`requestId` 隔离，以及上游断连时的单飞重连（[Sessions, state, and scaling v2](https://ts.sdk.modelcontextprotocol.io/v2/serving/sessions-state-scaling.html)）。
  - **按会话隔离连接**：仅在上游强依赖每会话状态、每用户独立 OAuth 或反向请求（`sampling`/`elicitation`/`roots`）时需要，且须绑定下游 `DELETE`/空闲回收级联关闭上游（同时注意 `CVE-2026-104850` 要求按 issuer 隔离 OAuth 凭据，[Client v1 指南](https://ts.sdk.modelcontextprotocol.io/client.html)）。

---

## 3. 主流开源 MCP 聚合器 / 网关最佳实践

### 3.1 代表项目对比

| 项目 | 架构定位 | 路由/暴露模式 | 核心特点与取舍 |
| :--- | :--- | :--- | :--- |
| **[Docker MCP Gateway](https://github.com/docker/mcp-gateway)** | Docker CLI 插件，容器隔离运行 | 单一聚合 + 实验性 Dynamic MCP / Code Mode | 容器级隔离 + Secrets/OAuth + 300+ 镜像目录；强依赖 Docker，冷启动 15–25s（[Docker Docs](https://docs.docker.com/ai/mcp-catalog-and-toolkit/get-started/)） |
| **[MetaMCP](https://github.com/metatool-ai/metamcp)** | Next.js + Express + Postgres 全栈网关 | 分组多端点（`/metamcp/{name}/mcp`） | 完整 UI/多租户/工具覆写；架构重，且 STDIO 按 `server × namespace` 重复拉起（[Issue #272](https://github.com/metatool-ai/metamcp/issues/272)） |
| **[1MCP (`1mcp-app/agent`)](https://github.com/1mcp-app/agent)** | 单机统一 MCP Runtime | 渐进式 CLI + 单一聚合 HTTP + Proxy | 支持 Presets/Tag 过滤与多工作区模板；偏本地开发态 |
| **[MCPProxy (`mcpproxy-go`)](https://github.com/smart-mcp-proxy/mcpproxy-go/blob/main/README.md)** | Go 单二进制 + Web UI + 托盘 + 热重载 | 混合全模式（`/mcp/call`、`/mcp/all`、`/mcp/code`、`/mcp/p/<slug>`） | BM25 检索、读写破坏分级调用、SHA256 防 Rug-Pull 隔离；但配置用数组格式，不能直接粘贴 `mcpServers` JSON（[配置文档](https://github.com/smart-mcp-proxy/mcpproxy-go/blob/main/docs/configuration.md)） |
| **[TBXark/mcp-proxy](https://github.com/TBXark/mcp-proxy/blob/master/docs/CONFIGURATION.md)** | Go 轻量传输代理 | 纯多端点独立暴露（`<baseURL>/<serverName>/`） | 零命名冲突、贴近 `mcpServers` 格式；客户端需逐个配置端点 |
| **[FastMCP Proxy](https://gofastmcp.com/docs/servers/providers/proxy)** | Python 框架级代理与 Transforms 管道 | 单一聚合 + 可插拔 Tool Search / Code Mode | `BM25SearchTransform` 支持 `always_visible` 常驻核心工具（[Tool Search](https://gofastmcp.com/docs/servers/transforms/tool-search)） |
| **[IBM MCP Context Forge](https://github.com/IBM/mcp-context-forge)** | 企业级 Python/FastAPI + Redis 联邦网关 | Virtual Server + 统一网关 | REST/gRPC 转 MCP、RBAC 与 OTel；企业级偏重 |

### 3.2 配置文件格式收敛与兼容策略

- **事实标准**：Claude Desktop、Claude Code、Cursor、Windsurf 及 VS Code 2026 新版便携配置（`.mcp.json`）已统一收敛至顶层对象映射 `"mcpServers": { "<id>": { ... } }`（[Claude Code MCP 文档](https://code.claude.com/docs/en/mcp)、[VS Code MCP 配置参考](https://code.visualstudio.com/docs/agents/reference/mcp-configuration)）。
- **传输类型兼容**：各生态键名存在 `type` / `transport` / `transportType` 分歧；最佳实践是同时兼容这些别名，并在缺省时按「有 `command` → `stdio`，有 `url` → `streamable-http`（可降级 `sse`）」隐式推断（[TBXark/mcp-proxy](https://github.com/TBXark/mcp-proxy/blob/master/docs/CONFIGURATION.md)）。
- **扩展字段与避坑**：
  - 启停开关以 `disabled: boolean` 或 `enabled: boolean` 最常见。
  - 超时拆分为握手/初始化超时与单次调用超时；注意区分秒数与毫秒/duration 字符串（避免歧义）。
  - 工具过滤尚未形成跨客户端统一键名（未确认统一标准），推荐 `allow`/`deny` 通配规则并遵循 **`deny` 优先于 `allow`**，同时在 `tools/list` 隐藏与 `tools/call` 入口双向拦截（[mcpproxy-go](https://github.com/smart-mcp-proxy/mcpproxy-go/blob/main/docs/configuration.md)、[TBXark/mcp-proxy](https://github.com/TBXark/mcp-proxy/blob/master/docs/CONFIGURATION.md)）。

### 3.3 三种暴露拓扑对比与业界趋势

- **模式 A（单一聚合直出 `/mcp`）**：所有工具带前缀直接暴露。客户端仅配 1 个连接器，但总工具超 30–50 个后上下文膨胀（Anthropic 实测 50+ 工具静态定义吃掉 ~72K tokens，[Anthropic Advanced Tool Use](https://www.anthropic.com/research/advanced-tool-use)）且受限于 Web 客户端无法自动热刷新。
- **模式 B（多端点/分组暴露 `/mcp/<id>` 或 `/mcp/groups/<group>`）**：天然零冲突、权限与故障物理隔离、收缩单会话工具数；代价是客户端要配置多个连接器。
- **模式 C（元工具 / 渐进式发现 / Code Mode）**：将上游折叠为少量固定元工具（如 `search_tools` / `describe_tool` + `call_tool` 或按 `read/write/destructive` 分级调用，见 [FastMCP Tool Search](https://gofastmcp.com/docs/servers/transforms/tool-search)、[mcpproxy-go](https://github.com/smart-mcp-proxy/mcpproxy-go/blob/main/docs/configuration.md)、[Cloudflare Code Mode](https://blog.cloudflare.com/code-mode-mcp/)）。Anthropic 评测显示延迟加载可将初始上下文压降 ~85%+ 并显著提升选工具准确率（[Claude Tool Search Docs](https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-search-tool)）；代价是多 1 次发现往返，且单入口 `call_tool` 会弱化客户端按工具名审批的颗粒度。
- **演进趋势**：业界正从纯模式 A 转向 **「高频核心工具常驻直出 + 长尾上游走元工具或分组端点」** 的混合架构。

### 3.4 工具命名空间与冲突消解

- **分隔符首选 `__`（双下划线）**：全兼容 `^[a-zA-Z0-9_-]+$`（避免 `.`、`:`、`/` 在旧接口/客户端被拒），且比单下划线更不易与蛇形工具名混淆（[MetaMCP Namespaces](https://docs.metamcp.com/en/concepts/namespaces)、[mcpproxy-go](https://github.com/smart-mcp-proxy/mcpproxy-go/blob/main/docs/configuration.md)）。
- **超长与字符清洗**：维护内存双向映射表 `exposed_name <-> (serverId, originalToolName)`；清洗非法字符后做碰撞检测；超长时截断前缀并拼接基于完整原名的确定性短哈希（6–8 位 hex），保证跨会话稳定（[AgentScope Issue #3371](https://github.com/agentscope-ai/agentscope/issues/3371)）。

---

## 4. 上游生命周期、容错隔离与安全最佳实践

### 4.1 本地 `stdio` 跨平台进程管理

- **Windows BatBadBut 与 `cross-spawn` 漏洞**：Node 22/24 直接 `spawn` `.cmd`/`.bat` 无 `shell: true` 报 `EINVAL`（[Node.js April 2024 Security Releases](https://nodejs.org/en/blog/vulnerability/april-2024-security-releases-2)）；同时 `cross-spawn < 7.1.0` 存在 CVE-2026-137199（[GHSA-ghv9-86vm-4v8m](https://github.com/moxystudio/node-cross-spawn/security/advisories/GHSA-ghv9-86vm-4v8m)）。应升级 `cross-spawn >= 7.1.0`，优先直接执行 `.exe` / `node.exe`，GUI/托盘拉起一律设 `windowsHide: true`（[Node.js Child process](https://nodejs.org/api/child_process.html)）。
- **最小化环境变量白名单**：严禁把宿主完整 `process.env` 透传给第三方 `stdio` 进程（[MCP Local Server Security](https://modelcontextprotocol.io/docs/2026-07-28/tutorials/security/local-server-security)）。Windows 最小白名单务必包含 `PATHEXT`、`COMSPEC`、`WINDIR`、`PROGRAMFILES(X86)`、`PROGRAMW6432`（修复 SDK 曾遗漏导致的 `ENOENT`，[typescript-sdk#2037](https://github.com/modelcontextprotocol/typescript-sdk/issues/2037)）；macOS 托盘/launchd 启动需水合用户 login shell `PATH`（[MCPProxy ENOENT 文档](https://docs.mcpproxy.app/errors/MCPX_STDIO_SPAWN_ENOENT/)）。
- **启动与回收策略**：推荐 **Schema 缓存 + 默认 Lazy 拉起 + 空闲 TTL 回收**，高频上游可选 `eager`（[NousResearch/hermes-agent#158884](https://github.com/NousResearch/hermes-agent/issues/158884)）。
- **优雅关闭与树杀**：遵循 MCP 规范「关 `stdin` → 等退出 → 强杀进程树」（[MCP stdio 传输规范](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/stdio)）。Unix 用 `detached: true` + `process.kill(-pid)`；Windows 内核级最可靠方案是 **Win32 Job Object**（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`，[Microsoft Learn](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects)），纯 Node SEA 侧只能退化为 `taskkill /F /T /PID`（父进程强杀时无法保证零孤儿）。注：Node SEA 热切换时跨新旧进程移交 `stdio` 句柄无官方标准方案（未确认），工程普遍采用「旧进程排空并回收子进程 → 新进程按需重建」。
- **`stdout` 污染与 `stderr` 收集**：上游非 JSON 行仅隔离该上游不拖垮主循环；`stderr` 必须设 `'pipe'` 并持续消费进按上游隔离的环形缓冲，防止管道写满死锁（[typescript-sdk#684](https://github.com/modelcontextprotocol/typescript-sdk/issues/684)）。

### 4.2 远程 HTTP 上游安全与容错

- **严禁 Token Passthrough**：下游给网关的 OAuth Token 绝不能原样发给上游（[MCP Security Best Practices](https://modelcontextprotocol.io/docs/2026-07-28/tutorials/security/security_best_practices)）。上游使用独立配置的静态 Headers/Bearer Token 或独立 OAuth 2.1 客户端流程（PKCE `S256` + RFC 8707 `resource` + `state` + `iss`）。
- **SSRF 四道防线**：协议白名单（生产仅 `https://`，显式放行本机回环例外）、拦截私网/链路本地网段（不用手写 IP 正则）、逐跳复验重定向、DNS Pinning 防 DNS Rebinding（[MCP Security Best Practices](https://modelcontextprotocol.io/docs/2026-07-28/tutorials/security/security_best_practices)）。
- **断流假活与熔断降级**：规避 `StreamableHTTPClientTransport` 默认 `maxRetries: 2` 导致的代理断流假活（[typescript-sdk#2098](https://github.com/modelcontextprotocol/typescript-sdk/issues/2098)）；每上游独立三态熔断器（`CLOSED`/`OPEN`/`HALF_OPEN`，[IBM/mcp-context-forge#301](https://github.com/IBM/mcp-context-forge/issues/301)）；`tools/list` 聚合采用短超时 + **部分成功（partial success）** 语义，单个上游故障绝不阻断内置工具或其他健康上游。

### 4.3 本地控制面防提权与热加载

- **本地面板防 RCE 提权**：MCP 安全最佳实践明确指出，允许 API 新增/修改 `stdio` 命令的本地网关存在 XSS/CSRF → RCE 提权面（[MCP Security Best Practices](https://modelcontextprotocol.io/docs/2026-07-28/tutorials/security/security_best_practices)）。面板须继续严守仅绑 `127.0.0.1`、强制鉴权与 `Origin` 校验、严格 CSP + `X-Frame-Options: DENY`，编辑密钥字段仅覆盖不回显，新增/修改 `stdio` 命令时完整展示命令与参数供用户确认。
- **增量 Diff 热加载**：配置修改先校验再原子落盘，仅对变更的上游做增量启停（不影响托盘、隧道与未变更上游），在途调用沿用旧实例收尾，完成后重建聚合工具索引并推送 `notifications/tools/list_changed`（[MCPProxy Routing Modes](https://docs.mcpproxy.app/features/routing-modes)）。

---

## 5. 主流 Web AI 客户端兼容性限制

| 维度 | Gemini Web (Connected Apps) | ChatGPT Web (Custom MCP) | Claude Web (Custom Connectors) |
| :--- | :--- | :--- | :--- |
| **工具名字符与长度** | 底层 API 上限 128、`[a-zA-Z0-9_-]`；Web 端前缀规则未确认（[Gemini API](https://ai.google.dev/api/generate-content)） | 底层 API 64–128、`[a-zA-Z0-9_-]`；Web 端前缀规则未确认（[OpenAI API](https://developers.openai.com/api/reference/resources/responses/methods/create/)） | 连接器审核硬限 **≤64 字符**；底层 `^[a-zA-Z0-9_-]{1,128}$`（[Claude Review Criteria](https://claude.com/docs/connectors/building/review-criteria)） |
| **工具数量上限** | 无公开硬限；API 建议 **10–20**（状态机限制），数十个会被审核标记（[Gemini Integration Standards](https://developers.google.com/connected-apps/mcp/server-optimization)） | Assistants 硬限 128；Web 端未确认 | Web 连接器未确认；App Tools 硬限 64；超 **30–50** 准确率显著下降（[Claude Tool Search](https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-search-tool)） |
| **动态刷新 (`list_changed`)** | **不支持**：生产快照锁定；Dev Mode 需手动点 `Sync schema`（[Dev Mode Usage](https://developers.google.com/connected-apps/mcp/dev-mode/usage)） | **不支持自动推送**：需手动点 `Refresh`（[OpenAI Help](https://help.openai.com/en/articles/12584461-connecting-custom-mcp-servers-in-chatgpt)） | Web 连接器自动刷新未确认（仅 Claude Code CLI v2.1.0+ 与 MCP App 视图工具确认支持，[claude-code#4118](https://github.com/anthropics/claude-code/issues/4118)） |
| **Schema 限制** | 严控状态机复杂度；10 位以上数字 ID 须为 `string`（[Gemini Integration Standards](https://developers.google.com/connected-apps/mcp/server-optimization)） | `strict` 要求 `additionalProperties: false`（[OpenAI Function Calling](https://developers.openai.com/api/docs/guides/function-calling)） | 禁用递归、`oneOf`（改 `anyOf`）、`not`（[Claude Structured Outputs](https://platform.claude.com/docs/en/build-with-claude/structured-outputs)） |
| **返回内容兼容** | **不支持 `structuredContent`**（须双写进 `TextContent`）；本仓库 `ADR-0016` 已实测 `ImageContent` 会被静默丢弃 | 原生支持 `structuredContent`（[OpenAI Plugins](https://developers.openai.com/plugins/build/mcp-server)）；`ImageContent`/`ResourceLink` 未确认 | 支持 `ImageContent`；**`content` 非空时会忽略 `structuredContent`**（[Claude App Tools](https://claude.com/docs/connectors/building/mcp-apps/app-tools)）；未解引用 `ResourceLink` 抛错（[Claude MCP Connector](https://platform.claude.com/docs/en/agents-and-tools/mcp-connector)） |
