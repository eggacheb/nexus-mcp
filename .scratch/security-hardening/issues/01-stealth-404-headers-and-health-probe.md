# 01: 全路径隐身 404、全局安全响应头与 `/health` 探针头

**What to build:** 在 `config.json` 中引入 `ingressMode`（`"google" | "any"`，默认 `"google"`）；让 `8787` 端口所有 JSON、HTML 与 `404` 响应（含 `oauth.ts` 内部响应）统一附带全局安全响应头，并将所有未匹配路径（含未匹配 `/oauth/*`）收敛为极简 `404 {"error":"Not Found"}`；沉淀统一的公网/本机直连及来源 IP 判定（`CF-Connecting-IP` 仅在 loopback 时采信）；为进程生成随机 `X-Nexus-Probe` 探针令牌，使公网 `/health` 在 `google` 模式下仅对携带匹配探针头的**面板**探测返回 `200 {"ok":true}`（否则返回极简 `404`），本机直连保留完整运行指纹。

**Blocked by:** None (可立即开工)

**Status:** done

- [x] `config.json` 与运行时配置模型支持 `ingressMode: "google" | "any"`，缺省时默认为 `"google"`。
- [x] `8787` 端口所有 JSON、HTML 与 `404` 响应（涵盖 `mcpService.ts` 与 `oauth.ts` 内部的 `sendJson`/`sendHtml`）均附带 `X-Content-Type-Options: nosniff`、`Cache-Control: no-store`、`Referrer-Policy: no-referrer`、`X-Robots-Tag: noindex, nofollow`。
- [x] `8787` 端口所有未匹配路径（含原 `oauth.ts` 返回 `405` 的未匹配 `/oauth/*`）统一返回 `404` 且响应体严格为 `{"error":"Not Found"}`，不再泄露 `/mcp` 等端点线索。
- [x] 沉淀公共的公网流量判定与来源 IP 提取：仅 socket 为 loopback 时采信 `CF-Connecting-IP`；非 loopback 直连直接取 `socket.remoteAddress`。
- [x] 进程启动生成随机 `X-Nexus-Probe` 令牌并通过 `McpService` 暴露给 `panel.ts` / `status.ts`（严禁将 `X-Nexus-Probe` 记入**服务日志**）；本机直连 `/health` 仍返回包含 `pid` / `buildId` / `version` 的完整运行指纹。
- [x] 公网 `/health` 在 `google` 模式下：携带匹配 `X-Nexus-Probe`（使用恒定时间比较 `safeEqual`）时返回 `200 {"ok":true}`，未携带或不匹配时返回极简 `404 {"error":"Not Found"}`；在 `any` 模式下返回 `200 {"ok":true}`（不泄露运行指纹）。
- [x] 本地**面板**的公网可达性探测（`probePublicTunnel` / `probeEndpoint`）透传当前进程的 `X-Nexus-Probe` 请求头，在 `google` 模式下仍能正常判定公网可达，且不驱动只读本地信号的**状态灯**。
- [x] 在 `tests/support/server.ts` 主缝隙补齐上述端到端测试，并同步更新既有测试中对旧中文 `404` 文案或 `/oauth/*` `405` 的断言，全量测试通过。

## Comments

- 实现：`src/config.ts` 新增 `IngressMode`（默认 `"google"`）与 `normalizeIngressMode`；`src/httpHelpers.ts` 统一沉淀 `SECURITY_HEADERS`、`sendJson`/`sendHtml`/`sendStealthNotFound` 与 `isPublicRequest`/`extractClientIp`；`src/oauth.ts` 收敛复用 `httpHelpers.ts` 并将未匹配 `/oauth*` 收敛为极简 `404`；`src/mcpService.ts` 生成进程随机 `probeSecret` 并实现 `/health` 本机指纹 vs 公网探针头隐身逻辑；`src/status.ts` 与 `src/panel.ts` 透传 `X-Nexus-Probe`。
- 验收测试映射（`tests/security-hardening.test.ts` + 全量 18 个测试文件 202/202 通过）：
  - 全局安全头与极简 `404`（含未匹配 `/oauth/*`）：`Ticket 01 > 8787 未匹配路径与未匹配 /oauth/* 统一返回极简 404 {"error":"Not Found"} 并带全局安全头`
  - `ingressMode` 默认 `google` / `any`、本机指纹与公网 `/health` 探针校验、日志脱敏：`Ticket 01 > 本机直连 /health 返回完整运行指纹；公网 /health 在默认 google 模式下无探针头回 404，在 any 模式下回 200 {"ok":true} 且不泄露指纹`
  - 面板公网可达性探测透传 `X-Nexus-Probe` 且不入日志：`Ticket 01 > 面板公网可达性探测在 google 模式下透传 X-Nexus-Probe 返回 200，且不写入服务日志`
