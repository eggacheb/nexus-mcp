# 02: 上游 ImageContent 自动转内存型临时媒体链

**What to build:** 让 Gemini 网页版等会静默丢弃 `ImageContent` 的云端**连接器**也能正常查看**上游 MCP**（如 Playwright 截图等）返回的图片：存在活跃公网**隧道**时，由**协议层**自动将上游返回的 PNG / JPEG / WebP / GIF `ImageContent` 存入内存型**临时媒体链**（`/media/<token>`）并替换为带一次性下载链接的 `TextContent`，同时支持通过 `config.json` 配置单张与总内存上限。

**Blocked by:** `01-upstream-config-manager-and-tool-proxy`

**Status:** done

## 参考上下文

- 规格文档：`.scratch/upstream-mcp/spec.md`
- 关联 ADR：`docs/adr/0016-temporary-media-link.md`、`docs/adr/0017-http-only-upstream-aggregation.md`
- 既有实现参考：`src/mediaLinks.ts`、`src/mcpService.ts`、`tests/media-link.test.ts`

## 验收清单

- [x] `config.json` 新增可选 `upstreamMedia`（`{ maxImageMb?: number; maxTotalMb?: number }`），默认值 `{ maxImageMb: 20, maxTotalMb: 128 }`；校验范围 `maxImageMb` 为 `1..40`、`maxTotalMb` 为 `1..512` 且 `maxTotalMb >= maxImageMb`，越界或非法类型启动即报错，`saveConfig` 正确持久化并在省略时彻底删除旧键
- [x] 扩展 `MediaLinkStore` 与 `/media/<token>` 路由同时支持磁盘型（`kind: "file"`，保留内置 `read` 原有经执行层按需读取行为）与内存型（`kind: "buffer"`）条目，并**隔离两类条目的数量配额**（防止上游图片驱逐内置 `read` 条目）；`handleMediaRequest` 对 `kind: "buffer"` 直接响应内存 `Buffer`（带 `X-Content-Type-Options: nosniff`，且 `Content-Type` 严格取自魔数嗅探出的 4 种光栅规范 MIME，绝不盲信上游声明值）且不调用 `getExecutor()`，内存型复用 256-bit 随机一次性令牌、180 秒 TTL、消费即焚、`/media/<token>` 入口门禁与 `/media/***` 日志脱敏，并在 `stop()` 与 `revokeAllAuth()` 时清空
- [x] 内存型条目严格执行单张上限与总内存字节预算：超总预算时先清理过期项再按最旧淘汰，且字节预算淘汰**仅针对 `kind: "buffer"`**（绝不误删 `kind: "file"` 内置 `read` 条目），在 `consume`、过期清理、数量上限淘汰与 `clear` 等全部移除路径上精确扣减 `currentBufferBytes`；提供热更新上限方法（调小总预算时立即淘汰超出部分）供后续面板热配置复用
- [x] 通过 `01` 号票在 `server.ts` 包装层预留的结果转换钩子，仅在存在活跃公网**隧道**（可签发公网媒体链）时拦截上游返回的 `ImageContent`：先对声明 `mimeType` 小写归一化并剥离 `;` 后参数，非白名单 MIME（如 `image/svg+xml`）直接原样透传不建链；对光栅候选执行两阶段 Base64 预检——先校验原始字符串硬长度上限防清洗期 OOM，再仅剥离 ASCII 空白并校验严格匹配 `/^[A-Za-z0-9+/]*={0,2}$/` 且长度为 4 的倍数（拒绝 `data:...;base64,` 前缀），精确估算字节数后解码并二次校验 `buf.byteLength <= maxBytes`，最后严格校验 PNG / JPEG / WebP / GIF 光栅魔数；合法光栅图且 ≤ 单张上限时将该块替换为含魔数嗅探规范 MIME、字节数、一次性下载 URL、180 秒有效期与清理指引的 `TextContent`（多图逐张转换，单张超限/超预算仅降级该张不回滚已生成链接；`structuredContent` 双写以转换前无 `TextContent` 为准）；光栅图超单张上限、Base64 格式非法或魔数校验失败时替换为可读降级说明 `TextContent`
- [x] 无活跃公网**隧道**或 `--stdio` 模式下原样透传 `ImageContent` 不做转换
- [x] 补齐 `MediaLinkStore` 可注入时钟单测（180 秒 TTL 过期、单张/总字节预算淘汰与动态缩容）及端到端 `vitest` 验收（真实桩上游返回 `ImageContent` → `/media/<token>` 以魔数嗅探 MIME 逐字节无损下载与二次拉取 404 → 超限/畸形 Base64/MIME 伪造降级 → 无隧道/stdio 透传；遵循 `AGENTS.md` 先构建再 `vitest --pool=vmThreads`、禁 `.toBeInstanceOf(Error)` 与 `NEXUS_MCP_CONFIG` 隔离），并确保 `npm run check` 全绿

## Comments

- 已完成 `upstreamMedia` 配置校验与缺省清键（`src/config.ts`）、`MediaLinkStore` 双模式配额与字节预算隔离及热缩容（`src/mediaLinks.ts`）、上游光栅图两阶段 Base64 OOM 预检/魔数嗅探/独立降级转链（`src/upstreamMedia.ts`）、宽松 `UPSTREAM_CALL_TOOL_RESULT_SCHEMA` 透传（`src/upstreamManager.ts`）以及 `/media/<token>` 内存直出路由接入（`src/mcpService.ts`）。
- 补齐 `tests/media-link-store.test.ts` 与 `tests/upstream-media.test.ts`，`npm run check` 全绿（TS + Rust + smoke 全部通过）。
- Standards 与 Spec 双轴只读审查均返回 `No mandatory findings`（0 Blocker / 0 Major）。
