# 仅聚合 HTTP 上游 MCP，不托管本地 stdio 子进程

Status: accepted

**主控**新增轻量**上游 MCP**聚合能力，但仅支持经 HTTP（v2 起仅支持 Streamable HTTP，不再支持已退场的旧版 SSE；旧配置若残留 `sse` 条目则在启动时告警跳过、不阻断整体启动）接入远程服务或本机外部 MCP 聚合器，刻意不在 `nexus-mcp` 内派生或托管第三方本地 `stdio` 子进程，也不内置上游 OAuth 2.1 客户端流程或复杂工具检索引擎；多服 `stdio` 托管、上游 OAuth、分组裁剪与按需检索交由用户按需部署的外部聚合器承担（指南主推零数据库文件模式运行的 `mcphub` 分组接入，进阶可选 `/mcp/$smart`，需要零数据库固定元工具时次选 `mcpproxy-go`）。这样既完整保留 `nexus-mcp` 的**入口门禁**、**配对锁**、**会话**持久化恢复、**热切换**与**临时媒体链**，又严守 ADR-0001（**主控**不碰本地进程）并避免把极简沙箱服务拖成重型代理。

## Considered Options

- **外部聚合器在前，`nexus-mcp` 退居其后**：`nexus-mcp` 零改动，但会绕过或丢失专为云端**连接器**打磨的**入口门禁**、**配对锁**、7 天**会话**持久化、无凭据 `DELETE /mcp` 兼容与**临时媒体链**公网路由。
- **在 `nexus-mcp` 内自建全功能聚合器（含 `stdio` 托管与工具检索）**：单二进制开箱即用，但需长期维护跨平台 `stdio` 进程树（Windows Node 24 `.cmd` `EINVAL` / `cross-spawn` 漏洞 / 无 Job Object 孤儿残留、macOS 托盘 `PATH` 缺失）、上游 OAuth 2.1 客户端，并在**面板**引入本地命令编辑导致 XSS/CSRF 提权为本机 RCE 的攻击面（详见 `docs/research/mcp-aggregation-and-proxy.md`）。

## Consequences

- **工具命名与规模底线**：内置 9 个工具原名不变且优先级最高；**上游 MCP**工具默认加 `<upstreamId>__<toolName>` 前缀（清洗为 `^[a-zA-Z0-9_-]+$`，超 48 字符截断并拼 6 位确定性短哈希），支持单服设 `prefix: ""`（适合后端仅接单一第三方元工具聚合器或已自带子服务前缀的聚合器时保留干净名），并支持每服 `allow` / `deny`（`deny` 优先于 `allow`，`tools/list` 与 `tools/call` 双向拦截）。
- **协议透传与云端连接器兼容**：在 SDK v1.x 下通过 SDK 原生 `Server` handler 原样透传上游 `inputSchema` / `annotations` / `isError` 并级联透传 `AbortSignal`；首期仅聚合 Tools（不代理 Resources / Prompts）；若上游返回 `structuredContent` 但 `content` 无文本，自动序列化双写进 `TextContent`；存在活跃公网**隧道**时将相邻 `TextContent` 块以双换行合并（兼容 Gemini 网页版）；全模式（含无**隧道**与 `--stdio`）对单次上游原始文本返回实施 `upstreamMedia.maxTextKb`（默认 64 KiB，范围 4–1024 KiB）头尾截断保护。
- **上游图片转临时媒体链**：存在活跃公网**隧道**时，**主控**拦截**上游 MCP** 返回的 `ImageContent`（PNG / JPEG / WebP / GIF），校验后存入内存型**临时媒体链**（复用 256-bit 一次性令牌、180s TTL、消费即焚与 `/media/<token>` 门禁，`stop()` / `revokeAllAuth()` 时清空），并将该块替换为含元信息与拉取地址的 `TextContent`（规避 Gemini 网页版静默丢弃 `ImageContent`）；无活跃**隧道**或 `--stdio` 模式下原样透传。内存上限默认单张 20 MiB、总预算 128 MiB，支持在 `config.json` 与**面板**热配置（范围：单张 1–40 MiB、总预算 1–512 MiB 且总预算 ≥ 单张上限；超总预算按最旧淘汰，单张超限降级为可读提示）。
- **故障隔离、启动预热与安全边界**：所有下游**会话**共享每上游单一 HTTP 客户端实例，显式提高重试上限并配三态熔断（规避 `StreamableHTTPClientTransport` 默认 `maxRetries: 2` 断流假活）；服务启动后在后台异步预热一次已启用的**上游 MCP**（不阻塞 `/health`）；`tools/list` 按单上游短超时采用部分成功语义，任一上游故障绝不阻断内置工具；协议白名单仅放行 `https://` 与本机回环 `http://`，鉴权仅支持静态 `headers`（严禁透传下游 OAuth Token），**面板**支持轻量增删改（密文只写不回显）并增量热加载不断**隧道**与活跃**会话**。
