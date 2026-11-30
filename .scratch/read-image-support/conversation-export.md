# 规划对话导出：`read` 工具位图读取支持 (`read-image-support`)

- 导出日期：2026-11-30
- 对应规格：`.scratch/read-image-support/spec.md`
- 对应 ADR：`docs/adr/0015-read-image-support.md`
- 对应调研：`docs/research/image-reading-codex-opencode-mcp.md`

## 1. 触发背景与实测数据

- 用户诉求：写论文场景需要云端 AI 直接读取项目内图片（如根目录 `D:\code\Nexus\示例图片.png`），询问当前 Nexus MCP 能否读图、是否值得实现，并要求派发 subagent 调研 `cankaoproject/codex` 与 `cankaoproject/opencode` 的实现方式。
- 实测结果：调用 `read("示例图片.png")` 失败，返回 `文件包含 NUL 字节，疑似二进制文件，read 只支持 UTF-8 文本: D:\code\Nexus\示例图片.png`（`crates/executor/src/fs_ops.rs:92-119`）。
- 底座现状：`src/tools.ts:51` 返回类型硬编码为 `TextResult`；`package.json` 已依赖 `@modelcontextprotocol/sdk: ^1.32.2`；`crates/executor/Cargo.toml` 已依赖 `base64 = "0.22"`；`src/executor.ts` IPC 单行 JSON 缓冲无低字节硬截断。

## 2. 三路一手调研关键结论

1. **`cankaoproject/codex`**：独立工具 `view_image`，Rust `image` crate 按字节解码，支持 PNG/JPEG/WebP/GIF（GIF 转 PNG），`high`（2048px / 2500 patches）与 `original`（6000px / 10000 patches）两档预算，Legacy 模式未超限零重编码透传，实验性 Sanitizer 含 `10,240,000` 像素防炸弹与 JPEG EXIF 方向校正；不支持 SVG/PDF。
2. **`cankaoproject/opencode`**：整合进 `read` 工具，纯魔数嗅探（`mime.ts`），白名单 `PNG/JPEG/GIF/WebP/PDF`（SVG 当 UTF-8 文本按行读），`20 MiB` 读入上限，Photon WASM 按 `0.75` 倍递减 + Lanczos3 缩放至 `2000px` / `5 MiB` base64，透明图保 PNG、不透明图转 JPEG `[80, 70, 55, 40]`。
3. **MCP 规范与主流客户端**：MCP `2026-07-28` 规范原生支持 `ImageContent`（裸 base64，禁止 `data:` 前缀）；Gemini CLI / Claude Code / Cursor 支持，Claude Desktop 实测有 `1 MB` 硬限且 Remote Connector 存在静默丢图 bug；**Google Connected Apps Platform 公开文档未明确说明 Gemini 网页版连接器对 `ImageContent` 的行为**，成为首要实测风险点。

## 3. 用户拍板的全部设计决策（Q1–Q9 + EXIF 补充）

- **Q1（验证先行）**：先定完整设计，落地时第 1 步做最小 `ImageContent` 透传实测（拿 `示例图片.png` 实测 Gemini 网页版连接器能否真正看到画面），通过后再推进缩放压缩。
- **Q2（工具形态）**：整合进现有 `read` 工具，维持 `GLOSSARY.md`「9 个稳定工具」定位。
- **Q3（支持范围）**：仅支持位图 PNG / JPEG / WebP / GIF（GIF 一律取首帧转 PNG）；SVG 继续按 UTF-8 文本源码读；PDF 明确不进入 `read` 媒体通道。
- **Q4（处理策略）**：在 Rust 执行层引入纯 Rust `image` crate（`default-features = false`，仅开 `png`/`jpeg`/`webp`/`gif`）做内置缩放与压缩。
- **Q5（三层硬上限）**：读入硬上限 `20 MiB`；解码前像素防炸弹上限 `40,000,000` 像素；输出目标长边 `≤ 2048 px` 且 base64 `≤ 2 MiB`（未超限零重编码透传；超限按 `0.75` 倍递减缩放，含透明通道保 PNG，不透明图 JPEG quality `85 → 70 → 55`；损坏图片明确报错）。
- **Q6（`offset`/`limit` 行为）**：图片模式下静默忽略 `offset`/`limit`，并在首行元信息注明。
- **Q7（返回结构与日志）**：返回 `[TextContent, ImageContent]`（首行紧凑元信息 `[图片 <path> | ...]` + 裸 base64）；服务日志只记元信息，绝不记录 base64。
- **Q8（配置暴露）**：一期全部使用内置常量，不新增 `config.json` 字段或面板设置项。
- **Q9（领域文档）**：写入 `docs/adr/0015-read-image-support.md`，不改动 `GLOSSARY.md`。
- **补充拍板（EXIF 与参考路径）**：对带非默认 EXIF 方向标记的 JPEG 自动旋转像素；在任务票中写入 `cankaoproject/codex` 与 `cankaoproject/opencode` 的只读参考路径。
- **测试缝隙确认**：复用 `tests/read-write.test.ts` + `tests/log.test.ts`（主端到端 MCP 缝隙）与 `crates/executor/src/main_tests.rs`（执行层 JSON 协议缝隙），辅以 Gemini 网页版人工实测门禁。
