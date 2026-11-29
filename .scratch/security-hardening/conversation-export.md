# 安全加固规划对话导出（Conversation Export）

> 导出时间：2026-11-29
> 用途：供后续新会话在怀疑 `spec.md` 或任务票中某条结论被概括得不准时回溯查证。注：会话前半段（v0.2.1 性能优化与发布 + 初始抓包前的讨论）已在上下文压缩中归纳为摘要，以下保留全部关键实测数据、用户拍板结论与双轴审查记录。

## 1. 背景与实时抓包实测（2026-11-29 05:57:00Z – 05:58:15Z）

- 用户希望先抓取 Google Gemini 连接器重头配对与调用的完整真实请求特征，再决定代码层防护策略。
- 我们在 `src/mcpService.ts` 临时加入脱敏诊断日志（`[WARN] [auth.deny]` 来源元数据 + `[DEBUG] [http.req]`），通过 `deploy-local.mjs` 热切换到线上（`v0.2.1`, `buildId: 9c1218c7`, `pid: 268944`），将线上 `logLevel` 切到 `debug` 后由用户删除并重新添加 Gemini MCP 连接器完整跑了一遍，随后将 `logLevel` 切回 `info`。
- **真实抓包到的 Google Gemini 特征（`host=nexus.example.com`）**：
  1. `HEAD /mcp`（`401 missing_credentials`, `ua=Google`, `ip=192.178.21.6/7`, `country=TW`）：Google 不仅在配对前，**配对完成后依然会周期性发无凭据 `HEAD /mcp`**（05:57:00、05:57:29、05:57:35）来触发 OAuth 发现（`GET /.well-known/oauth-protected-resource`、`GET /.well-known/oauth-authorization-server`）。
  2. `POST /mcp`（`ua=Google`, `ip=192.178.14.6/7/8` `TW` 及 `108.177.68.200` `US`）：带 `streamtimeoutms` 头，不带 `Origin` 头；说明 Google 后端流量既走美国也走台湾机房（同属 Google ASN 15169 / `gstatic.com/ipranges/goog.json`）。
  3. `POST /oauth/register`（`201`, `ua=OpenAuth`, `ip=108.177.73.6` `US`, `client_name=Google`, `client_secret_post`）与 `POST /oauth/token`（`200`, `ua=OpenAuth`, `ip=192.178.21.7` `TW`）。
  4. `GET` / `POST /oauth/authorize`（`ip=209.240.29.137` `HK`）：来自用户自己的 Chrome 浏览器（非 Google IP），表单 `POST` 时携带 `origin=null`。
  5. 顺手发现一个日志小 bug：`http.req` 的 `cred=bearer` 会触发 `redactText` 的 `Bearer \S+` 正则，把紧跟在后面的 `sid=` 字段一起脱敏吞掉 -> 决议改为 `cred=tok`。

## 2. 用户逐项拍板记录（`@grill-with-docs`）

1. **Q1（入口门禁模式与默认值）**：用户确认按推荐落地**可配置入口门禁**（`ingressMode: "google" | "any"`），且**默认值为 `"google"`**（优先保护单人 Gemini 自托管，需要 ChatGPT 等其他连接器时在面板或配置切到 `any`）。
2. **Q2（配对锁）**：用户确认按推荐落地**配对锁**（0 已授权连接器时自动放行首次配对 -> 首个令牌签发后自动上锁 -> 面板可开 5 分钟限时配对窗口）；用户明确追问并确认：**配对锁开启时公网 `/oauth/register` 与 `/oauth/authorize` 返回极简 `404 {"error":"Not Found"}`**。
3. **Q3（公网 `/health` 策略）**：用户先确认公网不返回运行指纹、仅本机直连返回完整指纹；随后用户主动提出：**面板的公网可达性探测带一个特定请求头就好了吧** -> 最终定案为进程内随机生成的 `X-Nexus-Probe` 头（`safeEqual` 校验），`google` 模式下公网 `/health` 只有携带匹配探针头才返回 `200 {"ok":true}`，其余扫描一律极简 `404`。
4. **关于 `/oauth/register` 按 IP 限速的答疑**：用户担心「会不会把谷歌的 IP 也限速了」。确认：每 IP 每分钟 10 次只作用于**动态注册新连接器**的 `/oauth/register` 端点，正常工具调用 `/mcp` 和刷新令牌 `/oauth/token` 完全不受影响，Google 正常配对一次只调 1 次注册，绝不会被误限速。
5. **范围边界（`@to-spec`）**：用户明确指示——**`opencode` 式 `bash` 体验升级后面单独聊，本次只写安全加固的 spec**（已写入 `spec.md` 的 `Out of Scope`）。
6. **测试缝隙确认**：用户确认采用两条缝隙（主缝隙 `tests/support/server.ts` 真实 `8787`/`8788` HTTP 入口 + 纯模块单测缝隙 Google CIDR 匹配与缓存），并确认用本地桩 HTTP 服务替代真实公网 `gstatic.com` 以保证测试离线、秒级、无网络波动。

## 3. 拆票与双轴子代理审查修正记录（`@to-tickets` + `@code-review`）

- 将 `spec.md` 拆为 5 张垂直切片任务票（`01`~`05`），用户确认后要求派发独立只读子代理对 `spec.md` 与 5 张票做双轴审查，修正了以下全部发现：
  1. **术语统一**：票 03/04 中指代云端对象的「客户端」统一改为 `GLOSSARY.md` 规范术语**连接器**。
  2. **`CF-Connecting-IP` 采信前提**：补回 `spec.md` 与票 01/02——仅 socket 为 loopback 时采信 `CF-Connecting-IP`，防非本机伪造头绕过 CIDR。
  3. **全局中间件顺序**：明确写死 `入口门禁 → 配对锁 → Host/Origin → 鉴权与爆破锁`，并将票 05 依赖从 `01` 改为 `02`，杜绝 `403`/`429` 提前泄露破坏隐身 `404`。
  4. **票 02 中间态保护**：票 02 临时豁免 `/oauth/authorize` 直到票 03 接管配对锁，避免单独落地票 02 时阻断公网授权。
  5. **`Host` 校验兼容多隧道渠道**：票 05 明确放行 `config.tunnelUrl`、`config.tailscaleUrl` 与运行中的**临时隧道**（`quickTunnel`）主机名，非法 `Host` 返回 `403`。
  6. **`revoke-all` 彻底清理**：票 04 补齐清空 `sessions-store.json` 的 `persistedSessions`（防 `handleResumedPost()` 复活旧会话）及 `oauth.ts` 内存待兑换 `codes`。
  7. **`oauth.ts` 响应收敛与 `/favicon.ico`**：票 01 覆盖 `oauth.ts` 私有 `sendJson`/`sendHtml` 的 4 个全局安全头并把未匹配 `/oauth/*` 的 `405` 收敛为极简 `404`；票 02 明确公网 `/favicon.ico` 回极简 `404` 且不计入 `ingressBlockedCount`；明确 `Google`/`OpenAuth` UA 精确匹配、`X-Nexus-Probe` 严禁入日志、面板新增 `POST` 路由统一过 `blockUnsafeWrite()`。
