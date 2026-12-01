# `read` 工具临时媒体链支持规格

Status: ready-for-agent

## Problem Statement

当前 `nexus-mcp` 的 `read` 工具仅支持 UTF-8 文本文件与目录列表。用户在写作论文或排查视觉效果时，经常需要云端 AI 直接查看**沙箱根**内的实物照片、高分辨率原理图/PCB 导出图、Word 排版渲染页图以及原厂器件数据手册 PDF，但现有路径存在两重障碍：

1. 直接调用 `read` 读取位图或 PDF 会被**执行层**的 NUL 字节检测按二进制文件拒绝。
2. 2026-11-30 实测与一手调研（`docs/research/gemini-web-mcp-image-content.md`）证实，Gemini 网页版**连接器**（Google Connected Apps Platform）会无条件静默丢弃 MCP 标准 `ImageContent`（连 70 B 的 1×1 PNG 亦被压平为纯文本），且 MCP `ImageContent` 本身不支持 PDF；而改走 Google Drive 上传 API 或桌面版同步又会引入额外的 Google Cloud 项目/OAuth 凭据维护成本或缺少同步完成回执（`docs/research/google-drive-upload-api.md`）。

## Solution

复用 `nexus-mcp` 现有的「9 个稳定工具」接口面与公网**隧道**，通过**临时媒体链**让已开启联网的云端远程计算机直接拉取**沙箱根**内的位图与 PDF 原件：

- **执行层**在打开**沙箱根**内的常规文件后，先读取文件头做纯字节魔数嗅探；仅当命中受支持白名单（PNG / JPEG / WebP / GIF / PDF）且体积不超过 `40 MiB` 时，返回紧凑媒体元信息（不回传整文件字节），其余文件（SVG、`.docx`、超过 `40 MiB` 的大文本与其他二进制）完全保持既有行为。
- **协议层**收到媒体元信息后，若当前已配置活跃公网**隧道**，即在内存登记一条一次性、有效期 `180 秒` 的**临时媒体链**（`GET /media/<token>`），在纯 `TextContent` 中返回元信息、拉取地址与简短拉取指引；若未启用公网**隧道**，返回可读提示告知需先开启**隧道**。
- 当远程计算机向 `GET /media/<token>` 发起下载时，**协议层**经**入口门禁**与一次性令牌校验后立刻核销令牌，并按需调用**执行层**读取原始文件字节回传 HTTP 二进制流（严守 ADR-0001 协议层不碰磁盘原则，常驻内存近零，且不中断正在传输中的大文件响应流）。
- **服务日志**仅记录媒体元信息与脱敏状态，严禁输出令牌原文或文件字节/base64 内容。

## User Stories

1. 作为在本地仓库写论文或做研发的使用者，我想直接让 AI 用 `read` 读取**沙箱根**内的 PNG / JPEG / WebP / GIF 位图（如实物照、高清原理图、PCB 导出图、Word 渲染页图），由远程计算机经**临时媒体链**拉取原图查看，无需每次手动拖拽上传。
2. 作为使用者，我想直接让 AI 用 `read` 读取**沙箱根**内不超过 `40 MiB` 的 PDF 原件（如 36 MB 器件数据手册），由远程计算机直接下载查阅图表与文字参数。
3. 作为使用者，我想在图片或 PDF 缺失扩展名或扩展名写错时，只要文件字节头命中受支持的魔数就能被正确识别，不因命名问题导致读取失败。
4. 作为使用者，我想让 SVG 文件继续按带行号的 UTF-8 文本源码返回，以便 AI 直接阅读和修改矢量图源码；让 `.docx` 及其他非白名单二进制文件维持既有拦截逻辑（避免 ZIP 魔数误判）。
5. 作为使用者，我想在 AI 习惯性携带合法 `offset` 或 `limit` 参数调用 `read` 读取位图或 PDF 时，工具静默忽略这两个分页参数并在返回元信息中注明，避免无意义的报错往返；同时非法参数（如 `offset=0`）仍按既有 schema 拒绝。
6. 作为使用者，我想在未开启公网**隧道**（或本地 stdio 模式）调用 `read` 读取位图/PDF 时，收到清晰的提示说明需先启用公网**隧道**，而不是拿到不可访问的 `127.0.0.1` 地址或崩溃。
7. 作为使用者，我想让每条**临时媒体链**在签发后有 `180 秒` 的充裕窗口等待远程计算机发起拉取，且一旦开始下载即使传输 36 MB 大文件耗时较长也不会被 TTL 中途掐断。
8. 作为服务维护者，我想确保**临时媒体链**严格阅后即焚（256-bit 随机令牌、下载命中即核销、超 `180 秒` 自动过期、内存登记表有容量上限），无效/过期/重复访问一律返回极简隐身 `404`，避免暴露任何文件或路径信息。
9. 作为服务维护者，我想确保新增的 `/media/<token>` 路由遵守现有**入口门禁**的双模式设计（默认 `google` 模式下校验来源 UA 及适用时的 Google IP，切至 `any` 模式时自动放宽为纯令牌校验），不破坏公网隐身防护基线。
10. 作为服务维护者，我想确保**协议层**始终不直接接触**沙箱根**文件系统（ADR-0001），且**服务日志**绝不泄露**临时媒体链**令牌原文或文件正文，同时不影响超过 `40 MiB` 的普通大文本文件分页读取。

## Implementation Decisions

依据 `docs/adr/0016-temporary-media-link.md`（并遵守 ADR-0001、0011、0012、0014），已拍板的核心设计如下：

1. **工具形态与参数契约**
   - 维持「9 个稳定工具」不变，复用现有 `read` 工具及其输入 schema（`path`、`offset?`、`limit?`），不新增独立读图或分享工具。
   - 同步更新 `read` 的工具描述与**面板**工具摘要（`TOOL_SUMMARY`），明确其支持文本文件、常见位图/PDF（通过**临时媒体链**）与目录列表，保持工具清单一致性校验通过。
   - `read` 命中位图或 PDF 时统一只返回纯 `TextContent`（不附带 MCP `ImageContent`，不引入 Rust `image` 缩放依赖）：
     - 首行沿用紧凑方括号元信息风格，如 `[媒体 <relPath> | <mime> | <size>；临时媒体链 180 秒内有效，单次拉取即焚]`（字节采用统一二进制 `B / KiB / MiB` 格式化；若传入合法 `offset`/`limit`，在首行注明 `已忽略 offset/limit`）。
     - 正文给出完整公网**临时媒体链** URL（`https://<活跃公网隧道主机>/media/<token>`）及简短拉取与清理指引：提醒远程计算机用合规 `Google-Agent` UA 下载查看，并在查看完毕后立即删除远程临时副本（后续有需要时再重新调用 `read` 拉取，不依赖远程环境自动销毁）。
     - 若当前无活跃公网**隧道**（既无配置隧道域名，也无活跃动态临时隧道 / Tailscale 域名），不签发无效的回环地址，直接返回可读提示说明需先在**面板**启用公网**隧道**。

2. **执行层纯字节魔数嗅探与按需拉取（严守 ADR-0001）**
   - **先嗅探后限大小**：在**执行层**打开**沙箱根**内常规文件后，仅先读取文件头前 16 字节做纯字节魔数嗅探（不依赖文件扩展名）：
     - 位图白名单：PNG（8 B）、JPEG（3 B）、GIF（`GIF87a`/`GIF89a`）、WebP（`RIFF....WEBP`）。
     - 文档白名单：PDF（`%PDF-`）。
     - 未命中白名单的文件（含 SVG、`.docx`、非 WEBP 的 RIFF、超过 `40 MiB` 的大文本及其他二进制）复用已打开的同一文件句柄继续走既有 UTF-8 文本分页 / NUL 拦截路径，消除二次打开与 TOCTOU。
   - **单文件 `40 MiB` 硬上限**：仅对命中媒体白名单的文件施加 `40 MiB`（`41,943,040` 字节）体积硬上限，超限时直接返回可读错误，不读入整文件。
   - **两阶段按需拉取（零常驻内存）**：
     - 阶段 A（`read` 探测）：命中媒体且 `≤ 40 MiB` 时，**执行层**不回传文件内容，仅返回固定 snake_case 元信息（`kind: "media"`、`mime_type`、`bytes`；若命中同目录规范化静默恢复，一并返回 `auto_matched_path` 供协议层记录恢复后的真实目标路径）。
     - 阶段 B（按需取字节）：**执行层**新增内部按需读取媒体字节的 IPC 操作（归属 `ordinary` 车道，仅在 `GET /media/<token>` 命中有效令牌时由**协议层**调用），重新走**沙箱根**双道校验、魔数复核与 `40 MiB` 上限检查（配合 `take(MAX_MEDIA_BYTES + 1)` 消除读盘期追加膨胀 TOCTOU）后返回文件字节（base64 编码经既有 stdio 单行 JSON 通道回传，**协议层**流式缓冲按 $O(N)$ 切行避免大行扫描卡顿），避免协议层直接碰磁盘，也避免连续 `read` 大文件撑爆协议层常驻内存。

3. **协议层临时媒体链存储与 HTTP 路由**
   - **一次性令牌管理**（独立模块封装，支持注入 `now()` 时钟便于单测）：
     - 使用密码学安全随机数生成 256-bit `base64url` 令牌。
     - 每条记录仅保存 `{ targetPath, relPath, mimeType, expectedBytes, expiresAt }`，TTL 固定 `180 秒`，内存表设硬容量上限（如 64 条，满时先清过期项再按最旧淘汰）。
     - **消费即焚与传输不中断**：`GET /media/<token>` 校验通过后立即从内存表原子移除令牌（确保并发或二次请求立刻失效），随后调用**执行层**取回字节并写入 HTTP 响应；传输过程不受 TTL 中途截断。
   - **HTTP 响应规范**：
     - 仅允许 `GET`（其他方法先于令牌消费直接返回隐身 `404`，避免误消耗有效令牌）；路由仅匹配合法单段令牌路径（`/^\/media\/[A-Za-z0-9_-]+$/`），且在服务 `stop()` 与 `revokeAllAuth()` 时同步清空内存令牌表。
     - 成功返回 `200 OK`，`Content-Type` 设为对应 MIME（`image/png`、`image/jpeg`、`image/webp`、`image/gif`、`application/pdf`），`Content-Length` 为实际字节数，并统一附带既有安全响应头（`X-Content-Type-Options: nosniff`、`Cache-Control: no-store`、`Referrer-Policy: no-referrer`、`X-Robots-Tag: noindex, nofollow`）。
     - 无效、过期、已消费或文件已消失/超限的令牌，对外统一返回极简隐身 `404`（不泄露文件存在性或内部路径）；路由内部使用局部 `try/catch` 兜底（不冒泡至顶层 JSON-RPC 500 错误），且在校验通过回传大文件前放宽单请求超时（`req.setTimeout(0); res.setTimeout(0)`）确保慢速传输不被 Node 默认 `requestTimeout` 中断。

4. **入口门禁适配（与 ADR-0012 对齐）**
   - 在默认 `ingressMode: "google"` 下，公网访问 `/media/<token>`：
     - 校验 `User-Agent` 包含 `Google-Agent`（匹配云端远程计算机 `curl` 固定 UA）。
     - 来源 IP 策略：若实现前实测确认云端远程计算机出口 IP 稳定落在 Google 官方 CIDR（`goog.json`）内，则同步要求匹配 Google CIDR；若实测落在 `goog.json` 之外，则在 `google` 模式下以 `Google-Agent` UA + 256-bit 一次性短时令牌 + 隐身 `404` 为准（并在实现时明确记录实测结果）。
   - 在 `ingressMode: "any"` 下，公网访问 `/media/<token>` 自动放宽为纯令牌校验（不限制 UA 与 IP），与既有门禁双模式语义一致；本机直连不受门禁限制。

5. **服务日志脱敏**
   - `read` 签发**临时媒体链**时，`tool.ok` 仅记录 `kind: "media"`、`mime`、`bytes`、`ttl_s: 180` 等元信息，**严禁记录令牌原文或完整带令牌 URL**。
   - `GET /media/<token>` 的访问与拦截日志（含 `DEBUG` 的 `http.req`、`ingress.block` 及 `INFO` 级 `media.served`）均通过统一路径脱敏函数将路径归一为 `/media/***`，确保在面板 `/api/logs`、磁盘日志、`stderr` 中均不出现令牌原文或文件字节/base64；`media.served` 记录客户端 `ip` 与 `google_cidr` 布尔判定结果以便实机门禁核对。

## Testing Decisions

好测试只验证外部可观察行为（给定真实文件与请求，断言工具返回文本、HTTP 下载状态与字节一致性、门禁拦截语义及日志脱敏），不绑定内部私有函数实现。复用项目既有 3 个公开测试缝隙并设 1 道真实实测门禁：

1. **主缝隙：HTTP 模式端到端（MCP `read` → `GET /media/<token>` → 服务日志）**
   - 公开入口：通过 `tests/support/server.ts`（`startServer`）拉起真实服务，MCP 客户端调用 `read` 取得**临时媒体链**，再通过 HTTP `fetch` 拉取并核对**服务日志**（复用 `tests/http.test.ts` 与 `tests/log.test.ts` 先例）。
   - 覆盖行为：PNG / JPEG / WebP / GIF / PDF 签发与逐字节无损下载；返回指引包含合规 UA 提示及「查看完毕后立即删除远程临时副本、按需再拉取」提醒；消费即焚（二次拉取回隐身 `404`）；无效令牌回隐身 `404`；未配置公网隧道时返回可读提示；合法 `offset`/`limit` 静默忽略并注明、非法 `offset=0` 仍被拒绝；SVG 保持文本源码、`.docx` 保持原拦截；**入口门禁** `google`/`any` 模式拦截与放行；`INFO` 与 `DEBUG` 级别下**服务日志**均不含令牌原文与 base64；`tests/panel.test.ts` 工具清单一致性通过。

2. **补充缝隙 A：执行层单行 JSON 协议入口（`handle_request_with_cancel`）**
   - 公开入口：`crates/executor/src/main_tests.rs` 既有协议入口。
   - 覆盖行为：无扩展名与假扩展名的 PNG / JPEG / WebP / GIF / PDF 纯魔数识别；`40 MiB` 媒体硬上限拦截且不误伤超过 `40 MiB` 的纯文本分页读取；SVG 文本与 `.docx`/非 WEBP RIFF 二进制分流；按需取字节 op 的正常读取、超限拦截、**沙箱根**越界与逃逸符号链接拒绝。

3. **补充缝隙 B：入口门禁与令牌时效纯内存单测**
   - 公开入口：`tests/ingress-guard.test.ts` 的 `IngressGuard.enforceIngressGate` 与注入 `now()` 时钟的临时媒体链存储公开接口。
   - 覆盖行为：180 秒 TTL 精确边界过期、容量上限淘汰、以及 `google` / `any` 模式下 `/media/<token>` 的 UA / IP / 隐身 `404` 策略矩阵。

4. **真实实测门禁（远程计算机经公网隧道直拉）**
   - 经用户确认热切换后，在当前 Gemini 网页版中调用 `read("示例图片2.png")` 与一份真实器件 PDF，由远程计算机直接 `curl` 拉取**临时媒体链**、查看画面与内容并立即删除远程临时副本，同时核实远程计算机出口 IP 与 `goog.json` 的匹配实况。

## Out of Scope

- 不新增独立读图/分享工具，不改动其他 8 个工具。
- 不返回 MCP `ImageContent`，不引入 Rust `image` crate 或任何图像缩放/重编码依赖。
- 不支持 `.docx`、`.mp4` 音视频或 BMP/TIFF/AVIF/HEIC 等非白名单二进制文件的**临时媒体链**（`.docx` 继续由用户本机脚本链路处理，SVG 维持 UTF-8 文本读取）。
- 不提供持久化媒体链接、多次下载链接或外部云盘（Google Drive / 对象存储）上传集成。
- 不新增 `config.json` 配置项或**面板**设置表单控件（白名单、`40 MiB` 上限与 `180 秒` TTL 均为内置常量）。

## Further Notes

- **已核实的运行态事实（2026-12-01 Cloudflare 隧道实测）**：经 Cloudflare 命名隧道实机拉取位图与 35.2 MiB PDF 核实，云端远程计算机出口地址位于 Google 官方 `goog.json` CIDR 列表之外（`google_cidr=false`，属非 `goog.json` 的云端出口网段），因此 `ingressMode: "google"` 下 `/media/<token>` 正式固化为「`Google-Agent` UA + 256-bit 一次性短时令牌 + 隐身 `404`」（不叠加 IP 拦截），结论已同步回写 `ADR-0016` 与 01 号票 `## Comments`。
- **动态隧道地址同步**：在 `src/index.ts` 为 `McpService` 绑定拉取式单一活跃公网 origin 提供器（指向 `TunnelCoordinator`，`new URL(ensureHttpUrl(raw)).origin` 归一，与 `setDynamicPublicUrls` 的 Host 白名单集合解耦：`mode === "none"` 时若配了外部自管 `config.tunnelUrl` 则用其 origin 否则返回 `undefined`，`mode === "tailscale"` 仅在 `funnelActive === true` 时视为活跃），签发**临时媒体链**通过实时动态回调拉取当前活跃公网 origin，避免静态 `baseUrl` 快照过期、启动漏推、未开启的 Tailscale 域名劫持或残留旧配置抢占。
- **跨平台构建门禁**：全部改动须继续通过 Windows 本地 `npm run check` 与 macOS 交叉检查门禁（`cargo clippy --manifest-path crates/Cargo.toml --target aarch64-apple-darwin --all-targets -- -D warnings`）。
