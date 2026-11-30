# `temporary-media-link` 规划对话导出

- 导出日期：2026-11-30
- 对应规格：`nexus-mcp/.scratch/temporary-media-link/spec.md`
- 对应决策：`nexus-mcp/docs/adr/0016-temporary-media-link.md`（取代 `docs/adr/0015-read-image-support.md`）

## 1. 背景与前序实测结论

1. 原方案 `read-image-support`（ADR-0015）已完成 01 号票（`ImageContent` 最小透传），通过 TDD、双轴审查与 1 轮聚焦复核并热切换至本机服务；但在 Gemini 网页版**连接器**实测中，先后读取 `示例图片2.png`（920 KiB）、`示例图片.png`（1.6 MiB）和 `70 B` 1×1 PNG 探针，模型侧均只收到 `TextContent` 首行，`ImageContent` 被连接器无条件静默丢弃。
2. 一手联网调研（`docs/research/gemini-web-mcp-image-content.md`）确认此为 Google Connected Apps Platform 平台级限制且无协议级绕过方案；按用户指令已回滚 01 号票代码至基线 `4a82e9d78074866f1c1346ed9f652ed0a314d7e3`、重新热切换、归档原规格与票据并提交推送（`33f6de7`）。
3. 随后调研了 Google Drive 上传 API / 桌面版同步 / `rclone` 路线（`docs/research/google-drive-upload-api.md`）：个人 `@gmail.com` 账号无法用 Service Account（零存储配额报 `403 storageQuotaExceeded`），OAuth 需单独建并维护 Google Cloud 项目与凭据，Google Drive for Desktop 无官方 CLI 或同步完成回执 API。
4. 用户已开启远程计算机出站联网（实测 `curl -sI https://www.google.com` 返回 `HTTP/2 200`），拍板采用**远程计算机出站联网 + `nexus-mcp` 一次性临时媒体链直拉**路线，放弃 Google Drive 中转。

## 2. 用户拍板的关键决策与边界

1. **工具面与返回形态**：维持「9 个稳定工具」不变，复用现有 `read` 工具，返回纯 `TextContent`（不返回 MCP `ImageContent`，不引入 Rust `image` crate）。合法 `offset`/`limit` 静默忽略并在首行注明，非法 `offset=0` 仍按 schema 拒绝；无活跃公网**隧道**时返回可读提示告知先启用**隧道**。
2. **文件白名单与单文件体积上限**：基于用户实际毕业设计仓库资产（实物照、高清原理图/PCB 导出图、Word 渲染页图以及 10 份原厂器件 PDF，其中最大 1 份 PDF 为 36 MB、其余数份十几 MB、剩下小于 10 MB），采用纯字节魔数嗅探（不依赖扩展名），白名单为 **PNG / JPEG / WebP / GIF + PDF（`%PDF-`）**，单文件硬上限设为 **`40 MiB`**（`41,943,040` 字节）。SVG 保持 UTF-8 文本源码，`.docx` 等非白名单二进制保持原拦截（用户本机已有 `markitdown` / `pandoc` / `render_docx_pages.py` 三层链路），超过 `40 MiB` 的大文本不受影响。
3. **ADR-0001 按需拉取架构**：**协议层**始终不直接接触**沙箱根**磁盘。`read` 阶段**执行层**仅探测魔数与体积并返回紧凑元信息（`kind: "media"`、`mime_type`、`bytes`）；`GET /media/<token>` 命中时**协议层**立即原子核销令牌并调用**执行层**内部按需读字节 IPC 回传二进制流，常驻内存近零。
4. **时效、安全与远程副本清理**：
   - 256-bit `base64url` 一次性随机令牌，内存登记表上限 `64` 条，消费即焚。
   - **TTL 固定 `180 秒`**（考虑 36 MB PDF 上传/下载准备时间），且仅约束开始拉取的截止时间，不中断已在传输中的响应流。
   - 无效/过期/已消费/文件失效统一返回极简隐身 `404`；非 `GET` 方法一律隐身 `404`。
   - **服务日志**三路脱敏（面板 `/api/logs`、磁盘日志、`stderr` 及 `DEBUG` `http.req`）：路径脱敏为 `/media/***`，绝不输出令牌原文或 base64。
   - **入口门禁**：`ingressMode: "google"` 校验 `User-Agent` 包含 `Google-Agent`（远程计算机 `curl` 固定 UA）；远程计算机出口 IP 是否稳定落入 `goog.json` 将在 01 号票实机拉取门禁时核实，再在 02 号票固化最终 IP 策略；`ingressMode: "any"` 自动放宽为纯令牌校验。
   - **远程临时副本清理提醒**：用户指出远程计算机默认约 24 小时才自动销毁，拍板在 `read` 返回的拉取指引中明确提醒 Agent 查看完毕后立即删除远程临时副本、后续有需要时再重新调用 `read` 拉取，并已写入 `spec.md` 与 01 号票验收清单。
5. **领域术语与历史审查避坑复用**：
   - `GLOSSARY.md` 已新增**临时媒体链**（`_Avoid_: 图床、公网直链、分享链接`）。
   - 从归档的 `read-image-support` 01 号票双轴审查沉淀中直接复用 4 项具体防坑要求：单句柄归还 `prefix` 消除二次打开与 TOCTOU、`formatBinaryBytes` 处理 `1023.5–1024 KiB` 进位边界、`try_reserve` 防大内存分配 panic、三路日志脱敏断言。

## 3. 确认的测试缝隙与拆票结构

- 用户确认复用 3 组公开测试缝隙（HTTP 端到端、`handle_request_with_cancel` 执行层单行 JSON 入口、`IngressGuard` + 注入 `now()` 令牌纯内存单测）+ 1 道实机拉取门禁。
- 用户确认拆为 2 张垂直切片任务票：`01-temporary-media-link-core-and-live-gate.md`（无阻塞，含实机拉取门禁与出口 IP 实测）→ `02-media-ingress-hardening-and-boundary-tests.md`（`Blocked by: 01`）。
