# 01: `read` 临时媒体链端到端核心链路与实机拉取门禁

**What to build:** 打通 `read` 工具通过**临时媒体链**向云端远程计算机直传**沙箱根**内位图（PNG / JPEG / WebP / GIF）与 PDF 原件的完整垂直切片：**执行层**单句柄纯字节魔数嗅探并在 `read` 仅返回紧凑媒体元信息、另提供内部按需读字节 IPC；**协议层**通过 `TunnelCoordinator` 实时同步的单一活跃公网 origin 签发 256-bit 一次性短时（`180 秒`）`GET /media/<token>` 并以纯 `TextContent` 返回元信息与拉取/清理指引，挂载 HTTP 下载路由（局部异常兜底隐身 `404` + 大文件放宽超时）、基础**入口门禁**放行与全局三路**服务日志**脱敏。自动化与跨平台门禁全绿后，经用户确认执行本机**热切换**并在真实 Gemini 网页版中完成图片与 PDF 实机拉取、查看、立即清理远程临时副本及经 Cloudflare 隧道实测远程计算机出口 IP。

**Blocked by:** None (可立即开工)

**Status:** done

## 参考文件路径

- 规格与决策：`nexus-mcp/.scratch/temporary-media-link/spec.md`、`nexus-mcp/docs/adr/0016-temporary-media-link.md`、`nexus-mcp/docs/adr/0001-protocol-layer-touches-no-fs.md`、`nexus-mcp/docs/adr/0011-multiplexed-executor-ipc.md`、`nexus-mcp/docs/adr/0012-ingress-gate-and-pairing-lock.md`、`nexus-mcp/docs/adr/0014-macos-support-and-zero-cost-distribution.md`、`nexus-mcp/GLOSSARY.md`
- 历史审查避坑参考（已归档）：`nexus-mcp/.scratch/read-image-support/issues/01-read-image-passthrough-and-gemini-gate.md`（单句柄归还 `prefix` 消 TOCTOU、`formatBinaryBytes` 进位边界、`try_reserve` 分配与三路日志脱敏）
- 执行层源码与测试：`nexus-mcp/crates/executor/src/fs_ops.rs`、`nexus-mcp/crates/executor/src/sandbox.rs`、`nexus-mcp/crates/executor/src/runtime.rs`、`nexus-mcp/crates/executor/src/main.rs`、`nexus-mcp/crates/executor/src/main_tests.rs`
- 协议层源码：`nexus-mcp/src/mediaLinks.ts`（新建）、`nexus-mcp/src/index.ts`、`nexus-mcp/src/executor.ts`、`nexus-mcp/src/server.ts`、`nexus-mcp/src/tools.ts`、`nexus-mcp/src/sessionRegistry.ts`、`nexus-mcp/src/mcpService.ts`、`nexus-mcp/src/tunnelCoordinator.ts`、`nexus-mcp/src/ingressGuard.ts`、`nexus-mcp/src/httpHelpers.ts`、`nexus-mcp/src/log.ts`
- 协议层测试：`nexus-mcp/tests/support/server.ts`、`nexus-mcp/tests/http.test.ts`、`nexus-mcp/tests/log.test.ts`、`nexus-mcp/tests/panel.test.ts`、`nexus-mcp/tests/mcp.test.ts`、`nexus-mcp/tests/read-write.test.ts`

## 验收清单

- [x] **执行层魔数探测与单句柄复用（严守 ADR-0001）**：在 `crates/executor/src/fs_ops.rs` 打开**沙箱根**内常规文件后，用同一 `File` 句柄读取前 16 字节做纯字节魔数嗅探（不依赖扩展名），识别白名单 PNG / JPEG / WebP（`RIFF....WEBP`）/ GIF（`GIF87a`/`GIF89a`）/ PDF（`%PDF-`）；未命中白名单（含 SVG、`.docx`、非 WEBP 的 RIFF、`> 40 MiB` 大文本及其他二进制）时归还已读 `prefix` 并复用同一已打开句柄继续走既有文本分页 / NUL 拦截路径（不破坏 `run_edit` 签名），消除二次打开与 TOCTOU；命中白名单后再用同一句柄的 `metadata().len()` 校验 `40 MiB`（`41,943,040` 字节）硬上限，超限时直接报错拒绝不读全文，未超限时仅返回固定 snake_case 元信息（`kind: "media"`、`mime_type`、`bytes`；若命中 `open_read_target` 的同目录规范化静默恢复，一并返回相对路径 `auto_matched_path`），不回传文件内容。
- [x] **执行层按需读字节 IPC（`ordinary` 车道）与大行缓冲防卡顿**：在 `crates/executor` 新增内部按需读取媒体字节的 IPC 操作（归属 `runtime.rs` 的 `ordinary` 车道，不占用 `control` 车道），重新执行**沙箱根**双道校验（拒绝 `..` 越界与逃逸符号链接）、前 16 字节白名单魔数复核与 `40 MiB` 上限检查，使用 `try_reserve` 配合 `file.take(MAX_MEDIA_BYTES + 1).read_to_end(&mut buf)` 并在读完后再次断言 `buf.len() <= MAX_MEDIA_BYTES`（消除读盘期外部追加膨胀 TOCTOU），以 `base64`（`STANDARD`）经既有 stdio 单行 JSON 通道返回字节与实际 `mime_type` / `bytes`；同步将 `src/executor.ts` 中 `ExecutorClient.onStdout` 改为 $O(N)$ 分块缓冲（如 `chunks: string[]` 仅在含 `\n` 时合并切行，或维护 `scanOffset`），避免 `40 MiB`（`~53.3 MiB` base64）单行 JSON 触发 $O(N^2)$ 重复扫描卡顿。
- [x] **协议层一次性临时媒体链存储**：新建 `nexus-mcp/src/mediaLinks.ts`，支持注入 `now()` 时钟并导出共享的单段路径解析/校验函数（匹配 `/^\/media\/[A-Za-z0-9_-]+$/`，供 `ingressGuard.ts` 与 `mcpService.ts` 共用）；生成 256-bit `base64url` 随机令牌，内存仅保存 `{ targetPath, relPath, mimeType, expectedBytes, expiresAt }`（若阶段 A 返回相对路径 `auto_matched_path`，须用 `path.resolve(config.root, auto_matched_path)` 还原为绝对路径存入 `targetPath` 并展示在首行元信息），TTL 固定 `180 秒`，容量上限 `64` 条（满时先清过期项再按最旧淘汰）；命中校验通过后立即原子移除令牌，不中断正在进行的 HTTP 响应流传输；在 `mcpService.stop()` 与 `revokeAllAuth()` 时同步清空内存令牌表。
- [x] **单一活跃公网 origin 同步与 `read` 工具契约**：
  - 在 `McpService` 新增拉取式单一活跃公网地址提供器绑定（如 `setActivePublicUrlProvider(() => tunnelCoordinator.activeMediaUrl())`，在 `src/index.ts` 构造 `TunnelCoordinator` 后立即绑定，彻底避免启动漏推与 `POST /api/settings` 同步竞态，且若扩展 `TunnelCoordinatorOptions` / `TunnelAdapter` 须保持新增成员为可选 `?` 以兼容 `tests/tunnel-coordinator.test.ts` 既有 11 处单测；与 `setDynamicPublicUrls` 的 Host 白名单集合解耦）：`mode === "none"` 时仅在配置了外部自管 `config.tunnelUrl`（含 `startServer({ tunnelUrl })`）时返回其 origin 否则返回 `undefined`；`mode === "named"` 取已配置的 `config.tunnelUrl`；`mode === "quick"` 取当前运行中的**临时隧道**地址；`mode === "tailscale"` 仅在 `funnelActive === true` 时视为活跃；未绑定提供器时（单测独立启 `createMcpService`）回退有效 `config.tunnelUrl`；所有地址拼接前统一用 `new URL(ensureHttpUrl(raw)).origin` 归一为纯 origin（零路径、零尾部 `/`），且该拉取过程不写任何服务日志（保持 `tests/observability.test.ts` 零日志断言通过）。
  - 在 `SessionRegistryOptions` 与 `RegisterToolsOptions`（经 `src/server.ts` 透传）注入实时动态回调（如 `issueMediaLink` / `getActivePublicOrigin`），避免会话创建时的静态 `baseUrl` 快照过期（`stdio` 模式下自然留空）。
  - `read` 收到 `kind: "media"` 时维持纯 `TextContent` 返回（不附带 `ImageContent`）：首行沿用紧凑方括号元信息风格（如 `[媒体 <relPath> | <mime> | <size>；临时媒体链 180 秒内有效，单次拉取即焚]`），二进制体积格式化正确处理 `1023.5–1024 KiB` 进位边界（不得输出 `1024 KiB`）；通过 Zod 校验的合法 `offset`/`limit` 静默忽略并在首行注明 `已忽略 offset/limit`，非法参数如 `offset=0` 仍按 schema 拒绝；正文提供完整 `<origin>/media/<token>` 及简短拉取与清理指引（包含合规 `Google-Agent` UA 说明，并明确提醒查看完毕后立即删除远程临时副本、后续有需要时再重新调用 `read` 拉取）；无活跃公网**隧道**（或本地 stdio 模式）时不签发 `127.0.0.1`，直接返回可读提示告知需先在**面板**启用公网**隧道**。
  - 同步更新 `read` 工具描述与 `TOOL_SUMMARY` 面板摘要，**严格遵守 `tests/mcp.test.ts` 约束**（`（沙箱根：` 之前的核心句禁止出现裸 ASCII 句点 `.`，用 `PNG / JPEG / WebP / GIF / PDF` 而非带 `.` 扩展名；保留 `"行号前缀非文件内容"` 与 `"包含隐藏与 gitignore 条目"`；禁写 `"工作目录"`；不改动 `READ_ONLY_ANNOTATIONS`），保持 `tests/panel.test.ts` 与 `tests/mcp.test.ts` 全部通过。
- [x] **HTTP 路由、异常隐身兜底与基础入口门禁**：
  - 在 `src/mcpService.ts` 挂载 `/media/<token>` 路由，复用共享单段路径解析函数，且**方法校验（仅允许 `GET`）必须先于令牌消费执行**（其他方法直接返回隐身 `404` 且不消耗有效令牌）；整个处理器须用局部 `try / catch` 包裹（响应头未发送时统一 `sendStealthNotFound(res)`，已发送时静默 `res.destroy()` / `res.end()`，绝不让异常冒泡到顶层 `sendRpcError` 500）；令牌校验通过准备回传字节前显式放宽请求/响应超时（`req.setTimeout(0); res.setTimeout(0)`）；成功返回 `200 OK`、对应 `Content-Type`、`Content-Length` 并复用 `httpHelpers.ts` 的 `SECURITY_HEADERS`；无效/过期/已消费或文件已消失/超限/魔数复核失败对外统一返回极简隐身 `404`。
  - 在 `src/ingressGuard.ts` 的 `enforceIngressGate` 中，将 `/media/<token>` 独立分支插在 `requiredGoogleUserAgent(pathname)` 之前，复用共享单段正则（非法 `/media/` 或 `/media/a/b` 走 `path_not_allowed` 返回隐身 `404`）：**01 阶段在 `ingressMode: "google"` 下对合法单段路径仅校验 `User-Agent` 包含 `Google-Agent`，通过即直接 `return true` 放行、暂不执行 `googleCidr.matches(ip)` 拦截**（以便实机门禁顺利采集真实出口 IP）；`ingressMode: "any"` 放宽为纯令牌校验；本机直连放行。
- [x] **服务日志全局三路脱敏与 `INFO` 级拉取事件**：`tool.ok` 仅记录 `kind: "media"`、`mime`、`bytes`、`ttl_s: 180` 等元信息，严禁写入令牌原文或完整 URL；在 `src/log.ts` 的 `redactText()` 中追加带前缀边界的全局 `/media/<token>` → `/media/***` 兜底脱敏（仅匹配行首、空白、引号、`=` 或 `https?://[^/\s]+` 之后的 `/media/[A-Za-z0-9_-]+`，避免误脱敏沙箱内如 `docs/media/diagram.png` 的普通文件路径），并在 `http.req`（`DEBUG`）、`ingress.block` 及媒体路由日志中统一脱敏路径，确保面板 `/api/logs`、磁盘日志与 `stderr` 三路（含错误堆栈）均零令牌原文与零 base64；`GET /media/<token>` 成功时记录一条 `INFO` 级 `media.served` 事件（含 `path: "/media/***"`、经 `redactLogField` 仅脱敏密钥的客户端 `ip` 及 `google_cidr: boolean` 判定结果），确保默认 `INFO` 级别下即可完成实机出口 IP 核查。
- [x] **TDD 自动化测试与跨平台门禁**：
  - `crates/executor/src/main_tests.rs`：无扩展名/假扩展名 5 类魔数、`> 40 MiB` 媒体拦截与不误伤大文本、SVG/`.docx`/非 WEBP RIFF 分流、`auto_matched_path` 衔接、按需读字节正常/超限拦截/越界与符号链接逃逸拒绝。
  - `tests/http.test.ts`（或独立端到端测试文件）：5 类格式签发与逐字节无损下载（断言 `Content-Type`、`Content-Length` 与 4 个 `SECURITY_HEADERS`）；指引文案含 UA 与立即删除副本提醒；消费即焚二次 `404`；无效令牌 `404`；无公网隧道可读提示；合法 `offset`/`limit` 忽略与非法 `offset=0` 拒绝；SVG/`.docx` 维持原行为；公网代理头下 `ingressMode: "google"`（合规 UA 放行、非合规 UA 隐身 `404`）与 `ingressMode: "any"`（无 UA 仅凭令牌放行）端到端验证。
  - `tests/read-write.test.ts`：补 1 条未注入公网地址回调（`stdio` 路径）读取媒体返回可读无隧道提示的断言。
  - `tests/log.test.ts`：`INFO` 与 `DEBUG` 三路（面板 `/api/logs`、磁盘、`stderr`）零令牌原文与零 base64，且验证 `media.served` 含 `/media/***` 与 `google_cidr`。
  - `npm run check`（含 `tests/mcp.test.ts`、`tests/panel.test.ts`）与 `cargo clippy --manifest-path crates/Cargo.toml --target aarch64-apple-darwin --all-targets -- -D warnings` 均退出码 0 通过。
- [x] **实机拉取门禁与出口 IP 实测（须走 Cloudflare 隧道）**：经用户确认执行本机**热切换**并由用户现场指定一份沙箱内真实器件 PDF 路径（优先 10–36 MiB 级别手册以同时验证大文件拉取），确认当前使用 Cloudflare 隧道（因 `extractClientIp` 在 Tailscale Funnel 下无 `CF-Connecting-IP` 会退回 `127.0.0.1`），在当前 Gemini 网页版中调用 `read("示例图片2.png")` 与该 PDF，由远程计算机以合规 `Google-Agent` UA 直接 `curl` 拉取**临时媒体链**、验证能正常查看画面与 PDF 内容并立即删除远程临时副本；同时从**服务日志**的 `media.served` 事件核查出口 IP 与 `google_cidr` 判定结果，并将实测日期、两次拉取的出口 IP 与 `googleCidr.matches(ip)` 结果记录在本票 `## Comments` 中，以解除 02 号票阻塞。

## Comments

### 自动化验证与验收映射（基线 `877e14cc0c2f8d4b57f6b16c7e854f01af94a5c7339148`）
1. **执行层魔数探测、单句柄复用与按需读字节 IPC**：`crates/executor/src/media_ops.rs`、`fs_ops.rs`、`main.rs`；对应 `crates/executor/src/main_tests.rs`：`read_op_detects_media_magic_regardless_of_extension_and_omits_content`、`read_op_rejects_oversized_media_over_40mib_without_blocking_large_text`、`read_op_keeps_svg_as_text_and_rejects_docx_and_non_webp_riff`、`read_media_bytes_op_reads_valid_media_and_enforces_sandbox_and_limits`。
2. **协议层临时媒体链、单一活跃 origin、HTTP 路由与基础门禁**：`src/mediaLinks.ts`、`src/executor.ts`（`readMediaBytes` + $O(N)$ 分块 `onStdout`）、`src/tunnelCoordinator.ts`（`activeMediaUrl()`）、`src/ingressGuard.ts`、`src/tools.ts`、`src/sessionRegistry.ts`、`src/mcpService.ts`、`src/index.ts`；对应 `tests/media-link.test.ts`（3 条全链路 E2E）、`tests/read-write.test.ts`（stdio 无隧道提示）、`tests/mcp.test.ts`、`tests/panel.test.ts`。
3. **三路服务日志脱敏与 `media.served`**：`src/log.ts`；对应 `tests/log.test.ts`：`redactText 脱敏 /media/<token> 但不误伤沙箱内普通路径 docs/media/diagram.png`、`临时媒体链在 INFO 与 DEBUG 级别下三路日志均零令牌原文与零 base64，且记录 media.served`。
4. **全量与跨平台门禁**：`npm run check`（`build` + `lint:rs` + `test:vitest` + `test:rs` + `smoke`）与 `cargo clippy --manifest-path crates/Cargo.toml --target aarch64-apple-darwin --all-targets -- -D warnings` 均退出码 0 通过。

### 单票双轴审查与聚焦复核结论
- **首轮双轴审查**：Spec 轴 **PASS**（0 缺失、0 scope creep、0 逻辑偏差）；Standards 轴 0 规范硬违规，指出 3 处边界/脱敏加固点与 1 处局部重复代码。
- **修复与 1 轮聚焦复核**：在 `src/mcpService.ts` 增加 `res.destroyed || res.writableEnded` 断连提前返回与 200 响应 `Connection: "close"`；在 `src/log.ts` 扩展 `/media/<token>` 前缀边界覆盖 `(` 与 `:` 并补单测；在 `crates/executor/src/media_ops.rs` 抽取 `open_and_sniff_media` 消除重复。复测 `npm run check` 与 macOS `cargo clippy` 全绿；聚焦双轴复核 Standards 与 Spec 均 **PASS**（未修项：`MediaLinkRecord` 保留 `relPath`/`mimeType`/`expectedBytes` 以严格对齐规格；单用户下载暂不引入额外并发限流器以避免 scope creep）。

### 实机拉取门禁与出口 IP 实测结论（2026-12-01 — 通过，解除 02 号票阻塞）
- **热切换状态**：经用户确认运行 `node scripts/deploy-local.mjs`，原地热切换成功（`2026-12-01T04:23:16Z`，`status: ok`，`mode: in-place`，`pid=48468`，`port=8787`），在线渠道为 Cloudflare 命名隧道。
- **拉取 1（位图）**：`read("示例图片2.png")` 签发 920 KiB 临时媒体链；远程计算机以合规 `Google-Agent` UA 拉取返回 `HTTP 200`（`942474` 字节，耗时 `4.74s`），成功查看画面（1120×1286 RGBA PNG）并立即删除远程临时副本；`/api/logs` `media.served` 记录：`ip=136.121.29.35`，`google_cidr=false`。
- **拉取 2（35.2 MiB 扫描 PDF）**：`read("GB-T 7714-2015 信息与文献 参考文献著录规则.pdf")` 签发 35.2 MiB 临时媒体链；远程计算机以合规 `Google-Agent` UA 拉取返回 `HTTP 200`（`36933118` 字节，耗时 `70.07s`，未触发超时中断），成功核验 26 页扫描 PDF 并渲染查看封面后立即删除全部远程临时副本；`/api/logs` `media.served` 记录：`ip=136.121.29.35`，`google_cidr=false`。
- **02 号票分支判定**：两次实测出口 IP（`136.121.29.35`）的 `googleCidr.matches(ip)` 均为 `false`（落在 Google 官方 `goog.json` CIDR 列表之外），因此 02 号票正式走 **分支 B**：固化 `Google-Agent` UA + 256-bit 一次性短时令牌 + 隐身 `404` 策略（不叠加 IP 拦截），并脱敏回写 `ADR-0016` 与 `spec.md`。
