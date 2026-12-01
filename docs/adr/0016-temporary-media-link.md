# `read` 通过临时媒体链向远程计算机直传位图与 PDF

Status: accepted

将本地位图（PNG / JPEG / WebP / GIF）与 PDF（`application/pdf`）读取整合进现有 `read` 工具（维持「9 个稳定工具」极简面），但不走 MCP `ImageContent` 内联 base64，而是由**协议层**经**隧道**签发一次性、短时效（180 秒）的**临时媒体链**（`GET /media/<token>`），在纯 `TextContent` 中返回元信息、拉取地址以及「查看完毕后立即删除远程临时副本、后续按需再拉取」的清理指引，供已开启联网的云端远程计算机直接下载原件查看；所有磁盘嗅探、沙箱校验与按需字节读取仍完全留在**执行层**，严守 ADR-0001 单点权限边界。

## Considered Options

- **MCP 标准 `ImageContent` 内联返回（原 ADR-0015 方案）**：2026-11-30 阶段 1 实测证实 Gemini 网页版**连接器**（Google Connected Apps Platform）会无条件静默丢弃 `ImageContent`（连 70 B 1×1 PNG 亦被压平为纯文本），且 MCP `ImageContent` 不支持 PDF，因此搁置并由本决策取代（详见 `docs/research/gemini-web-mcp-image-content.md`）。
- **Google Drive REST API / 桌面版同步中转**：个人 `@gmail.com` 账号无法使用 Service Account（零存储配额报 `403 storageQuotaExceeded`），走 OAuth 需额外维护 Google Cloud 项目与凭据；Google Drive for Desktop 无官方 CLI 或同步完成回执 API（详见 `docs/research/google-drive-upload-api.md`）。
- **签发时由协议层预读整文件缓存在内存**：连续 `read` 多张高清原理图或 36 MB 器件 PDF 易造成 Node 进程内存峰值过高；改为按需拉取（`read` 仅返回元信息，`GET /media/<token>` 命中时消费令牌并向**执行层**取字节）可将常驻内存压至近零。

## Consequences

- **单文件上限与白名单**：纯字节魔数嗅探命中 PNG / JPEG / WebP / GIF 或 `%PDF-` 且体积 `≤ 40 MiB` 时进入**临时媒体链**分支；SVG 保持 UTF-8 文本源码读取，`.docx` 等其他二进制保持既有拦截，超 `40 MiB` 的普通大文本不受影响。
- **入口门禁与安全边界（与 ADR-0012 对齐）**：`GET /media/<token>` 叠加 256-bit 随机一次性令牌（消费即焚，内存表容量上限 64 条，TTL 180 秒仅约束开始拉取的截止时间、不中断传输中的响应流；方法校验先于令牌消费，非 `GET` 直接返隐身 `404` 且不消耗令牌；`stop()` 与 `revokeAllAuth()` 时同步清空令牌表；**服务日志**全局将 `/media/<token>` 路径脱敏为 `/media/***`，绝不输出令牌原文或 base64）；2026-12-01 经 Cloudflare 命名隧道实机拉取位图与 35.2 MiB PDF 核实，云端远程计算机出口地址落在 Google 官方 `goog.json` CIDR 列表之外（`google_cidr=false`，属非 `goog.json` 的云端出口网段），因此在默认 `ingressMode: "google"` 下正式固化为「`User-Agent` 含 `Google-Agent` + 256-bit 一次性短时令牌 + 隐身 `404`」（不叠加 Google IP 拦截），切至 `ingressMode: "any"` 时自动放宽为纯令牌校验；无效、过期或重复令牌一律返回极简隐身 `404`。
- **运行前置条件与活跃公网地址同步**：**临时媒体链**依赖活跃公网**隧道**与远程计算机联网；由 `src/index.ts` 为 `McpService` 绑定拉取式单一活跃公网 origin 提供器（指向 `TunnelCoordinator`，与 `setDynamicPublicUrls` 的 Host 白名单集合解耦：`mode === "none"` 时仅在配置了外部自管 `config.tunnelUrl` 时使用其 origin，Tailscale 仅在 `funnelActive === true` 时视为活跃），并经实时回调供 `read` 使用；未启用公网**隧道**（或本地 stdio 模式）时 `read` 返回可读提示说明需先开启**隧道**。
- **零新增 Rust 图像依赖**：不引入 `image` crate 或外部运行时，保持 `nexus-executor` 单二进制体积与 Windows / macOS 跨平台构建简洁。
