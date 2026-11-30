# `read` 工具位图读取支持规格

Status: archived (deferred)

> **归档结论（2026-11-30）**：01 号票最小透传门禁实测未通过——Gemini 网页版**连接器**无条件静默丢弃 MCP `ImageContent`（连 `70 B` 1×1 PNG 亦仅保留 `TextContent` 首行）。经联网调研确认系 Google Connected Apps Platform 平台级限制且无协议级绕过方案（详见 `docs/research/gemini-web-mcp-image-content.md`）。01 号票代码已回滚并重新热切换，01/02/03 票与 `docs/adr/0015-read-image-support.md` 一并归档，待上游连接器支持 `ImageContent` 后重启。

## Problem Statement

当前 `nexus-mcp` 的 `read` 工具仅支持 UTF-8 文本文件与目录列表。用户在写作论文或排查视觉效果时，经常需要云端 AI 直接查看**沙箱根**内的实验曲线图、架构图、截图或公式渲染图（例如根目录下的 `示例图片.png`），但调用 `read` 会被**执行层**的 NUL 字节检测直接按二进制文件拒绝，**协议层**的工具返回结构也仅支持纯文本内容块，导致用户只能反复手动拖拽上传图片，打断工作流。

## Solution

将常见位图读取能力直接整合进现有 `read` 工具，维持「9 个稳定工具」的极简接口面：

- **执行层**在打开**沙箱根**内的常规文件后，先读取文件头做位图魔数嗅探以识别受支持的位图格式（PNG / JPEG / WebP / GIF），仅对命中的位图施加读入体积、像素数与输出体积上限，对符合条件的小图零重编码原样透传、对大图自动等比缩放与重编码，并输出裸 base64 数据与图片元信息。
- **协议层**将图片结果封装为 MCP 标准的 `[TextContent, ImageContent]` 内容块返回给**连接器**（首行紧凑文本元信息 + 裸 base64 图片块），并在**服务日志**中严格脱敏，绝不输出 base64 数据。
- 实施时先以最小 `ImageContent` 透传验证作为第一道门禁，直接拿真实图片实测 Gemini 网页版**连接器**能否将图片传给视觉模型，确认链路通畅后再补齐完整的缩放与压缩管线。

## User Stories

1. 作为在本地仓库写论文或做研发的使用者，我想直接让 AI 用 `read` 读取**沙箱根**内的 PNG / JPEG / WebP / GIF 图片，以便 AI 能直接看到实验图表、截图与示意图，无需我手动上传。
2. 作为使用者，我想在文件扩展名缺失或与实际格式不符时，只要文件字节头是受支持的位图就能被正确识别，以便不因命名问题导致读取失败。
3. 作为写论文的使用者，我想让 AI 直接读取 2–10 MiB 的高 DPI 导出图而不用手动压缩，以便在保证坐标轴与小字清晰度的同时，不因体积过大触发传输超时或**连接器**限制。
4. 作为使用者，我想让原本已经足够小的 PNG / JPEG / WebP（且无非默认 EXIF 旋转）原样零重编码透传，以便保持最高画质并减少不必要的 CPU 开销。
5. 作为使用者，我想让带有 EXIF 旋转标记的 JPEG 自动按 EXIF 方向校正像素，以便 AI 看到正向画面。
6. 作为使用者，我想让动图或静图 GIF 在读取时自动取首帧转为 PNG，以便兼容不接受动图 GIF 的上游视觉模型。
7. 作为使用者，我想让 AI 在读取 SVG 文件时继续按带行号的 UTF-8 文本源码返回，以便 AI 直接阅读和修改矢量图源码。
8. 作为使用者，我想在 AI 习惯性携带合法 `offset` 或 `limit` 参数调用 `read` 读取图片时，工具能够静默忽略这两个分页参数并在返回元信息中注明，以便避免无意义的报错往返。
9. 作为使用者，我想在 AI 读取到被缩放或转码的图片时，从伴随的文本元信息里看到原尺寸/原格式与输出尺寸/输出格式，以便模型知道画面经过缩放并正确解读细节。
10. 作为服务维护者，我想在遇到超大图片（> 20 MiB）、超高像素图片炸弹（> 40,000,000 像素）或损坏图片时，**执行层**能安全拦截并返回可读错误，以便防止内存暴涨或进程崩溃，同时不影响超过 20 MiB 的普通大文本文件分页读取。
11. 作为服务维护者，我想确保**服务日志**只记录图片元信息（类型、MIME、字节数、分辨率、是否缩放）而绝不记录 base64 负载，以便避免日志文件被海量编码字符串撑爆。
12. 作为使用者，我想先在真实 Gemini 网页版**连接器**上验证最小 `ImageContent` 透传链路可用，再投入完整的缩放与压缩实现，以便尽早确认云端**连接器**不会静默丢图。

## Implementation Decisions

依据 `docs/adr/0015-read-image-support.md` 与 `docs/research/image-reading-codex-opencode-mcp.md`，已拍板的核心设计如下：

1. **工具形态与参数契约**
   - 不新增独立读图工具，复用现有 `read` 工具及其输入 schema（`path`、`offset?`、`limit?`），维持 9 个稳定工具定位。
   - 更新 `read` 的工具描述与**面板**工具摘要，明确其支持文本文件、目录与常见位图。
   - 保持现有**沙箱根**双道校验不变（越界路径与逃逸符号链接一律拒绝）。
   - 仅对通过现有 Zod 严格输入校验的合法 `offset` 与 `limit`（如 `offset: 1`、`offset: -10`、`limit: 100`）在图片分支静默忽略，并在文本元信息首行注明（`已忽略 offset/limit`）；非法参数（如 `offset=0`、`limit=0`）仍按现有 schema 原样拒绝。

2. **文件类型分流与魔数嗅探（先嗅探后限大小）**
   - 在**执行层**打开**沙箱根**内常规文件后，**先仅读取文件头前 12–16 字节做位图魔数嗅探**（不依赖文件扩展名）：
     - **PNG / JPEG / WebP / GIF**：命中位图魔数，进入图片处理分支，随后再校验 `20 MiB` 读入硬上限。
     - **SVG（`image/svg+xml`）**：不命中位图魔数且为无 NUL 字节的 UTF-8 文本，继续走现有文本读取分支按行返回源码。
     - **PDF、大文本与其他文件**：未命中位图魔数，直接走原有文本分页 / NUL 字节二进制拦截逻辑，**不受图片 `20 MiB` 上限影响**。

3. **执行层三层硬上限与缩放压缩管线（内置常量，一期不暴露配置）**
   - 引入纯 Rust `image` crate（最低版本 `>= 0.25.8`，推荐 `0.25.9` 以获得原生 `ImageDecoder::orientation()` 与 `DynamicImage::apply_orientation()`；关闭默认特性，仅启用 `png`、`jpeg`、`webp`、`gif` 特性，零外部 C/WASM 运行时依赖），复用现有 `base64 = "0.22"`，独立于文本的 `maxOutputBytes`（64 KiB）。
   - 解码过程须显式收紧解码器 `Limits` 并用 `std::panic::catch_unwind` 包裹，防止畸形元数据 OOM 或解码器 panic 导致执行层 IPC 挂死。
   - **第一层（读入硬上限）**：命中位图魔数后检查文件元信息大小，超过 `20 MiB` 时直接拒绝，不读入全部字节。
   - **第二层（防像素炸弹）**：通过解码器先读取尺寸头信息，总像素数（`width * height`）超过 `40,000,000` 像素时在分配像素缓冲前直接拒绝。
   - **第三层（校验、EXIF、GIF 与输出缩放策略）**：
     - 输出目标：长边 `≤ 2048 px` 且 base64 编码后体积 `≤ 2 MiB`（`2 * 1024 * 1024` 字节）。
     - **零重编码透传**：PNG / JPEG / WebP 均须先完成解码完整性校验（拦截头合法但主体截断的损坏图）；校验通过且尺寸、base64 体积均未超限、JPEG 无非默认 EXIF 旋转标记时，跳过重编码直接原样透传原始字节。
     - **JPEG EXIF 方向自动校正**：对带有非默认 EXIF 方向标记（`Orientation ≠ 1`）的 JPEG，解码后自动按 EXIF 方向旋转/翻转像素，未超限时按默认 JPEG quality `85` 重编码输出；纯 EXIF 旋转记为 `resized: false`，且 `original_width`/`original_height` 记录 EXIF 校正后的视觉基准尺寸，避免误报缩放。
     - **GIF 统一转 PNG**：GIF（含多帧动图）一律取首帧重编码为 `image/png`；若该首帧超限进入缩放压缩且不含实际透明像素，允许按不透明图策略压缩为 `image/jpeg`（元信息标注 `image/gif → image/jpeg`）。
     - **超限缩放与阶梯压缩**：先将尺寸钳位至长边 `≤ 2048 px` 作为第 0 档，每档先执行编码尝试，仍超 `2 MiB` base64 时按 `0.75` 倍递减等比缩放进入下一档，最多尝试 `16` 档或长边低于 `64 px` 时停止并返回可读超限错误。
     - **透明通道判定与编码顺序**：通过扫描像素实际 Alpha 值是否存在 `< 255` 判定有效透明通道（不以色彩模式 `has_alpha()` 替代，避免全不透明 RGBA8 截图被困在 PNG）；含有效透明像素的图像仅尝试 `image/png`，不透明图依次尝试 `image/jpeg` quality `85 → 70 → 55`。
     - **损坏图片**：魔数命中但解码失败时，返回明确的损坏/解码失败错误，不回落为乱码文本。

4. **IPC 与 MCP 返回结构**
   - **执行层** → **协议层**（stdio 单行 JSON，统一 snake_case）：`read` 响应扩展 `ReadImageSuccess` 分支，固定字段契约：
     - `kind: "image"`、`data`（裸 base64，无 `data:...;base64,` 前缀）、`mime_type`、`bytes`（输出原始字节数）
     - 阶段 2/3 补齐可选元信息：`original_bytes?`、`width?`、`height?`、`original_width?`、`original_height?`、`resized?`（布尔值，协议层展示缩放提示的唯一依据）、`transcoded?`、`original_mime_type?`
   - **协议层**扩展工具返回类型与 `beginTool()`（新增支持混合内容块的成功返回方法，确保不绕过 `tool.ok` 日志打点），图片成功时固定返回 `[TextContent, ImageContent]`：
     - `TextContent` 沿用现有首行方括号元信息风格，如 `[图片 示例图片.png | image/png | 1280x720 | 245 KiB]`（统一使用二进制 `B / KiB / MiB` 格式化）；若 `resized: true`、发生格式转换或忽略了 `offset`/`limit`，在同首行用中文分号追加说明。
     - `ImageContent` 为 `{ type: "image", data: "<裸 base64>", mimeType: "<输出 mime>" }`。
   - **服务日志**：`tool.ok` 仅记录 `kind: "image"`、`mime`、`bytes`、`dimensions`（无空格字符串如 `"1280x720"`）、`resized`（布尔值）等元信息字段，严格禁止将 base64 写入日志。

5. **分阶段落地与验证门禁**
   - **阶段 1（最小透传验证门禁）**：先打通「魔数嗅探 + `20 MiB` 读入上限 + 裸 base64 返回 `[TextContent, ImageContent]` + 日志脱敏」的最小垂直切片（过渡态暂不做解码校验/GIF 转 PNG/缩放），经本地**热切换**部署后，使用体积适中（`< 1 MiB`）的 `示例图片.png` 在 Gemini 网页版**连接器**实测，确认视觉模型能够准确识别画面内容。
   - **阶段 2（解码校验、防炸弹、EXIF 与 GIF 转 PNG）**：验证门禁通过后，引入 `image >= 0.25.8`，补齐解码校验、40M 像素防炸弹、`catch_unwind`、EXIF 自动旋转与 GIF 首帧转 PNG。
   - **阶段 3（有界缩放与阶梯压缩）**：补齐 `2048 px` / `2 MiB` base64 缩放压缩管线与完整元信息/日志标记。

## Testing Decisions

好测试只验证外部可观察行为（给定真实文件或请求，断言返回的 MCP 内容块、元信息文本、错误语义与日志脱敏），不绑定内部私有函数实现。全部复用项目既有公开缝隙：

1. **主缝隙（端到端 MCP 工具调用入口）**
   - 缝隙：通过 MCP 客户端调用 `client.callTool({ name: "read", arguments: { path, offset?, limit? } })`，贯通**协议层** → IPC → **执行层**完整链路。
   - 代码库先例：`tests/read-write.test.ts`（`connectStdio` / `callRead`，需同步扩展本地 `ToolResult` 类型支持 `ImageContent`）与 `tests/log.test.ts`（校验**服务日志**落盘与脱敏）。
   - 覆盖行为：PNG / JPEG / WebP / GIF 返回 `[TextContent, ImageContent]` 且 base64 解码还原为有效图片、不带 `data:` 前缀、首行元信息准确；合法 `offset`/`limit` 静默忽略并提示、非法 `offset=0` 仍被拒绝；SVG 仍按带行号文本返回；PDF 与普通二进制仍被拦截；**沙箱根**越界与逃逸符号链接被拒绝；**服务日志**记录元信息且不含 base64 内容。

2. **补充缝隙（执行层单行 JSON 协议入口）**
   - 缝隙：`crates/executor` 的 `handle_request_with_cancel` JSON 协议分发入口。
   - 代码库先例：`crates/executor/src/main_tests.rs`（`read_request_line` 系列测试）。
   - 覆盖行为：纯魔数识别（无扩展名或错误扩展名）；不误杀大文本文件；小图零重编码原样字节透传；GIF（含多帧）取首帧转 PNG；带非默认 EXIF 方向 JPEG 自动旋转校正；超 `2048 px` 长边或超 `2 MiB` base64 触发等比缩放；实际含透明像素的大 PNG 保留透明通道 vs 全不透明 RGBA8/RGB 大图转 JPEG 阶梯压缩；超过 `20 MiB` 读入上限拒绝；超过 `40,000,000` 像素头信息在分配前拒绝；损坏图片返回明确解码错误；超最大缩放档位返回可读超限错误。

3. **人工实测门禁（连接器验证）**
   - 在真实 Gemini 网页版**连接器**中执行 `read("示例图片.png")`（确认样本 `< 1 MiB`），人工确认模型回复准确描述了图片内容而非盲猜或空槽位。

## Out of Scope

- 不新增独立读图工具（如 `view_image`），也不改动其他 8 个工具。
- 不支持 `application/pdf` 的 `read` 媒体读取（不做 PDF 解析或分页转图）。
- 不支持 `image/svg+xml` 栅格化（SVG 维持 UTF-8 文本源码读取）。
- 不支持 BMP / TIFF / AVIF / HEIC / ICO 等非常见位图格式，也不支持音频或视频。
- 不暴露图片上限相关配置到 `config.json`，不改动**面板**设置表单。
- 不做跨轮次会话级图片总负载裁剪（由上游**连接器**/模型自行管理）。
- 不做远程 HTTP/HTTPS 图片抓取（仅限**沙箱根**内本地文件）。

## Further Notes

- **外部连接器风险**：Google Connected Apps 官方文档截至 2026-11-30 未明确说明 Gemini 网页版**连接器**对 MCP `ImageContent` 的处理策略，因此「阶段 1 最小透传实测」是硬性前置门禁；若实测发现 Gemini 网页版静默丢弃 `ImageContent`，需暂停阶段 2 并另行评估替代方案（如 MCP Apps `ui://` 或工具侧落盘/外部通道）。
- **参考实现路径**：调研对照的参考源码位于沙箱根下的 `cankaoproject/codex`（如 `codex-rs/utils/image/`、`codex-rs/core/src/tools/handlers/view_image.rs`）与 `cankaoproject/opencode`（如 `packages/core/src/mime.ts`、`packages/core/src/tool/read-filesystem.ts`、`packages/core/src/tool/plugin/read.ts`、`packages/core/src/image/photon-normalize.ts`），实施时仅作只读参考，严禁修改。
- **跨平台构建门禁**：引入 `image` crate 后须继续满足 `ADR-0014` 的 macOS 交叉检查门禁（`cargo clippy --manifest-path crates/Cargo.toml --target aarch64-apple-darwin --all-targets -- -D warnings`）与 Windows 本地 `npm run check`。
