# `nexus-mcp` 代码层安全加固调研

> 调研日期：2026-11-29。聚焦 **应用代码自身（`src/mcpService.ts`、`src/oauth.ts`、`src/panel.ts`）** 可直接落地的安全措施（不依赖 Cloudflare 后台配置），结合 `src/oauth.ts` / `src/mcpService.ts` 现状审计与 MCP / OWASP / RFC 一手规范。

## 1. 现状审计：已做得好的 vs. 发现的真实缺口

`nexus-mcp` 已有扎实基础：`127.0.0.1` 绑定、`timingSafeEqual`、令牌与客户端密钥全部 SHA-256 哈希落盘、OAuth 2.1 PKCE 强制 `S256`、`refresh_token` 轮换、`/oauth/authorize` 令牌输错每 IP 每分钟 5 次限速（`src/oauth.ts:26-27`）、仅 loopback 时信任 `CF-Connecting-IP`（`src/oauth.ts:84-93`）、`X-Frame-Options: DENY` / `CSP` / `Referrer-Policy: no-referrer`。

但逐行审计后发现 **6 个可以直接在代码层修掉的真实安全/信息泄露缺口**：

| 优先级 | 缺口（现状源码位置） | 风险 | 代码层修复方案与一手依据 |
| --- | --- | --- | --- |
| **P0** | **`/oauth/register` 无速率限制且满 200 挤掉最老客户端**（`src/oauth.ts:352-359`） | 未认证攻击者发 200 次 `POST /oauth/register` 即可把你已授权的 Gemini / ChatGPT 客户端挤掉（强制登出 DoS） | ① `/oauth/register` 加按 IP 限速（[RFC 7591 §3](https://www.rfc-editor.org/rfc/rfc7591.html)）；② 淘汰时**绝不淘汰持有活跃 token 的已授权客户端**，只先清理未完成授权的僵尸注册（[RFC 7591 §5](https://www.rfc-editor.org/rfc/rfc7591.html)）；③ 增加「**配对锁**」开关（`allowNewClients: false`），配对完成后在面板一键锁定新客户端注册与 `/oauth/authorize`（回 `403`），已授权客户端照常刷新令牌（[IETF Approval-Based DCR Draft](https://www.ietf.org/archive/id/draft-dellaert-oauth-approval-based-dcr-00.html)）。 |
| **P0** | **`/mcp` 缺少 `invalid_token` 独立爆破限速与 `tools/call` 限流**（`src/mcpService.ts:440-447`） | 攻击者可高速尝试静态 Bearer 或伪造 token；且目前无法区分正常 OAuth 发现与暴力试探 | 按 [RFC 6750 §3.1](https://www.rfc-editor.org/rfc/rfc6750.html) 严格区分 `missing_credentials`（合法 OAuth 发现）与 `invalid_token`（带了错误令牌的试探）：对 `invalid_token` 建紧致按 IP 滑动窗口锁定（如每分钟 10 次锁 5 分钟），对 `missing_credentials` 用宽松限流，避免误伤 Gemini 握手（[OWASP API4:2023](https://api-security.owasp.org/editions/2023/en/0xa4-unrestricted-resource-consumption/)；[MCP TS SDK #3124](https://github.com/modelcontextprotocol/typescript-sdk/issues/3124)）。 |
| **P1** | **`404` 与 `/health` 对公网泄露内部信息**（`src/mcpService.ts:423-438`） | 扫 `/` 会收到 `{"error":"MCP 端点只有 /mcp，当前请求的是 /"}`，直接把 `/mcp` 路径告诉扫描器；`/health` 对公网免鉴权暴露 `pid` / `buildId` / `version`（[CWE-200](https://cwe.mitre.org/data/definitions/200.html)） | ① 非匹配路径一律回极简 `404 {"error":"Not Found"}`（[OWASP Error Handling](https://cheatsheetseries.owasp.org/cheatsheets/Error_Handling_Cheat_Sheet.html)）；② `/health` 检测到代理转发头（公网流量）时仅回 `{"ok":true}`，仅本机直连返回完整运行指纹（[CVE-2026-63098](https://www.sentinelone.com/vulnerability-database/cve-2026-63098/)）。 |
| **P1** | **`Origin` / `Host` 头校验仅在 `token` 为空时生效**（`src/mcpService.ts:123-146`） | 配了 `token` 后跳过 `Origin` 与 `Host` 校验，未按 MCP 规范防御 DNS Rebinding | 按 MCP Streamable HTTP 规范：若请求带 `Origin` 头且不在允许列表（本机 + 配置公网域名）直接回 `403`（不拦截无 `Origin` 的非浏览器客户端）；`Host` 头白名单允许 `127.0.0.1`/`localhost` + 当前配置隧道域名（[MCP Streamable HTTP](https://modelcontextprotocol.io/specification/draft/basic/transports/streamable-http)；[OWASP MCP Security](https://cheatsheetseries.owasp.org/cheatsheets/MCP_Security_Cheat_Sheet.html)；[MCP TS SDK HTTP Serving](https://ts.sdk.modelcontextprotocol.io/v2/serving/http.html)）。 |
| **P1** | **缺少全局安全响应头与 `auth.deny` 来源日志**（`src/mcpService.ts:442`、`src/httpHelpers.ts`） | 无法从日志一眼判断 `401` 是 Gemini 还是公网扫描器；缺 `nosniff` / `noindex` 头 | ① 全局 JSON/404 响应补 `X-Content-Type-Options: nosniff`、`Cache-Control: no-store`、`Referrer-Policy: no-referrer`、`X-Robots-Tag: noindex, nofollow`（[OWASP HTTP Headers](https://cheatsheetseries.owasp.org/cheatsheets/HTTP_Headers_Cheat_Sheet.html)；[Google Search Central](https://developers.google.com/search/docs/crawling-indexing/robots-meta-tag)）；② `auth.deny` 记录 `method`、`country`（`cf-ipcountry`）与截断 `ua`（不记令牌）。 |
| **P2** | **缺少面板「一键吊销全部授权」紧急开关 & Refresh Token 重放家族吊销** | 怀疑令牌泄露时需手动删 `oauth-store.json` 并重启 | ① 在本地面板（`8788`）加「吊销全部 OAuth 授权与会话」按钮，即时清空 `oauth-store.json` + 内存 token 表与会话（参考 [RFC 7009 §3](https://www.rfc-editor.org/rfc/rfc7009.html)）；② `refresh_token` 轮换记录家族 ID，若旧 refresh token 被二次重放则整家族吊销（[RFC 9700 §4.14.2](https://www.rfc-editor.org/rfc/rfc9700.html)）。 |

## 2. 长期演进参考（MCP `2026-07-28` 规范动向）

- MCP `2026-07-28` 已正式将动态客户端注册（DCR / RFC 7591）标记为 deprecated（保留至少 12 个月兼容），推荐转向 **Client ID Metadata Documents (CIMD)**，从源头消除匿名客户端写入服务端状态的问题（[MCP Client Registration](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization/client-registration)）。现阶段 Gemini / ChatGPT 连接器仍走 DCR，因此上述 **配对锁 + 限速 + 不淘汰已授权客户端** 是当下最实用的代码层防线。
- Node.js HTTP 服务器侧建议显式设置 `headersTimeout`、`requestTimeout`、`keepAliveTimeout` 防止慢速连接（Slowloris）占用句柄（[Node.js Security Best Practices](https://nodejs.org/learn/getting-started/security-best-practices)）。
