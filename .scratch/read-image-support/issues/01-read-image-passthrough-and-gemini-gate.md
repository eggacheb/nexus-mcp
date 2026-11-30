# 01: `read` 位图魔数透传最小垂直切片与 Gemini 网页版实测门禁

**What to build:** 打通 `read` 工具读取**沙箱根**内常见位图（PNG / JPEG / WebP / GIF）的最小垂直切片：**执行层**先读文件头做纯字节魔数嗅探，命中位图后再校验 `20 MiB` 读入硬上限并返回裸 base64 与基础元信息；**协议层**扩展 `beginTool()` 与返回类型将图片封装为 MCP 标准的 `[TextContent, ImageContent]` 返回给**连接器**，图片模式下静默忽略通过 schema 校验的合法 `offset` / `limit` 并在首行元信息注明，**服务日志**严格脱敏不记录 base64，并同步更新 `read` 工具描述与**面板**工具摘要。完成自动化测试后，经人工在 Gemini 网页版**连接器**实测 `read("示例图片.png")` 确认云端视觉模型能实际看到画面，作为后续缩放票的前置门禁。

> 阶段 1 过渡态说明：本票暂不引入 `image` crate，因此 GIF 暂按 `image/gif` 原样透传，暂不做解码完整性校验、40M 像素防炸弹、EXIF 旋转与 `2 MiB` 缩放（均由 02 / 03 号票补齐）；自动化与实测均使用中小体积图片样本。

**Blocked by:** None (可立即开工)

**Status:** archived

## 参考项目路径（严格只读，禁止修改）

- `cankaoproject/opencode/packages/core/src/mime.ts`（纯字节魔数嗅探 PNG / JPEG / GIF / WebP 实现参考）
- `cankaoproject/opencode/packages/core/src/tool/read-filesystem.ts`（`MEDIA_MIMES` 白名单、`20 MiB` 读入硬上限与文本/媒体/二进制分流参考）
- `cankaoproject/opencode/packages/core/src/tool/plugin/read.ts`（`read` 整合图片读取并返回 `[TextContent, FileContent]` 参考）
- `cankaoproject/codex/codex-rs/core/src/tools/handlers/view_image.rs`（日志脱敏仅记字节数不打印 base64 参考）
- 调研与决策文档：`docs/research/image-reading-codex-opencode-mcp.md`、`docs/adr/0015-read-image-support.md`

## 验收清单

- [x] **执行层**（`crates/executor`）对 `read` 请求在打开**沙箱根**内常规文件后，**先仅读取文件头前 12–16 字节做纯字节魔数嗅探**（不依赖文件扩展名）；仅当命中 PNG / JPEG / WebP / GIF 魔数进入图片分支后，再检查文件元信息大小（超过 `20 MiB` 直接报错拒绝，不读入全文件），复用已有 `base64 = "0.22"`（`STANDARD`）返回固定 snake_case 字段：`kind: "image"`、`data`（裸 base64，无 `data:...;base64,` 前缀）、`mime_type`、`bytes`。
- [x] **执行层**对未命中位图魔数的文件（含 SVG、PDF、超过 `20 MiB` 的大文本文件及其他二进制文件）保持原有文本分页 / NUL 字节 / 非 UTF-8 拦截行为不变；**沙箱根**越界路径与逃逸符号链接仍被拒绝。
- [x] **协议层**（`src/tools.ts`、`src/executor.ts`）扩展工具返回类型支持混合内容块（`TextContent | ImageContent`），并扩展 `beginTool()`（如新增 `okContent` 方法）确保图片成功路径仍经由同一入口记录 `tool.ok` 日志；`read` 收到 `kind: "image"` 时返回 `[TextContent, ImageContent]`：`TextContent` 首行格式为 `[图片 <relPath> | <mime> | <size>]`（字节采用统一二进制 `B / KiB / MiB` 格式化；通过现有 Zod 校验的合法 `offset` / `limit` 静默忽略并在首行追加 `已忽略 offset/limit`，非法参数如 `offset=0` 仍按 schema 拒绝）；`ImageContent` 为 `{ type: "image", data, mimeType }`。
- [x] **协议层**更新 `read` 工具描述与 `TOOL_SUMMARY` 面板摘要（明确支持文本、目录与常见位图），且 `tests/panel.test.ts` 工具清单一致性校验保持通过。
- [x] **服务日志**在 `read` 图片成功时仅记录 `kind: "image"`、`mime`、`bytes` 等元信息，绝不出现 base64 字符串（在 `tests/log.test.ts` 覆盖断言）。
- [x] 在既有公开测试缝隙补齐 TDD 用例：`crates/executor/src/main_tests.rs`（魔数识别含无扩展名/假扩展名、`20 MiB` 图片超限拦截、SVG 文本与 PDF 二进制分流）与 `tests/read-write.test.ts`（扩展本地 `ToolResult` 类型支持 `ImageContent`；端到端 PNG/JPEG/WebP/GIF 读取、裸 base64 可解码还原、合法 `offset`/`limit` 静默忽略与非法 `offset=0` 拒绝、沙箱越界拒绝；首行元信息断言不与 02 阶段插入 `<WxH>` 硬耦合）。
- [x] 本地全量验证（`npm run check`）与 macOS 交叉检查门禁（`cargo clippy --manifest-path crates/Cargo.toml --target aarch64-apple-darwin --all-targets -- -D warnings`）均通过。
- [ ] **人工前置验证门禁**：本票自动化测试全绿后，确认测试样本 `示例图片.png` 体积适中（`< 1 MiB`，避免与连接器体积上限混淆），经用户确认执行本地**热切换**并在真实 Gemini 网页版**连接器**中调用 `read("示例图片.png")`，人工确认模型准确识别图片内容并在本票 `## Comments` 记录实测结论后，再解除 02 号票阻塞。

## Comments

### 自动化验证与验收映射（基线 `4a82e9d78074866f1c1346ed9f652ed0a314d7e3`）
1. **魔数嗅探 + 20 MiB 上限 + 裸 base64**：`crates/executor/src/image_ops.rs` + `crates/executor/src/fs_ops.rs`，对应 `crates/executor/src/main_tests.rs`：`read_op_detects_bitmap_magic_regardless_of_extension`、`read_op_rejects_oversized_image_over_20mib_without_blocking_large_text`。
2. **非位图保持原行为（SVG / PDF / >20 MiB 文本 / 非 WEBP RIFF / 越界）**：`crates/executor/src/main_tests.rs`：`read_op_keeps_svg_as_text_and_rejects_pdf_and_non_bitmap_binary`、`read_op_rejects_oversized_image_over_20mib_without_blocking_large_text`、`read_op_rejects_dotdot_escape_and_names_the_path`、`read_op_rejects_symlink_escape_and_names_the_path`。
3. **协议层混合内容块 + `beginTool().okContent` + 合法 `offset`/`limit` 静默忽略**：`src/executor.ts` + `src/tools.ts`，对应 `tests/read-write.test.ts`：`read 读取 PNG/JPEG/WebP/GIF 位图返回 [TextContent, ImageContent] 且裸 base64 可解码还原`、`read 图片模式静默忽略合法 offset/limit 并在首行注明，拒绝非法 offset=0、PDF 与沙箱越界，SVG 仍按文本返回`。
4. **工具描述与面板摘要一致性**：`src/tools.ts`（`TOOL_SUMMARY` 与 `read` description），对应 `tests/panel.test.ts`：`面板列出的工具与 MCP 实际注册的一致`（全文件 22/22 通过）。
5. **服务日志脱敏**：`tests/log.test.ts`：`read 位图成功时服务日志仅记录 kind=image、mime 与 bytes，严禁输出 base64 负载`（校验面板日志、磁盘日志与 stderr）。
6. **全量与交叉门禁**：`npm run check`（`build` + `lint:rs` + `test:vitest` + `test:rs` + `smoke`）与 `cargo clippy --manifest-path crates/Cargo.toml --target aarch64-apple-darwin --all-targets -- -D warnings` 均退出码 0 通过。

### 单票双轴审查与聚焦复核结论
- **首轮双轴审查**：Standards 轴 0 硬违规、2 处边界缺陷（非图片读取二次打开文件句柄与 TOCTOU；`formatBinaryBytes` 在 `1023.5–1024 KiB` 区间四舍五入输出 `1024 KiB`）、3 处低风险坏味道；Spec 轴通过（同指出 `formatBinaryBytes` 进位边界）。
- **修复与 1 轮聚焦复核**：已将 `image_ops.rs` 改为强类型 `BitmapProbe`/`ImageReadOutput` 并在未命中时归还 `prefix` 供 `fs_ops.rs` 复用同一打开句柄消除二次打开；修复 `formatBinaryBytes` 进位边界并清理 3 处低风险坏味道；复测 `npm run check` 与 macOS clippy 全绿。1 轮聚焦双轴复核均 **PASS**（Standards 轴残留 1 条非阻塞建议：`fs_ops.rs:139` 可将 `prefix.reserve` 改为 `try_reserve`，未作额外修改）。

### 人工门禁实测结论（2026-11-30 — 未通过，已暂停 02/03 号票）
- **热切换状态**：`node scripts/deploy-local.mjs` 成功完成原地热切换（`2026-11-30T10:34:35Z`，`status: ok`，`mode: in-place`，`pid=30576`，`port=8787`）。
- **服务侧确认**：`/api/logs` 显示 `nexus-mcp` 正常识别位图并返回 `[TextContent, ImageContent]`，日志脱敏正常（例如 `tool=read path=示例图片2.png kind=image mime=image/png bytes=942474 ms=12`，无 base64 泄露）。
- **Gemini 网页版连接器实测结果**：依次调用 `read("示例图片2.png")`（`920 KiB`）、`read("示例图片.png")`（`1.6 MiB`）与最小 `70 B` 的 `1x1` PNG 探针，**模型侧收到的工具响应均仅有 `TextContent` 首行（`[图片 ...]`），`ImageContent` 块被 Gemini 网页版连接器无条件静默丢弃（与图片体积无关），模型无法看到任何画面像素**。
- **后续决策**：经联网调研（详见 `docs/research/gemini-web-mcp-image-content.md`）确认该现象属 Google Connected Apps Platform 平台级限制且无协议级绕过方案；按用户确认已将 01 号票代码回滚至基线 `4a82e9d78074866f1c1346ed9f652ed0a314d7e3` 并重新热切换，保留调研文档、ADR-0015 与票据记录备查。
