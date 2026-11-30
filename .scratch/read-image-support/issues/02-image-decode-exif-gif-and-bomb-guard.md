# 02: 执行层图像解码校验、防像素炸弹、EXIF 自动旋转与 GIF 转 PNG

**What to build:** 在 `nexus-executor` 中引入纯 Rust `image` crate（`>= 0.25.8`，推荐 `0.25.9`，关闭默认特性，仅启用 `png`、`jpeg`、`webp`、`gif`），为 `read` 图片分支补齐真实图像解码与安全防护：解码前拦截超过 `40,000,000` 像素的图片炸弹并收紧解码器 `Limits`、用 `catch_unwind` 防止解码器 panic 挂死 IPC、对损坏图片返回明确解码错误、对带非默认 EXIF 方向标记的 JPEG 自动按 EXIF 旋转/翻转像素、将 GIF（含多帧动图）统一取首帧重编码为 PNG，并在返回元信息中携带真实分辨率 `WxH`（通过完整解码校验、未超限且无 EXIF 旋转的 PNG / JPEG / WebP 保持零重编码原样透传）。

**Blocked by:** 01 (`read` 位图魔数透传最小垂直切片与 Gemini 网页版实测门禁)

**Status:** archived

## 参考项目路径（严格只读，禁止修改）

- `cankaoproject/codex/codex-rs/utils/image/Cargo.toml`（`image` crate `=0.25.9`、`default-features = false` + `["jpeg", "png", "gif", "webp"]` 裁剪参考）
- `cankaoproject/codex/codex-rs/utils/image/src/sanitizer.rs`（解码前 `decoder.dimensions()` 防像素炸弹拦截、`std::panic::catch_unwind` 防护、JPEG EXIF 方向应用、GIF 重编码为 PNG 参考）
- `cankaoproject/codex/codex-rs/utils/image/src/lib.rs`（PNG / JPEG / WebP 未触发处理时的零重编码原样透传参考）
- 调研与决策文档：`docs/research/image-reading-codex-opencode-mcp.md`、`docs/adr/0015-read-image-support.md`

## 验收清单

- [ ] `crates/executor/Cargo.toml` 引入纯 Rust `image = { version = "0.25.9", default-features = false, features = ["png", "jpeg", "webp", "gif"] }`（最低 `>= 0.25.8` 以原生支持 `ImageDecoder::orientation()` 与 `DynamicImage::apply_orientation()`），不引入外部 C/WASM 运行时依赖或额外 EXIF crate。
- [ ] **执行层**通过解码器先收紧 `Limits` 并读取图像尺寸头信息：总像素数（`width * height`）超过 `40,000,000` 时在分配像素缓冲前直接拒绝并返回可读错误；解码过程用 `std::panic::catch_unwind` 包裹，魔数命中但字节损坏/截断或解码器异常时统一返回明确解码错误（不回落为文本、不挂死 IPC）。
- [ ] 即使走零重编码原样透传分支（PNG / JPEG / WebP 且无非默认 EXIF 旋转），也先完成像素解码完整性校验，再跳过重编码直接透传原始字节。
- [ ] 带非默认 EXIF 方向标记（`Orientation ≠ 1`）的 JPEG 自动按 EXIF 方向旋转/翻转像素并按默认 JPEG quality `85` 重编码输出；纯 EXIF 旋转记 `resized: false`，且 `original_width` / `original_height` 记录 EXIF 校正后的视觉基准尺寸，避免误报缩放。
- [ ] GIF（静图与多帧动图）一律取首帧重编码为 `image/png` 返回，并在**协议层** `TextContent` 首行元信息中体现格式转换（例如 `image/gif → image/png`）。
- [ ] **执行层** IPC `ReadImageSuccess` 响应固定补齐字段：`original_bytes`、`width`、`height`、`original_width`、`original_height`、`resized`（本票固定 `false`）、`transcoded`、`original_mime_type`（可选）；**协议层** `TextContent` 首行元信息展示分辨率 `WxH`（如 `[图片 示例图片.png | image/png | 1280x720 | 245 KiB]`），**服务日志**同步记录无空格字符串 `dimensions: "WxH"` 且仍不含 base64。
- [ ] 在既有公开缝隙补齐 TDD 用例：`crates/executor/src/main_tests.rs`（40M 像素炸弹头部拦截、损坏/截断 PNG/JPEG 解码报错、带 EXIF Orientation=6/3 等旋转标记的 JPEG 自动校正后宽高与像素方向及 `resized: false` 验证、多帧 GIF 转 PNG 验证、正常 PNG/JPEG/WebP 原样字节透传验证）、`tests/read-write.test.ts`（同步更新 01 阶段 GIF 透传断言为 `image/png` 转换断言，并验证元信息含分辨率）与 `tests/log.test.ts`（验证服务日志记录 `dimensions` 且无 base64）。
- [ ] 本地全量验证（`npm run check`）与 macOS 交叉检查门禁（`cargo clippy --manifest-path crates/Cargo.toml --target aarch64-apple-darwin --all-targets -- -D warnings`）均通过。

## Comments

- **归档（2026-11-30）**：因前置 01 号票的 Gemini 网页版连接器实测门禁未通过且已回滚（详见 `docs/research/gemini-web-mcp-image-content.md`），本票未启动实施，随 `read-image-support` 一并归档待上游连接器支持 `ImageContent` 后重启。
