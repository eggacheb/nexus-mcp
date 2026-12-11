# 规划对话导出：HTTP 上游 MCP 聚合代理（upstream-mcp）

> 导出时间：2026-12-10
> 关联规格：`.scratch/upstream-mcp/spec.md`
> 关联 ADR：`docs/adr/0017-http-only-upstream-aggregation.md`
> 关联调研：`docs/research/mcp-aggregation-and-proxy.md`、`docs/research/companion-mcp-gateways.md`

## 1. 背景与核心诉求

用户希望在 `D:\code\Nexus\nexus-mcp` 中支持接入其他 MCP 服务，并要求通过并行 subagent 联网调研一手最佳实践、结合 `/grill-with-docs` 敲定架构边界并沉淀领域文档，随后经 `/to-spec` 与 `/to-tickets` 产出可直接执行的规格与任务票。

## 2. 调研核实的关键事实

1. **SDK v1.x 限制**：`nexus-mcp` 使用 `@modelcontextprotocol/sdk ^1.32.2`，其高层 `McpServer.registerTool()` 不支持直接传入原始 JSON Schema（`1.28.0` 起直接抛错，见 `typescript-sdk#1585`），透传上游工具必须下沉至底层 `Server` handler（或 `mcpServer.server.setRequestHandler`）。
2. **Web AI 客户端硬约束**：
   - Gemini Web 生产连接器快照锁定 Schema，不支持 `notifications/tools/list_changed` 自动热刷新（Dev Mode 需手动 `Sync schema`）；ChatGPT Web 需手动 `Refresh`。
   - Gemini API 建议单次活跃工具控制在 10–20 个，Claude 超过 30–50 个工具准确率明显退化。
   - 跨平台工具名最大公约数为 `^[a-zA-Z0-9_-]{1,64}$`，计入客户端自身前缀后网关暴露名应压在 48 字符内。
   - Gemini Web 不支持 `structuredContent`（须双写进 `TextContent`），且本仓库 `ADR-0016` 已实测 Gemini Web 会静默丢弃 `ImageContent`。
3. **协议与传输陷阱**：`StreamableHTTPClientTransport` 默认 `maxRetries: 2` 在代理/隧道空闲断流后可能进入静默假活（`typescript-sdk#2098`）；MCP 安全规范严禁将下游 OAuth Token 透传给上游。
4. **伴生开源网关实况（截至 2026-12-10）**：
   - `metatool-ai/metamcp`（2026-11-12 归档只读 + CVE-2026-79538）与 `mcp-router/mcp-router`（2026-09-18 归档）已停更淘汰。
   - `agentgateway`（6.7k ★）开源版仅支持 `standard` 全量联邦模式，`search`/`code`/`codeSearch` 工具模式为 Solo Enterprise 商业版独占。
   - `samanhappy/mcphub`（2.9k ★，Apache-2.0，活跃维护）：原生中文 UI 与文档、原生 `mcpServers` JSON、支持 `npm i -g @samanhappy/mcphub` 零 Docker 启动，零 DB 模式下靠 Group 分组控工具数；接入 PostgreSQL + `pgvector` + Embedding API Key 后可开启 `/mcp/$smart` 语义路由。
   - `smart-mcp-proxy/mcpproxy-go`（447 ★，MIT，`v0.77.0` 活跃维护）：英文 UI，但唯一零 Docker / 零数据库 / 零 Embedding Key 即自带本地 BM25 固定元工具端点（`/mcp`）、原生 Win/macOS 安装包与托盘、Web UI 与上游 OAuth 2.1。
   - `markitdown-mcp` 仅暴露 `convert_to_markdown(uri)` 返回纯文本 Markdown（`TextContent`），本身不返回 `ImageContent`，并原生支持 `--http` Streamable HTTP。

## 3. 用户拍板的全部设计决策

1. **总体架构路线（1B）**：`nexus-mcp` 在前守门（保留入口门禁、配对锁、7 天会话持久化、热切换、临时媒体链与内置 9 工具），**协议层**仅聚合 HTTP **上游 MCP**，不托管本地 `stdio` 子进程、不内置上游 OAuth 2.1 或工具检索引擎，严守 `ADR-0001`；以自用与轻量化为主，为外部用户提供可选外部网关快速部署指南。
2. **领域文档落盘**：
   - `GLOSSARY.md` 新增 **上游 MCP**，并扩展 **临时媒体链** 定义以涵盖上游返回图片。
   - 新增 `docs/adr/0017-http-only-upstream-aggregation.md`。
3. **配置与传输**：`config.json` 新增 `upstreams` 与 `upstreamMedia`；默认 `streamable-http` + 显式 `sse` 兜底；仅放行 `https://` 与本机回环 `http://`；仅支持静态 `headers`，严禁透传下游 OAuth Token。
4. **命名空间与过滤**：内置 9 工具原名不变且优先；上游默认 `<upstreamId>__<toolName>`（推荐把键名直接命名为可读的 MCP 名称），接 `mcphub` 等自带前缀的网关时支持设 `prefix: ""` 避免双重前缀；非 `[a-zA-Z0-9_-]` 清洗为 `_`；超 48 字符截断并拼 6 位确定性短哈希；撞名跳过记 `warn`；`allow`/`deny` 双向拦截且 `deny` 优先。
5. **容错与兼容**：跨会话共享每上游单一 HTTP 客户端 + 提高重试上限 + 三态熔断；`tools/list` 短超时部分成功；首期仅聚合 Tools；透传 `AbortSignal`；`structuredContent` 无文本时自动双写 `TextContent`；`--stdio` 模式与 HTTP 模式共用聚合逻辑；上游所有 `headers` 敏感值纳入 `log.ts` 全局脱敏。
6. **上游图片处理**：活跃公网隧道下将上游返回的 PNG/JPEG/WebP/GIF `ImageContent` 自动转为内存型**临时媒体链** `TextContent`（消费即焚、180s TTL）；无隧道或 `--stdio` 原样透传；默认单张 `20 MiB`、总内存预算 `128 MiB`，支持在 `config.json` 与面板热配置（单张 `1–40 MiB`、总预算 `1–512 MiB` 且总预算 ≥ 单张上限）。
7. **面板与热加载**：面板支持轻量增删改启停**上游 MCP**（`headers` 密文只写不回显）、调整图片内存上限与手动刷新；保存先校验再原子写盘，执行增量 Diff 热加载（不断隧道与活跃会话）并推送 `notifications/tools/list_changed`。
8. **外部网关快速部署指南与配套文档**：主推 **`mcphub` 零数据库文件模式**（`npm i -g @samanhappy/mcphub && mcphub` + 中文面板建 Group 控 10–15 工具 + `prefix: ""`），进阶附 Postgres + `pgvector` `/mcp/$smart` 说明，次选 **`mcpproxy-go`**；同步更新 `README.md`、`docs/guides/configuration.md`、`docs/guides/client-setup.md`、`docs/guides/troubleshooting.md` 与 `AGENTS.md`。
9. **本地只读参考仓**：用户已将 `D:\code\Nexus\cankaoproject\mcphub` 与 `D:\code\Nexus\cankaoproject\mcpproxy-go` 克隆到 `cankaoproject/`，开发与写文档时可直接只读核查（严禁修改或在其中执行构建）。
