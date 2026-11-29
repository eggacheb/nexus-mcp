# 0012: 协议层入口门禁、配对锁与公网隐身响应

Status: accepted

## Context

`nexus-mcp` 通过公网**隧道**暴露给云端 AI **连接器**，证书进入公开 CT 日志后会收到全网无差别扫描；同时 2026-11-29 实测抓包发现：

1. Google Gemini 后端不仅从美国（`108.177.x.x`），也大量从台湾机房（`192.178.x.x`，同属 Google ASN `15169`）发请求，UA 精确为 `Google`（`/mcp`、`/.well-known/*`）或 `OpenAuth`（`/oauth/register`、`/oauth/token`），且授权后仍会周期性发送无凭据 `HEAD /mcp` 探测。
2. 用户浏览器提交 `/oauth/authorize` 表单时来自用户个人公网 IP（非 Google IP 段）且携带 `Origin: null`。
3. 此前 `/oauth/register` 满 200 淘汰最早**连接器**（存在未认证 DoS 风险），非 `/mcp` 路径的 `404` 暴露了 `/mcp` 路径名，公网 `/health` 免鉴权暴露了 `pid`/`buildId`/`version`。

## Decision

在**协议层**（`src/mcpService.ts`、`src/oauth.ts`、`src/panel.ts`）直接落地纵深防护，与 Cloudflare WAF 互补而非强依赖后者：

1. **可配置入口门禁（`ingressMode: "google" | "any"`，默认 `google`）**：默认即为 `google`，开箱直接把经**隧道**进入的公网流量锁死在 Google 官方来源（`CF-Connecting-IP` 仅在 loopback 直连时采信，须落在 Google 官方 CIDR 列表——启动读本地缓存并在后台走系统代理刷新 `gstatic.com/ipranges/goog.json`，离线回退内置快照——且精确匹配对应路径的 `Google`/`OpenAuth` UA）；本机直连不受限。需要接入 ChatGPT 等其他云端**连接器**时可在**面板**或 `config.json` 切到 `any`。
2. **配对锁（默认开启 + 5 分钟限时配对窗口）**：当 `oauth-store.json` 尚无已授权**连接器**时自动允许首次配对，首个**连接器**完成令牌签发后自动上锁；锁定期间公网发往 `/oauth/register` 与 `/oauth/authorize` 的请求一律回极简 `404`，仅在首次 0 已授权**连接器**或本地**面板**手动点击「开放配对 5 分钟」的开放态期间临时放行（并在开放态豁免 `/oauth/authorize` 的 Google IP 限制与 `Origin: null` 表单提交）。同时 `/oauth/register` 加按 IP 限速，且容量淘汰绝不挤掉持有活跃令牌的已授权**连接器**。
3. **公网全路径隐身 404 与探针头 `/health`**：未通过**入口门禁**、命中**配对锁**或未匹配路由（含未匹配 `/oauth/*` 与公网 `/favicon.ico`）的公网请求，一律返回极简 `404 {"error":"Not Found"}`（所有 `8787` 端口 JSON/HTML/`404` 响应统一附带 `X-Content-Type-Options: nosniff`、`Cache-Control: no-store`、`Referrer-Policy: no-referrer`、`X-Robots-Tag: noindex, nofollow`）。公网 `/health` 在 `google` 模式下同样隐身返回 `404`，仅当**面板**发起「公网可达性探测」并携带进程内随机生成的 `X-Nexus-Probe` 请求头（`safeEqual` 校验，严禁入日志）时返回 `200 {"ok":true}`；本机直连 `/health` 仍返回完整运行指纹。
4. **日志降噪与爆破隔离**：Google 正常的无凭据 `HEAD /mcp` 探测与门禁/配对锁拦截降级为 `DEBUG`（面板保留拦截计数）；真正携带错误凭据的 `invalid_token` 保持 `WARN` 并实施独立的按 IP 滑动窗口锁定，不误伤正常 OAuth 发现。

## Consequences

- `google` 模式下，对全网任何非 Google 扫描器而言，所有路径（含 `/`、`/health`、`/favicon.ico`、`/mcp`、`/oauth/*`）均表现为统一的空 `404`，无任何 MCP/OAuth 指纹泄露，且不破坏**面板**自带的公网可达性探测。
- 未来若新增非 Gemini **连接器**（如 ChatGPT），需在**面板**将**入口门禁**切回 `any` 并点击「开放配对 5 分钟」。
- 需定期随版本更新内置 Google CIDR 兜底快照，确保首次纯离线启动可用。
