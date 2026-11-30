# `read` 工具扩展位图读取与执行层有界缩放

Status: superseded by ADR-0016

> **归档说明（2026-11-30）**：01 号票最小透传切片经 TDD、双轴审查与本机热切换后，在 Gemini 网页版**连接器**实测（`示例图片2.png` 920 KiB、`示例图片.png` 1.6 MiB 与 `70 B` 1×1 PNG）确认 Gemini 网页版无条件静默丢弃 MCP `ImageContent`（仅将 `TextContent` 压平传给模型）；进一步一手调研（见 `docs/research/gemini-web-mcp-image-content.md`）确认属 Google Connected Apps Platform 平台级限制且无协议级绕过方案。01 号票代码已回滚至基线并重新热切换，本 ADR 与 `.scratch/read-image-support/` 规格与任务票一并归档，待 Google Connected Apps 正式支持 `ImageContent` 后再重启。

将本地图片读取整合进现有 `read` 工具（保持**协议层**「9 个稳定工具」精简面），由**执行层**按字节魔数（magic bytes）识别位图并引入纯 Rust `image` crate 完成有界缩放与重编码，最终以 MCP 标准 `[TextContent, ImageContent]`（裸 base64）返回给**连接器**。明确将 `application/pdf` 与 `image/svg+xml` 排除在图片媒体通道之外：SVG 维持现有 UTF-8 文本源码读取，PDF 不走 `ImageContent`。

## Considered Options

- **新增独立 `view_image` 工具（Codex 风格）**：参数 schema 更纯净，但会把稳定工具数扩至 10 个，并打破 `read` 统一读取文件与目录的心智；整合进 `read` 并在图片模式下静默忽略通过 schema 校验的 `offset`/`limit`（首行元信息注明）对 AI 调用成本更低。
- **不引入图像解码依赖、仅设体积上限原样透传**：二进制零增量，但高 DPI 论文图表常超过 2–10 MiB，频繁报错让 AI 改走 `bash` 手动压缩体验较差。
- **将 PDF 纳入 `read` 媒体白名单（OpenCode 风格）**：MCP 规范不支持通过 `ImageContent` 传 `application/pdf`，`EmbeddedResource` 的二进制 PDF 在主流**连接器**缺乏一致的视觉/文档注入保障，容易静默丢弃。

## Consequences

- **三层硬上限与转码规则（内置常量，一期不暴露 `config.json` 与面板控件）**：先读文件头做位图魔数嗅探，命中位图后再施加读入硬上限 `20 MiB`（不误伤大文本文件）；解码前像素防炸弹上限 `40,000,000` 像素；输出目标为长边 `≤ 2048 px` 且 base64 `≤ 2 MiB`。通过解码完整性校验且未超限、无非默认 EXIF 旋转的 PNG / JPEG / WebP 零重编码原样透传；带非默认 EXIF 方向标记（`Orientation ≠ 1`）的 JPEG 自动旋转/翻转像素并按默认 JPEG 质量重编码；GIF 统一取首帧转 PNG；超限时按 `0.75` 倍递减等比缩放（存在实际透明像素保 PNG，不透明图依次尝试 JPEG quality `85 → 70 → 55`）；损坏图片直接返回明确解码错误。
- **依赖与打包影响**：`nexus-executor` 仅引入纯 Rust `image` crate（`>= 0.25.8`，关闭默认特性，仅启用 `png` / `jpeg` / `webp` / `gif`），无外部 C/WASM 运行时依赖，保持 Windows 与 macOS 单二进制分发约束；解码过程须用 `catch_unwind` 与解码器内存限额防护，避免畸形图片挂死 IPC；**服务日志**严格脱敏，仅记录元信息（`kind`、`mime`、`bytes`、`dimensions`、`resized`），绝不记录 base64 数据。
- **验证门禁**：因 Google Connected Apps 公开文档未明确说明 Gemini 网页版**连接器**对 `ImageContent` 的处理行为，实施阶段须先完成最小 `ImageContent` 透传实测（验证 Gemini 网页版能看到本地 PNG 画面），再推进完整缩放与压缩管线。
