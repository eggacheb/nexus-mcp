# 云端 MCP 60 秒超时根因调研（Cloudflare 隧道 vs MCP 协议与云端宿主）

> 调研日期：2026-11-29。围绕 `nexus-mcp` 在云端 Gemini 侧调用长耗时 `bash` 命令（如 76.9 秒的 `git push`）触发 `DEADLINE_EXCEEDED: MCP request timed out` 的现象，逐层核查 Cloudflare 隧道/边缘代理、MCP 协议/SDK 以及主流云端 MCP 宿主的一手资料。

## 核心结论

**不是 Cloudflare 隧道的问题，而是云端 MCP 客户端 / RPC 网关层对单次 `tools/call` 施加的 ~60 秒硬超时。**

- **Cloudflare 边缘代理与 `cloudflared`**：边缘代理默认回源读取超时截至 2026 年已为 **125 秒**（超时报 HTTP `524`），`cloudflared` 进程本身**没有任何 60 秒请求超时**。
- **云端 MCP 宿主与 SDK**：官方 `@modelcontextprotocol/sdk` 默认单次请求超时就是 **60 秒**（`DEFAULT_REQUEST_TIMEOUT_MSEC = 60000`），且 Gemini、Claude (`claude.ai`)、ChatGPT 三家远程 MCP 连接器在实测或官方说明中均存在 **~60 秒**硬超时。
- **本机实时日志实锤（2026-11-29）**：同一会话两次 `git push`，47.9 秒（`ms=47941`）正常返回，76.9 秒（`ms=76903`，远低于 Cloudflare 125 秒）本地 `nexus-mcp` 成功执行并返回 `exit=0`，但云端在 ~60 秒先以 `DEADLINE_EXCEEDED: MCP request timed out` 断开。
- **SSE 心跳 / `notifications/progress` 无法绕过云端 60 秒上限**：它们可以重置 Cloudflare 125 秒静默计时，但主流云端连接器（及 TS SDK 默认配置）**不会**因此重置 60 秒请求超时。跨宿主唯一稳妥方案是在 60 秒前（如 **45 秒**）由服务端主动转入**后台任务**返回 `job_id`，交由模型继续 `job_output` 轮询。

---

## 一、各层超时机制一手核查

| 链路层级 | 默认超时 | 超时错误表现 | 备注 | 来源 |
| --- | --- | --- | --- | --- |
| **Cloudflare 边缘代理**（Edge ↔ Tunnel） | **125 秒**（早期为 100 秒；Free/Pro/Business 不可调，Enterprise 最高 6,000 秒） | HTTP `524` | 针对 TTFB 与流式分块间静默间隔，非连接总时长上限 | [Error 524 · Cloudflare Support docs](https://developers.cloudflare.com/support/troubleshooting/http-status-codes/cloudflare-5xx-errors/error-524/), [Connection limits](https://developers.cloudflare.com/fundamentals/reference/connection-limits/) |
| **`cloudflared` 隧道进程**（Tunnel ↔ 源站） | **无 60 秒请求超时**（`connectTimeout=30s`、`tlsTimeout=10s`、`tcpKeepAlive=30s`、`keepAliveTimeout=90s` 仅管空闲连接） | — | 活跃流式请求不受 `keepAliveTimeout` 影响 | [`cloudflared/ingress/config.go`](https://github.com/cloudflare/cloudflared/blob/master/ingress/config.go), [Origin parameters](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/configure-tunnels/origin-parameters/) |
| **MCP TypeScript SDK**（`@modelcontextprotocol/sdk` v1 & v2） | **60 秒**（`DEFAULT_REQUEST_TIMEOUT_MSEC = 60000`） | `McpError -32001` / `REQUEST_TIMEOUT` | `resetTimeoutOnProgress` 默认 `false` | [typescript-sdk#737](https://github.com/modelcontextprotocol/typescript-sdk/issues/737), [Cloudflare Agents MCP Client](https://developers.cloudflare.com/agents/model-context-protocol/apis/client-api/) |
| **Google Gemini**（Connected Apps / Web Connector） | 官方未公布固定秒数；社区实测 **~60 秒** | `DEADLINE_EXCEEDED`（平台定义 `-32500 DEADLINE_EXCEEDED` / HTTP `504`） | 本机实测 47.9s 成功、76.9s 云端超时 | [Connected Apps MCP server optimization](https://developers.google.com/connected-apps/mcp/server-optimization), [Glama - Gemini Space](https://glama.ai/mcp/servers/cunninghamcard-bit/gemini-space) |
| **Claude (`claude.ai` 远程连接器)** | 实测 **~60 秒**（55s 成功，65s 超时） | `-32001` / `The operation timed out` | 即使发送 `notifications/progress` 也不重置超时 | [claude-ai-mcp#115](https://github.com/anthropics/claude-ai-mcp/issues/115), [claude-ai-mcp#1172](https://github.com/anthropics/claude-ai-mcp/issues/1172) |
| **ChatGPT / OpenAI 远程 MCP** | 平台各层强制 **~60 秒** | HTTP `424` | 官方支持确认 `notifications/progress` 不重置超时 | [OpenAI Community - Error 424](https://community.openai.com/t/call-remote-mcp-server-tool-timed-out-resulting-in-error-424/1364167) |

---

## 二、为什么 SSE 心跳与 `notifications/progress` 救不了 60 秒？

1. **对 Cloudflare 有效，对云端 MCP 客户端无效**：Cloudflare Support 实测确认 SSE 流只要在 125 秒内持续写入数据帧（如 `: ping\n\n`）即可保活 30 分钟以上不触发 524 ([Cloudflare Community](https://community.cloudflare.com/t/are-server-sent-events-sse-supported-or-will-they-trigger-http-524-timeouts/499621))。
2. **MCP 规范不强制重置超时**：Streamable HTTP 规范要求客户端**必须忽略**冒号开头的 SSE 注释心跳；对于 `notifications/progress`，规范只规定客户端「**可以**（`MAY`）」重置计时器，并非强制 ([Streamable HTTP 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http), [Cancellation 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/cancellation))。
3. **现实生态普遍不重置**：`@modelcontextprotocol/sdk` 默认 `resetTimeoutOnProgress: false` ([typescript-sdk#737](https://github.com/modelcontextprotocol/typescript-sdk/issues/737))，`claude.ai` 与 ChatGPT 远程连接器均不因进度通知延长 60 秒窗口；Google 侧对 `notifications/progress` 的精确策略未公开确认（实测抓包看到的 `streamtimeoutms` 请求头亦无公开文档说明）。

---

## 三、对 `nexus-mcp` 设计的直接启示

- 把前景 `bash` 默认超时设为 **45 秒**并在到期时**自动转为后台任务返回 `job_id` + 已有输出**，刚好卡在所有云端 MCP 宿主 ~60 秒硬超时（以及 Cloudflare 125 秒 524）之前，确保长构建/长测试永远不会因为云端断线而白跑。
- 保留 `timeout_ms` 参数与 `config.json` 的 `defaultTimeoutMs` 供本机 stdio 或高超时客户端（如自定义 `MCP_TOOL_TIMEOUT` 的 Claude Code）按需调大 ([Claude Code Environment variables](https://code.claude.com/docs/en/env-vars))。
