# Gemini 网页版自定义 MCP 连接器丢弃 `ImageContent` 根因与替代路径调研

- **调研日期**：2026-11-30
- **关联实测**：`nexus-mcp/.scratch/read-image-support/issues/01-read-image-passthrough-and-gemini-gate.md`（热切换后实测 `示例图片2.png` 920 KiB、`示例图片.png` 1.6 MiB 及 `70 B` 1×1 PNG 探针，Gemini 网页版模型侧均只收到 `{"result": "[图片 ...]"}`，`ImageContent` 被无条件静默丢弃）
- **核心结论**：截至 2026-11-30，**Gemini 网页版自定义 MCP 连接器（Google Connected Apps Platform）只将 `TextContent` 压平传给模型，不会把 `ImageContent`、`EmbeddedResource` 或 `ResourceLink` 注入视觉模型；且在现有 MCP 协议与 Connected Apps 能力范围内，没有任何可靠的协议级绕过方案能让 Gemini 网页版视觉模型直接“看到”MCP 工具返回的本地图片像素。**

---

## 1. 根因核查：官方文档与社区实测互证

### 1.1 Google Connected Apps 官方文档边界

Google 于 2026-10-28 正式推出 [Connected Apps Platform（Preview）](https://blog.google/innovation-and-ai/technology/developers-tools/connected-apps-one-place/) 支撑 Gemini 网页版/移动端与 Search 的自定义 MCP 接入。对照其核心集成标准文档 [MCP connected app integration standards](https://developers.google.com/connected-apps/mcp/server-optimization)（更新于 2026-10-27）：

| `CallToolResult` 字段 / 内容块 | 官方文档状态 | 实情与约束 |
| :--- | :--- | :--- |
| `TextContent` | **明确支持（唯一文档化载体）** | 官方示例统一要求将返回数据（含列表与对象）手动序列化（如 `json.dumps()`）放入 `TextContent` 返回（[MCP connected app integration standards](https://developers.google.com/connected-apps/mcp/server-optimization)）。 |
| `structuredContent` | **明确不支持（临时限制）** | 官方原文注明 `structuredContent` 在 Connected Apps Platform 尚未支持，必须退回 `TextContent`（[MCP connected app integration standards](https://developers.google.com/connected-apps/mcp/server-optimization)）。 |
| `ImageContent` / `AudioContent` | **完全未提及** | `developers.google.com/connected-apps`、[Gemini 自定义应用帮助](https://support.google.com/gemini/answer/17209137?hl=en&co=GENIE.Platform%3DDesktop) 与 [Gemini Enterprise 自定义 MCP 文档](https://docs.cloud.google.com/gemini/enterprise/docs/connectors/custom-mcp-server/set-up-custom-mcp-server) 均未记录支持在 `tools/call` 中返回图像或音频块。 |
| `EmbeddedResource` / `ResourceLink` | **工具返回中未提及** | 未纳入 `tools/call` 返回支持范围（`EmbeddedResource` 仅在 MCP Apps 规范中作为 `ui/download-file` 参数类型出现）。 |

### 1.2 社区与 Google 生态同类实测证据

- **Gemini 网页版自定义 MCP 压平响应与丢弃非文本块**：[wonderwhy-er/DesktopCommanderMCP#867](https://github.com/wonderwhy-er/DesktopCommanderMCP/issues/867)（2026-10-15，Google AI Pro 网页版 Task 模式）报告了与本次实测完全一致的机制——Gemini 网页版连接器会将 MCP 工具返回值压平为单个 `{"result": "..."}` 字符串，静默丢弃非文本块与多段主体内容；同一 MCP 服务端与隧道在 `claude.ai` 上可正常返回完整内容。
- **Google 旗下 MCP 客户端的同类实现模式**：
  - [google/adk-go#1391](https://github.com/google/adk-go/issues/1391)（2026-08-23）：`mcptoolset` 遍历 `res.Content` 时硬编码仅保留 `*mcp.TextContent`（非文本直接 `continue` 静默丢弃，包括 `ImageContent`、`AudioContent`、`EmbeddedResource`、`ResourceLink`），纯非文本返回甚至触发 `no text content in tool response` 报错（后续由 PR `#1401` 修复）。
  - [google/adk-python#8118](https://github.com/google/adk-python/issues/8118)（2026-11-12）：`McpTool` 将 `ImageContent` 转为普通字典文本传给模型，导致模型收到巨型 base64 字符串而非图像 part（[Reddit r/mcp 讨论](https://www.reddit.com/r/mcp/comments/1ntd441/are_image_responses_in_mcp_tools_supported_by/) 亦有相同反馈）。
  - [masachika-kamada/mcp-image-reader](https://github.com/masachika-kamada/mcp-image-reader) README 直接将 Gemini 标为 `❌ Not working`，而 [VATBuild Gemini 集成文档](https://vatbuild.com/docs/gemini-integration) 亦提醒图片检查仅在宿主支持 MCP `ImageContent` 时可用。
- **尚未公布官方修复时间表**：截至 2026-11-30，在 Google Connected Apps 文档与 [Google AI Developers Forum](https://discuss.ai.google.dev/t/gemini-spark-custom-mcp-oauth-stops-after-302-callback-and-never-calls-token/177327) 中均未查到 Google 工程师针对 Gemini 网页版支持 `ImageContent` 的公开 roadmap 或 ETA。

---

## 2. 全部替代技术路径评估（能否让 Gemini 网页版模型“看到像素”）

| 替代方案 | 能否让 Gemini 网页版视觉模型看图 | 一手规范与实测依据 |
| :--- | :--- | :--- |
| **1. 调整 `content` 顺序（`[ImageContent, TextContent]`）或仅返回 `[ImageContent]`** | ❌ **无效（甚至更差）** | Gemini 网页版与同类 Google MCP 网关按类型过滤/压平非文本块，与数组顺序无关（[DesktopCommanderMCP#867](https://github.com/wonderwhy-er/DesktopCommanderMCP/issues/867)、[google/adk-go#1391](https://github.com/google/adk-go/issues/1391)）；且若把 `ImageContent` 放 `content[0]` 或去掉 `TextContent`，还会导致只读 `content[0].text` 的弱客户端崩溃（如 [bytedance/trae-agent#508](https://github.com/bytedance/trae-agent/issues/508)）或返回空结果 `{"result": ""}`。行业通用最佳实践仍是 `[TextContent, ImageContent]`（[Cursor Origin MCP 文档](https://cursor.com/docs/api/origin/mcp)）。 |
| **2. 改用 `structuredContent`** | ❌ **官方明确不支持** | Connected Apps Platform 明确标注 `structuredContent` 暂不支持（[MCP connected app integration standards](https://developers.google.com/connected-apps/mcp/server-optimization)）；且在 Claude Code 中同时返回 `structuredContent` 与 `ImageContent` 反而会触发覆盖 Bug（[anthropics/claude-code#31208](https://github.com/anthropics/claude-code/issues/31208)）。 |
| **3. 改用 `EmbeddedResource`（`resource` + `blob`）或 `ResourceLink`** | ❌ **不支持视觉注入** | MCP 规范（[Tools 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)、[discussions#90](https://github.com/modelcontextprotocol/modelcontextprotocol/discussions/90)）不要求客户端将资源指针或二进制 blob 自动注入视觉上下文；Connected Apps 未列为支持项，Claude.ai Web 亦仅将 `ResourceLink` 展平为纯文本（[Claude Code 自定义工具文档](https://code.claude.com/docs/en/agent-sdk/custom-tools)）。 |
| **4. 改用 MCP Apps（`ui://` HTML + `<img>`）** | ❌ **仅给人类看，模型看不到像素** | 根据 [SEP-1865: MCP Apps Specification](https://github.com/modelcontextprotocol/ext-apps/blob/main/specification/draft/apps.mdx) 与 [Devs guide to MCP Apps in Gemini](https://cloud.google.com/blog/topics/developers-practitioners/devs-guide-to-mcp-apps-in-gemini)（2026-10-19），`ui://` 渲染在跨源沙箱 `iframe` 中，宿主与模型均无权访问其 DOM 或渲染像素（截图 API 已被推迟到 MVP 之外）；且 Google Connected Apps 在工具同步阶段静态预抓取 `ui://` 资源并施加严格 CSP，不适合动态内联本地文件（[MCP connected app integration standards](https://developers.google.com/connected-apps/mcp/server-optimization)）。 |
| **5. 在 `TextContent` 中返回隧道公网临时 HTTPS 图片 URL** | ❌ **模型无法自主抓图看像素** | 虽然 Gemini API / Vertex AI 侧存在 [URL context 工具](https://aistudio.google.com/docs/url-context)，但消费级 Gemini 网页版（`gemini.google.com`）并不允许模型自主抓取 MCP 文本返回值中的任意外部图片直链做视觉理解；官方网页端看图入口仍限定为用户手动上传/拖拽/粘贴、Google Drive 附件或 Chrome 侧边栏（[Attach & analyze files in Gemini Apps](https://support.google.com/gemini/answer/14903178?hl=en&co=GENIE.Platform%3DDesktop)）。在 [google-gemini/gemini-cli#2136](https://github.com/google-gemini/gemini-cli/issues/2136) 中已有开发者实测，仅给图片 URL 时模型会凭空猜测编造画面。 |

> 补充说明：若在开发者自建的 **Gemini API（Gemini 3+ Function Calling）** 链路中，`function_result` 已原生支持传入 `type: "image"`（`image/png` / `image/jpeg` / `image/webp`）多模态块（[Function calling with the Gemini API](https://aistudio.google.com/docs/function-calling)），但这属于 API 自建 Agent 能力，不适用于 `gemini.google.com` 消费级网页版连接器。另外，开发者可通过 [Gemini Apps Developer Mode](https://developers.google.com/connected-apps/mcp/dev-mode/usage)（`gemini.google.com/devmode`）的 `Event Log` 直接观测连接器发出的 `tools/call` 与收到的原始 JSON-RPC 载荷。

---

## 3. 跨连接器 / 客户端 `ImageContent` 支持现状对照（截至 2026-11-30）

| 客户端 / 连接器 | MCP `ImageContent` 视觉模型可见性 | 关键约束与已知问题 | 来源 |
| :--- | :--- | :--- | :--- |
| **Gemini 网页版（Custom Connected Apps）** | ❌ **静默丢弃（本机实测确认）** | 仅将 `TextContent` 压平为 `{"result": "..."}`；官方文档未覆盖 `ImageContent`，`structuredContent` 亦暂不支持 | [Connected Apps 标准](https://developers.google.com/connected-apps/mcp/server-optimization)、[DesktopCommanderMCP#867](https://github.com/wonderwhy-er/DesktopCommanderMCP/issues/867)、本机实测 |
| **Claude.ai Web Remote Connector** | ✅ **打字聊天支持** / ❌ **语音模式失效** | 2026-11-23 实测确认网页/桌面/iOS 打字模式下 `[TextContent, ImageContent]`（59–398 KB PNG）可被视觉模型准确识别；语音模式会丢弃 | [anthropics/claude-ai-mcp#1352](https://github.com/anthropics/claude-ai-mcp/issues/1352) |
| **ChatGPT 自定义 MCP 连接器** | ⚠️ **不稳定** | 存在忽略 `content[]` 图片或偏好 `structuredContent` + URL 的历史兼容缺陷，2026 年虽有修复但实测表现仍不一致 | [strato-space/media-gen-mcp](https://github.com/strato-space/media-gen-mcp)、[OpenAI Plugins Reference](https://developers.openai.com/plugins/reference) |
| **Gemini CLI** | ✅ **支持** | 2025-08 至 2026-02 修复多模态转换后，2026-03 跨客户端实测确认可用 | [google-gemini/gemini-cli#2136](https://github.com/google-gemini/gemini-cli/issues/2136)、[claude-code#31208](https://github.com/anthropics/claude-code/issues/31208) |
| **Claude Code** | ✅ **支持（禁 `structuredContent`）** | 要求裸 base64；若同时附带 `structuredContent` 会被展平为 base64 文本，须避免附带 `structuredContent` | [Claude Code 文档](https://code.claude.com/docs/en/agent-sdk/custom-tools)、[anthropics/claude-code#31208](https://github.com/anthropics/claude-code/issues/31208) |
| **Cursor** | ✅ **模型可读（UI 渲染曾回归）** | 视觉模型可接收并理解 `ImageContent`，2026-08 论坛报告聊天界面内联渲染存在回归 | [Cursor Forum #168824](https://forum.cursor.com/t/regression-mcp-tool-image-content-no-longer-renders-in-agent-chat-model-receives-it-ui-does-not/168824) |

---

## 4. 对 `nexus-mcp` 的决策建议

1. **实测门禁已发挥价值**：阶段 1 最小透传实测提前证实了 Gemini 网页版连接器的平台硬限制，避免在假设“Gemini 网页版能看 `ImageContent`”的前提下盲目投入。
2. **Gemini 网页版场景下的现实边界**：在 Google Connected Apps Platform 正式支持工具返回 `ImageContent` 之前，如果用户在 Gemini 网页版中需要让模型直接看本地图片，目前只能通过 **手动拖入对话** 或 **经 Google Drive 挂载**（[Attach & analyze files in Gemini Apps](https://support.google.com/gemini/answer/14903178?hl=en&co=GENIE.Platform%3DDesktop)）。
3. **`nexus-mcp` 代码层面的三个清晰选项**：
   - **选项 A（完整交付通用 MCP 能力）**：继续完成 02、03 号票（解码校验 + 防炸弹 + EXIF + GIF 转 PNG + 2048px / 2 MiB 缩放），使 `nexus-mcp` 对 Claude.ai Web、Claude Code、Gemini CLI、Cursor 开箱即用，并等 Gemini 网页版未来补齐 `ImageContent` 后自动生效。
   - **选项 B（仅保留 01 号票轻量透传，冻结 02 / 03）**：零新增 Rust crate 依赖，保留当前已通过全量 CI 与双轴审查的轻量实现，待 Gemini 网页版放开后再重启 02 / 03。
   - **选项 C（回滚 01 号票改动）**：回到基线 `4a82e9d78074866f1c1346ed9f652ed0a314d7e3`，仅保留本调研笔记与 ADR 记录结论。
