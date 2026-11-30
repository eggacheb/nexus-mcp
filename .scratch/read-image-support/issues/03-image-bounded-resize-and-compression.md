# 03: 执行层有界等比缩放、透明通道保真与 JPEG 阶梯压缩

**What to build:** 为**执行层**图片读取补齐自动有界缩放与压缩管线，使高 DPI 论文图表与大尺寸截图无需人工压缩即可稳定传输：当图片长边超过 `2048 px` 或 base64 编码后体积超过 `2 MiB` 时，自动等比缩放并按实际透明像素检测结果选择 PNG 保真或 JPEG 阶梯降质（`85 → 70 → 55`），在**协议层**首行元信息中清楚告知缩放前后的分辨率与格式变化，并在**服务日志**记录 `resized` 标记。

**Blocked by:** 02 (执行层图像解码校验、防像素炸弹、EXIF 自动旋转与 GIF 转 PNG)

**Status:** archived

## 参考项目路径（严格只读，禁止修改）

- `cankaoproject/opencode/packages/core/src/image/photon-normalize.ts`（`0.75` 倍递减缩放候选、透明通道像素检测、透明图保 PNG / 不透明图 JPEG 阶梯质量试压算法参考）
- `cankaoproject/codex/codex-rs/utils/image/src/lib.rs`（Rust `image` crate 等比缩放与 PNG/JPEG 编码实现参考）
- `cankaoproject/codex/codex-rs/core/src/context/image_resize_notice.rs`（告知模型原尺寸与缩放后尺寸的提示思路参考）
- 调研与决策文档：`docs/research/image-reading-codex-opencode-mcp.md`、`docs/adr/0015-read-image-support.md`

## 验收清单

- [ ] **执行层**内置输出常量：长边上限 `2048 px`、base64 体积上限 `2 MiB`（`2 * 1024 * 1024` 字节，按编码后长度判定），不新增 `config.json` 字段或**面板**设置项。
- [ ] 未超长边且 base64 未超 `2 MiB` 的 PNG / JPEG / WebP（且无非默认 EXIF 旋转）继续保持零重编码原样透传，`resized: false`。
- [ ] 超长边或超 `2 MiB` base64 时的确定性缩放循环：先将尺寸等比钳位至长边 `≤ 2048 px` 作为第 0 档；在每一档内执行编码尝试，若编码后 base64 仍超过 `2 MiB`，将当前目标宽高按 `0.75` 倍递减进入下一档；最多迭代 `16` 档或长边低于 `64 px` 时停止，仍超限则返回可读超限错误（便于确定性测试该错误分支）。
- [ ] 透明通道判定与编码策略：扫描像素实际 Alpha 值是否存在 `< 255`（不以色彩模式 `has_alpha()` 替代，避免全不透明 RGBA8 截图被困在 PNG）；存在实际透明像素时仅尝试 `image/png` 编码；不透明图（含不含透明像素的超大 GIF 首帧）依次尝试 `image/jpeg` quality `85 → 70 → 55`，三档均超 `2 MiB` 时再进入下一档 `0.75` 缩放。
- [ ] **协议层**以 `resized === true` 作为展示缩放提示的唯一依据（确保纯 EXIF 旋转不被误报为缩放），在 `TextContent` 首行元信息中准确标注缩放前后分辨率（如 `4000x3000 → 2048x1536`）及格式变化（如 `image/png → image/jpeg`、`image/gif → image/jpeg`）；**服务日志**同步记录 `resized`（布尔值）、`dimensions`、`mime`、`bytes`，绝不记录 base64。
- [ ] 在既有公开缝隙补齐 TDD 用例：`crates/executor/src/main_tests.rs`（超 `2048 px` 等比缩放验证长边与纵横比、高熵大图触发 `0.75` 缩放 + JPEG 阶梯降质并满足 base64 `≤ 2 MiB`、实际含透明像素的大 PNG 保留 PNG 与 Alpha 通道、全不透明 RGBA8 大 PNG 转 JPEG、触发最小边长/档位停止条件返回可读超限错误）、`tests/read-write.test.ts`（端到端读取超尺寸图验证返回首行缩放提示与有效解码图片）与 `tests/log.test.ts`（验证服务日志记录 `resized: true/false` 且不含 base64）。
- [ ] 本地全量验证（`npm run check` 含 `build`、`lint:rs`、`test:vitest`、`test:rs`、`smoke`）及 macOS 交叉检查门禁（`cargo clippy --manifest-path crates/Cargo.toml --target aarch64-apple-darwin --all-targets -- -D warnings`）均通过。

## Comments

- **归档（2026-11-30）**：因前置 01 号票的 Gemini 网页版连接器实测门禁未通过且已回滚（详见 `docs/research/gemini-web-mcp-image-content.md`），本票未启动实施，随 `read-image-support` 一并归档待上游连接器支持 `ImageContent` 后重启。
