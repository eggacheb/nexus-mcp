# Cloudflare 隧道与自建 MCP 端点安全调研

> 调研日期：2026-11-29。面向 `nexus-mcp` 通过 Cloudflare 命名隧道（`cloudflared`）暴露给云端 AI 连接器（Gemini 自定义 MCP / ChatGPT 连接器）的生产场景，全部结论基于 Cloudflare 官方文档与 MCP / RFC 一手规范。

## 1. 先定心：日志里频繁出现 `[WARN] [auth.deny] status=401 reason=missing_credentials` 是被攻击了吗？

**结论：不是账号失守，也没有出现密码/令牌爆破。** 结合 `nexus-mcp/src/mcpService.ts` 源码与 MCP 规范可以确认三件事：

1. **所有随机路径扫描器根本不会触发 `auth.deny`**：`src/mcpService.ts` 在鉴权之前就拦截了非 `/mcp` 路径，直接返回 `404` 且不写 `auth.deny` 日志。也就是说，日志里每一条 `auth.deny` 都精确打在 `/mcp` 端点上。
2. **零 `invalid_token`**：日志中没有任何 `reason=invalid_token` 记录，说明没有人猜中、泄露或暴力尝试你的 Bearer / OAuth 令牌。
3. **不带凭据打 `/mcp` 拿 `401` 是 MCP OAuth 2.1 的标准握手流程**：
   - 根据最新 MCP 授权规范（`2026-07-28`），合规的 MCP 客户端不硬编码授权端点，而是**主动向 `/mcp` 发一条不带凭据的请求**，依赖服务端返回 `HTTP 401 Unauthorized` + `WWW-Authenticate: Bearer resource_metadata="..."`（[MCP Authorization Spec 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization)；[MCP Authorization Server Discovery 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization/authorization-server-discovery)；[RFC 9728](https://www.rfc-editor.org/rfc/rfc9728?utm_source=webpixie.io)）。
   - 在 `2025-11-25` 及以前的会话模式（`Mcp-Session-Id`）下，空闲会话被清理后客户端收到 `404 session.not_found`，也会立刻重新走初始化与无凭据探测/刷新令牌流程（[MCP Transports Spec 2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports)）。你日志中多组 `session.not_found` → 同秒出现 `auth.deny missing_credentials` → `oauth.token.issue grant=refresh_token` 正是 Gemini 正常的重连握手。
4. **为什么新开的 CF 隧道域名也会立刻收到公网探测？**
   - Cloudflare 会自动为代理域名签发免费 Universal SSL 证书（[Free Universal SSL/TLS certificates](https://developers.cloudflare.com/ssl/edge-certificates/universal-ssl/)），所有受信任证书都会写入公开只增的 **Certificate Transparency (CT) 日志**（[Certificate Transparency Monitoring](https://developers.cloudflare.com/ssl/edge-certificates/additional-options/certificate-transparency-monitoring/)；[Cloudflare Blog](https://blog.cloudflare.com/unauthorized-issuance-of-certificates-for-1-1-1-1/)）。
   - 全网自动化爬虫实时监听 CT 日志，几分钟内就会发现新子域名并扫描 `/`、`/wp-login.php` 等常见路径（[Free Subdomain Finder](https://hackproofhacks.com/tools/subdomain-finder/)）。目前 `nexus-mcp` 在 `auth.deny` 中没有记录 `method`、`cf-ipcountry` 和 `user-agent`，导致你单看日志分不清哪些是 Gemini 正常探测、哪些是公网扫描器。

---

## 2. Cloudflare 免费版可直接落地的边缘防护

Cloudflare Free 计划提供 **5 条 WAF Custom Rules**（不支持 `matches` 正则和 `Log` 动作，支持 `eq` / `in {}` / `starts_with()` 等）与 **1 条 Rate Limiting Rule**（仅支持按 `http.request.uri.path` 与 `cf.client.bot` 匹配，按源 IP 每 **10 秒**计数、封禁 **10 秒**，不支持按响应码 `401` 计数——该能力需 Business 及以上）（[Custom rules](https://developers.cloudflare.com/waf/custom-rules/)；[Rate limiting rules](https://developers.cloudflare.com/waf/rate-limiting-rules/)；[Rate limiting parameters](https://developers.cloudflare.com/waf/rate-limiting-rules/parameters/)）。

### 规则 1：WAF 路径白名单（把所有非 MCP / OAuth 路径挡在 Cloudflare 边缘）

在 Cloudflare Dashboard → **Security → WAF → Custom rules** 新建 1 条 `Block` 规则（把 `<你的域名>` 替换为实际隧道域名，如 `nexus.example.com`；注意逻辑运算符必须小写，`starts_with()` 用函数写法）（[Functions reference](https://developers.cloudflare.com/ruleset-engine/rules-language/functions/)；[Operators](https://developers.cloudflare.com/ruleset-engine/rules-language/operators/)）：

```text
(http.host eq "nexus.example.com" and not (
  http.request.uri.path in {"/mcp" "/oauth/authorize" "/oauth/token" "/oauth/register" "/health" "/favicon.ico"} or
  starts_with(http.request.uri.path, "/.well-known/")
))
```

效果：`/`、`/wp-login.php`、`/.env`、`/admin` 等全网扫描流量在 Cloudflare 边缘直接被 `Block`，根本不会穿过 `cloudflared` 进入你本机。

### 规则 2：Rate Limiting（边缘限速，防爆破与刷量）

在 **Security → WAF → Rate limiting rules** 用掉免费版唯一的 1 条限速规则，覆盖鉴权与 MCP 入口（阈值设宽松些以免误伤正常并发工具调用，例如每 10 秒单 IP 超过 60 次则 `Block` 429 持续 10 秒）（[Rate limiting rules](https://developers.cloudflare.com/waf/rate-limiting-rules/)）：

```text
(http.request.uri.path in {"/oauth/token" "/oauth/authorize" "/oauth/register" "/mcp"})
```

### 可选：国家/地区过滤的注意点

- 如需按国家过滤，应使用 `ip.src.country`（旧字段 `ip.geoip.country` 与 `ip.geoip.asnum` 已被官方弃用）（[ip.src.country](https://developers.cloudflare.com/ruleset-engine/rules-language/fields/reference/ip.src.country/)；[ip.src.asnum](https://developers.cloudflare.com/ruleset-engine/rules-language/fields/reference/ip.src.asnum/)）。
- **切勿只放行中国/香港**：Gemini / ChatGPT 服务端调用来自美国及全球云数据中心，如果封掉 `"US"` 等云区域会直接断连。

### 排查流量来源

- **Security Events**（免费版保留 31 天 / 最多查 30 天，抽样日志）：看被 WAF / 限速拦下的请求（[Security Events](https://developers.cloudflare.com/waf/analytics/security-events/)）。
- **Security Analytics**（免费版保留 31 天 / 最多查 30 天，抽样日志）：看全部请求（包含源站返回的 `401`），可直接按路径、国家、ASN、User-Agent 确认这些 `401` 是否来自 Google（ASN `15169`）（[Security Analytics](https://developers.cloudflare.com/waf/analytics/security-analytics/)）。

---

## 3. 千万不要开的坑（会把 Gemini / ChatGPT 连接器打断）

1. **不要开免费版 Bot Fight Mode**：官方明确说明它“默认激进、会向 API 流量下发 JS 挑战”，服务端 MCP 客户端无法执行浏览器 JS，且免费版 BFM **无法通过 WAF `Skip` 规则放行**（[Get started with Bot Fight Mode](https://developers.cloudflare.com/bots/get-started/bot-fight-mode/)；[Handle False Positives](https://developers.cloudflare.com/bots/troubleshooting/false-positives/)）。（即使是付费版 Super Bot Fight Mode，也必须把 `Definitely Automated` 设为 `Allow`，否则会以 `websocket: bad handshake` 打断 Cloudflare Tunnel 自身连接，[Super Bot Fight Mode](https://developers.cloudflare.com/bots/get-started/super-bot-fight-mode/)。）
2. **不要在 `/mcp` 前面套 Cloudflare Access 交互式登录或 Managed OAuth**：
   - 普通 Access `Allow` 策略会返回 `302` 跳转到登录页，破坏 MCP OAuth 2.1 的 `401` + `WWW-Authenticate` 发现流程（[Managed OAuth](https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/managed-oauth/)）。
   - Service Token 需要客户端注入 `CF-Access-Client-Id` / `CF-Access-Client-Secret` 自定义头，云端 OAuth 2.1 连接器无法配置（[Service tokens](https://developers.cloudflare.com/cloudflare-one/access-controls/service-credentials/service-tokens/)）；Access mTLS 不包含在免费版且云端多租户 AI 不会出示你的自签客户端证书（[Mutual TLS](https://developers.cloudflare.com/cloudflare-one/access-controls/service-credentials/mutual-tls-authentication/)）。
   - Cloudflare 2026 年推出的 **Managed OAuth (Beta)** 官方文档明确警告：*如果源站已经自带 OAuth 2.1 服务并依赖自己的 `WWW-Authenticate` 响应头，不要开启 Managed OAuth，否则会覆盖源站的 `401` 行为*（[Managed OAuth](https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/managed-oauth/)）。
3. **不要指望纯静态 IP 白名单或“隐藏随机路径”**：
   - OpenAI 官方文档明确指出 `ChatGPT connectors` 出口 IP 会动态变化且为全租户共享，不能替代鉴权（[OpenAI IP Egress Ranges](https://developers.openai.com/api/docs/guides/ip-addresses)）；Google 仅在企业版 Gemini Enterprise 提供静态出口 IP / VPC Egress Agent Gateway，消费版 Gemini 无固定出口 IP 承诺（[Gemini Static IP Egress](https://docs.cloud.google.com/gemini/enterprise/docs/connectors/configure-static-ip-egress)；[Gemini Custom MCP VPC](https://docs.cloud.google.com/gemini/enterprise/docs/connectors/custom-mcp-server/set-up-vpc-custom-mcp-server)）。
   - 按 RFC 9728，自定义路径如 `/secret/mcp` 必须在 `/.well-known/oauth-protected-resource/secret/mcp` 暴露元数据，且 `WWW-Authenticate` 会直接回显该地址，路径本身无法保密，路由配错还会破坏合规客户端（[RFC 9728](https://www.rfc-editor.org/rfc/rfc9728?utm_source=webpixie.io)；[MCP Authorization Server Discovery 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization/authorization-server-discovery)）。

---

## 4. 公网接入方案安全对比

| 维度 | Cloudflare Tunnel (`cloudflared`) | Tailscale Funnel (`tailscale funnel`) | 私有 Tailscale (`tailscale serve`) |
| --- | --- | --- | --- |
| 云端 AI 可达 | **是**（公网 HTTPS，本机零入站端口，仅出站 `7844` TCP/UDP）（[Tunnel with firewall](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/configure-tunnels/tunnel-with-firewall/)） | **是**（公网 HTTPS `*.ts.net`）（[Tailscale Funnel CLI](https://tailscale.com/docs/reference/tailscale-cli/funnel)） | **否**（仅 Tailnet 内可达，云端 AI 连不上）（[Tailscale Serve](https://tailscale.com/docs/features/tailscale-serve)） |
| 边缘防护 | **强**：免费版 WAF 5 条 + 限速 1 条 + DDoS + Security Analytics（[Custom rules](https://developers.cloudflare.com/waf/custom-rules/)） | **无**：不走 Tailscale ACL、不带身份头、无边缘 WAF/限速，官方定位为临时分享（[Funnel vs. sharing](https://tailscale.com/docs/reference/funnel-vs-sharing)） | **强**：WireGuard + Tailnet ACL |
| 结论 | **云端 AI 场景最优方案**（配齐 WAF 白名单 + 源站 OAuth 2.1） | 仅适合临时测试，不优于 CF Tunnel | 仅适合本机/私有内网客户端 |

---

## 5. 本机与 `nexus-mcp` 源站加固清单

1. **保持 `127.0.0.1` 绑定**：`nexus-mcp` 仅监听 `127.0.0.1:8787` / `8788`，不暴露给局域网或公网，完全符合 Cloudflare 零入站最佳实践与 MCP 安全指南（[Tunnel with firewall](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/configure-tunnels/tunnel-with-firewall/)；[Understanding Authorization in MCP](https://modelcontextprotocol.io/docs/2026-07-28/tutorials/security/authorization)）。
2. **升级 `cloudflared`**：当前本机为 `2026.11.0`，`cloudflared` 日志已提示升级至 `2026.11.2`（Windows 可直接执行 `cloudflared update`）（[Update cloudflared](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/downloads/update-cloudflared/)）。
3. **保护隧道凭证/令牌**：任何拿到隧道令牌的人都能运行该隧道；若怀疑泄露，立即在 Cloudflare 刷新令牌并吊销活跃连接（`DELETE /accounts/$ACCOUNT_ID/cfd_tunnel/$TUNNEL_ID/connections`）（[Tunnel permissions](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/configure-tunnels/remote-tunnel-permissions/)）。
4. **建议在 `nexus-mcp` 侧补强的 2 项安全/可观测改进**：
   - **`auth.deny` 日志补齐脱敏来源字段**：记录 `method`、`country`（`cf-ipcountry`）与截断后的 `ua`（严格不记 `Authorization`、令牌与原始敏感头，符合 [Understanding Authorization in MCP](https://modelcontextprotocol.io/docs/2026-07-28/tutorials/security/authorization)），一眼区分 Gemini 正常 OAuth 发现与公网扫描器。
   - **校验 `Origin` / `Host` 头与 `tools/call` 应用层限流**：按 MCP `2026-07-28` 规范防 DNS Rebinding 并在源站兜底限流（[Streamable HTTP](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http)；[MCP Tools Spec](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)）。
