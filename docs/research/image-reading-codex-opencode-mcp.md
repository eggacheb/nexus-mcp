# Nexus MCP 图片读取调研：现状、Codex / OpenCode 实现与 MCP 协议兼容性

- 调研日期：2026-11-30
- 调研范围：
  1. `nexus-mcp` 当前 `read` 链路实测与源码核查
  2. `cankaoproject/codex` 本地读图实现（只读源码分析）
  3. `cankaoproject/opencode` 本地读图实现（只读源码分析）
  4. MCP 官方规范（`2026-07-28`）、TypeScript SDK 与主流客户端对 `ImageContent` 的支持与限制

---

## 1. `nexus-mcp` 现状核查

实测调用 `read(path="示例图片.png")` 直接失败，返回：

> `文件包含 NUL 字节，疑似二进制文件，read 只支持 UTF-8 文本: D:\code\Nexus\示例图片.png`

对应源码现状：

- **执行层（Rust）**：`nexus-mcp/crates/executor/src/fs_ops.rs:92-119` 的 `read_utf8_text_file` 统一先检查 `bytes.contains(&0)` 拦截二进制文件，再做 `String::from_utf8` 解码；`run_read` 仅分流 `File`（纯 UTF-8 文本）与 `Dir`（目录列表）。
- **协议层（TypeScript）**：`nexus-mcp/src/tools.ts:51-63` 将所有工具返回类型固定为 `TextResult = { content: Array<{ type: "text"; text: string }>; isError?: boolean }`，不支持 `image` 内容块。
- **已有基础依赖**：
  - 协议层 `nexus-mcp/package.json:27` 已依赖 `@modelcontextprotocol/sdk: ^1.32.2`（支持 `CallToolResult` 返回 `ImageContent`）。
  - 执行层 `nexus-mcp/crates/executor/Cargo.toml:14` 已依赖 `base64 = "0.22"`，目前无图像解码/缩放 crate。

---

## 2. Codex vs OpenCode 本地读图实现对比

| 维度 | `cankaoproject/codex`（Rust） | `cankaoproject/opencode`（TypeScript / Bun） |
| :--- | :--- | :--- |
| **工具形态** | 独立内置工具 `view_image`（`codex-rs/core/src/tools/handlers/view_image.rs:39-94`），支持并行调用 | 整合进现有 `read` 工具（`packages/core/src/tool/plugin/read.ts:18-46`），不新增独立工具 |
| **参数 Schema** | 必填 `path`；条件暴露 `detail`（`"high" \| "original"`，默认因 `UnifiedImageBudget` 隐藏）与 `environment_id`（`view_image_spec.rs:10-40`） | 复用 `read` 的 `path`、`offset?`、`limit?`（`read.ts:19-28`） |
| **格式检测方式** | 纯字节内容嗅探 + 解码库（`image::guess_format` / `ImageReader::with_guessed_format`），不以扩展名决定能否读取（`utils/image/src/lib.rs:215-219`, `sanitizer.rs:39-53`） | 纯魔数（magic bytes）嗅探（`packages/core/src/mime.ts:7-45`），先读前 256 KB 判定，不看扩展名 |
| **支持格式** | **PNG、JPEG、WebP、GIF**（GIF 始终重编码为 PNG，因上游 API 不支持动图 GIF，`lib.rs:439-446`）；不支持 BMP/TIFF/AVIF/HEIC/SVG/PDF | 白名单 `MEDIA_MIMES`：**PNG、JPEG、GIF、WebP、PDF**（`read-filesystem.ts:21`）；BMP/AVIF/HEIC 落入 NUL 二进制拦截 |
| **SVG 处理** | 传给 `view_image` 直接报不支持 | 不在 `MEDIA_MIMES` 且无 NUL 字节，**直接当作 UTF-8 文本按行返回 `<svg>` 源码** |
| **PDF 处理** | 无支持，直接报错 | 纳入 `read` 媒体白名单，以 `application/pdf` 附件流转（依赖下游模型协议支持） |
| **读入大小上限** | Legacy `1 GiB`（`lib.rs:31`）；实验性 Sanitizer `79 MiB` + `10,240,000` 像素防炸弹（`sanitizer.rs:23, 30`） | 硬上限 **`20 MiB`**（`MAX_MEDIA_INGEST_BYTES`，`read-filesystem.ts:14, 136-137`），超限直接失败不读全文件 |
| **缩放与压缩** | Rust `image = "=0.25.9"` + `png` + `moxcms`：`high` 档 `2048px / 2500 patches`，`original` 档 `6000px / 10000 patches`（`FilterType::Triangle`）；Legacy 未超限时 PNG/JPEG/WebP 零重编码透传（`lib.rs:86-94, 240-249, 375-437`） | `@silvia-odwyer/photon-node`（WASM 跑在空闲 10s 自动销毁的 `worker_threads`）：默认 `maxWidth/maxHeight: 2000`、`maxBase64Bytes: 5 MiB`；按 `0.75` 倍递减 + Lanczos3 缩放，透明图/小 PNG 保 PNG，不透明大图转 JPEG `[80, 70, 55, 40]`（`image.ts:89-94`, `photon-normalize.ts:29-148`） |
| **返回与传输** | `FunctionCallOutputContentItem::InputImage`（支持内联 base64 data URL 或经 `AttachmentStore` 上传转 `file_id`）；日志脱敏仅打印字节数（`view_image.rs:247-272`） | `read` 返回 `[TextContent, FileContent(data:...;base64,...)]`，经 `Tool.executeTool` 统一缩放后按 Provider 降级（Anthropic/OpenAI Responses/Gemini 3 内联在 tool result；OpenAI Chat/Gemini 2.5 追加 `role: "user"` 消息）；会话多图累计超 25 MiB 时从最旧图裁剪至 15 MiB（`model-request.ts:50-53, 223-251`） |
| **错误处理** | 工具阶段统一拦截损坏/超限/不支持格式，返回 `unable to process image: invalid or unsupported image data`；历史准备阶段降级为文本占位符（`view_image.rs:175-210`, `image_preparation.rs:40-46`） | 超 20 MiB 报错 `Media exceeds 20971520 byte ingestion limit`；缩放失败或解码损坏不中断工具调用，剔除图片并追加 `[N image(s) omitted: ...]`（`tool.ts:150-164`） |

---

## 3. MCP 官方规范与主流客户端 `ImageContent` 支持情况

### 3.1 协议与 SDK 规范

- **MCP `2026-07-28` 规范**（[Tools - Model Context Protocol](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)）：`CallToolResult.content` 原生支持混合 `ImageContent` 与 `TextContent`：
  ```json
  {
    "content": [
      { "type": "image", "data": "<裸 base64，禁止 data:...;base64, 前缀>", "mimeType": "image/png" },
      { "type": "text", "text": "[图片 示例图片.png | image/png | ...]" }
    ]
  }
  ```
- **TypeScript SDK**：官方示例使用 `Buffer.toString("base64")` 产出裸 base64，禁止带 Data URL 前缀（[typescript-sdk/docs/servers/tools.md](https://github.com/modelcontextprotocol/typescript-sdk/blob/main/docs/servers/tools.md)）。协议层对 `ImageContent.data` 无硬性字节上限，但 Streamable HTTP 传输层默认限制入参请求体为 4 MiB（[python-sdk#2557](https://github.com/modelcontextprotocol/python-sdk/issues/2557)）。
- **PDF 与 SVG 的协议边界**：
  - MCP 没有独立的 `FileContent`（[discussions#1197](https://github.com/modelcontextprotocol/modelcontextprotocol/discussions/1197)）；`application/pdf` 不能放进 `ImageContent`，只能放 `EmbeddedResource`（`blob`）或 `ResourceLink`（[Resources - Model Context Protocol](https://modelcontextprotocol.io/specification/2026-07-28/server/resources)），但客户端是否将其送入模型上下文无统一保证（[discussions#90](https://github.com/modelcontextprotocol/modelcontextprotocol/discussions/90)）。
  - 主流视觉模型 API 均**不支持 `image/svg+xml`** 作为图像输入（[Gemini API Image](https://ai.google.dev/gemini-api/docs/image-understanding)，[Claude Vision](https://platform.claude.com/docs/en/build-with-claude/vision)）。

### 3.2 主流客户端实测与文档支持情况

| 客户端 / 连接器 | `ImageContent` 传给视觉模型 | 关键限制与已知坑 | 来源 |
| :--- | :--- | :--- | :--- |
| **Google Gemini Web（Connected Apps）** | **官方文档未明确说明（需实测验证）** | 支持至 MCP `2025-11-25` Streamable HTTP；公开文档重点覆盖 `TextContent` 与 `MCP Apps`（`ui://` HTML，单资源 ≤ 15 MB），未明确记录 `ImageContent` 是否注入视觉模型 | [Connected Apps](https://developers.google.com/connected-apps)、[Server Optimization](https://developers.google.com/connected-apps/mcp/server-optimization) |
| **Gemini CLI** | **支持**（转为 `inlineData`） | 底层 Gemini API 单次请求 `inlineData` 总上限 **20 MB**；支持 `png`/`jpeg`/`webp`/`heic`/`heif`，不支持 `svg+xml` | [geminicli.com](https://geminicli.com/docs/tools/mcp-server/)、[gemini-cli#2136](https://github.com/google-gemini/gemini-cli/issues/2136)、[Gemini API Image](https://ai.google.dev/gemini-api/docs/image-understanding) |
| **Claude Code** | **支持**（stdio 与 remote 均稳定） | 底层 Claude API 单图 ≤ 10 MB（base64 后），标准层长边 1,568 px | [claude-ai-mcp#238](https://github.com/anthropics/claude-ai-mcp/issues/238)、[Claude Vision](https://platform.claude.com/docs/en/build-with-claude/vision) |
| **Claude Desktop / claude.ai Web** | **不稳定**（本地 stdio 通常可行；Remote Connector / Voice mode 存在静默丢图 bug） | Claude Desktop 实测有 **1 MB 硬限制**（需压缩到原始 ≤ ~700 KB）；混合 `ResourceLink` 历史版本有校验 bug，最稳妥组合为 `[ImageContent, TextContent]` | [claude-ai-mcp#238](https://github.com/anthropics/claude-ai-mcp/issues/238)、[claude-ai-mcp#1352](https://github.com/anthropics/claude-ai-mcp/issues/1352)、[discussions#1204](https://github.com/modelcontextprotocol/modelcontextprotocol/discussions/1204)、[modelcontextprotocol#1638](https://github.com/modelcontextprotocol/modelcontextprotocol/issues/1638) |
| **Cursor** | **支持**（v0.49+ 支持且 Chat 内联渲染） | 遵循所选底层模型格式限制；未公开固定 MCP 字节上限 | [Cursor Forum #83021](https://forum.cursor.com/t/images-in-mcp-how-to-do-it/83021)、[Origin MCP Docs](https://cursor.com/docs/api/origin/mcp) |

---

## 4. 对 `nexus-mcp` 的核心启示

1. **论文看图场景强相关，技术可行且改动面可控**：执行层已有 `base64` crate，协议层 `@modelcontextprotocol/sdk` 已原生支持 `ImageContent`。
2. **第一风险点是 Gemini 网页版连接器实测**：由于 Connected Apps 文档未明示 `ImageContent` 行为，落地前应先用最小改动实测 Gemini 网页版连接器是否真能看到 `ImageContent` 像素，避免投入完整缩放管线后才发现连接器静默丢图。
3. **跨客户端安全尺寸甜点**：兼顾论文图表文字清晰度、隧道传输耗时、IPC 单行 JSON 体积与 Claude Desktop 1 MB 硬限，理想目标是支持 `PNG / JPEG / WebP / GIF`（GIF 静帧转 PNG）、SVG 继续走文本读取、长边限制在 `1568px–2048px`、base64 体积控制在 `≤ 1–5 MiB` 可调范围内。
4. **PDF 不宜塞进 `ImageContent`**：MCP 规范不支持用 `ImageContent` 传 PDF，客户端对 `EmbeddedResource` PDF blob 的支持也无保障；论文读 PDF 更适合单独考虑文本提取或按页转图。
