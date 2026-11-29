# 协议层安全加固（入口门禁、配对锁与防滥用）规格

Status: ready-for-agent

## Problem Statement

`nexus-mcp` 通过公网**隧道**长期在线供云端 AI **连接器**调用，但目前**协议层**在代码层面仍有几处明显的安全与心理负担问题：

1. 域名证书进入公开 CT 日志后会招来全网扫描，同时 Google Gemini 后端也会在配对后持续发无凭据 `HEAD /mcp` 探测，目前日志里混成一片 `[WARN] [auth.deny]`，使用者无法一眼分辨是正常握手还是外部攻击。
2. 非 `/mcp` 路径的 `404` 会返回「MCP 端点只有 `/mcp`」，未匹配 `/oauth/*` 会返回 `405`，公网 `/health` 免鉴权直接返回 `pid` / `buildId` / `version`，向扫描器暴露服务指纹。
3. `/oauth/register` 没有速率限制，且满 200 条时会挤掉最早注册的**连接器**，未认证调用方连发 200 次注册就能把已配对的**连接器**强制挤下线。
4. 缺少面向单人自托管场景的「只允许 Google 官方来源与本机直连」代码层门禁、配对后自动锁定新注册的**配对锁**、针对 `invalid_token` 凭据试探的独立爆破锁，以及本地**面板**一键吊销全部授权的紧急开关。

## Solution

依据 `docs/adr/0012-ingress-gate-and-pairing-lock.md`，在**协议层**落地一套不强依赖 Cloudflare 后台配置、且能与 Cloudflare WAF 纵深互补的代码层防护：

1. **入口门禁（默认 `google` 模式）**：经**隧道**进入的公网请求默认必须满足 `CF-Connecting-IP`（仅 loopback 直连时采信）落在 Google 官方 CIDR 列表且精确命中对应路径的 `Google` / `OpenAuth` UA；本机直连不受限；可在**面板**或配置切到 `any` 以兼容 ChatGPT 等其他**连接器**。
2. **配对锁（首个配对后自动上锁 + 5 分钟限时窗口）**：尚无已授权**连接器**时自动放行首次配对，首个**连接器**拿到令牌后自动上锁；锁定期间公网 `/oauth/register` 与 `/oauth/authorize` 均以极简 `404` 隐身，仅在本地**面板**点击「开放配对 5 分钟」期间临时放行。
3. **公网全路径隐身 404 与探针头 `/health`**：未过门禁、命中配对锁或未匹配路由（含未匹配 `/oauth/*` 与公网静态图标路径）的公网请求一律返回极简 `404 {"error":"Not Found"}` 并附全局安全响应头；公网 `/health` 在 `google` 模式下仅对携带进程内随机 `X-Nexus-Probe` 头的**面板**探测返回 `200 {"ok":true}`，本机直连仍返回完整运行指纹。
4. **防滥用、降噪与紧急吊销**：`/oauth/register` 加按 IP 限速且绝不淘汰持有活跃令牌的已授权**连接器**；`/mcp` 对 `invalid_token` 做独立按 IP 滑动窗口锁定且不误伤正常 `missing_credentials` 发现；对 `/mcp` 实施 `Origin` / `Host` 校验（兼容命名隧道、临时隧道与 Tailscale）；Google 正常的 `HEAD /mcp` 探测与门禁拦截降级为 `DEBUG`；本地**面板**新增「一键吊销全部授权」按钮（彻底清理令牌、**连接器**、授权码、活跃与持久化**会话**）与实时拦截计数。

## User Stories

1. 作为只用 Gemini **连接器**的自托管用户，我想开箱默认开启 `google` **入口门禁**，以便全网非 Google 扫描器访问任何路径都只看到极简 `404`，根本察觉不到这是一个 MCP 服务。
2. 作为偶尔需要接入 ChatGPT 等其他**连接器**的用户，我想在**面板**或 `config.json` 中把**入口门禁**切换为 `any`，以便随时兼容非 Google 来源而不改代码。
3. 作为首次安装用户，我想在尚无任何已授权**连接器**时直接完成第一次 OAuth 配对，且配对成功后**配对锁**自动上锁，以便零阻力上手同时避免长期暴露注册入口。
4. 作为已有正常**连接器**的用户，我想在**配对锁**开启时，已配对的 Gemini 仍能正常调用工具和刷新令牌（`/oauth/token`），而公网发往 `/oauth/register` 与 `/oauth/authorize` 的请求一律返回极简 `404`。
5. 作为需要新增或重连**连接器**的用户，我想在本地**面板**点击「开放配对 5 分钟」，窗口期内我的浏览器（非 Google IP 且提交表单带 `Origin: null`）可以正常打开并提交**授权页**，窗口到期或配对完成后自动重新上锁。
6. 作为在**面板**点击「公网可达性探测」的用户，我想在 `google` **入口门禁**开启时，探测按钮依然能确认**隧道**连通，而外部扫描器直接访问公网 `/health` 只会收到极简 `404`。
7. 作为本机开发与**托盘宿主**使用者，我想本机直连 `127.0.0.1` 的所有请求（含 `/health` 完整运行指纹、测试与**热切换**自检）不受公网**入口门禁**与**配对锁**影响。
8. 作为关注**服务日志**的用户，我想 Google 正常的无凭据 `HEAD /mcp` 探测和被门禁挡掉的扫描不再刷屏 `WARN`（降级为 `DEBUG` 并在**面板**显示拦截计数），而真正的 `invalid_token` 凭据试探仍以 `WARN` 告警并带来源元数据（`method` / `ip` / `country` / `ua` / `ray`，严守脱敏红线）。
9. 作为防爆破用户，我想同一 IP 多次发送错误 Bearer 令牌（`invalid_token`）时被独立滑动窗口临时锁定（`429`），且不误伤正常的无凭据 OAuth 发现探测；同时 `/oauth/register` 受按 IP 限速保护，且容量淘汰绝不挤掉持有活跃令牌的已授权**连接器**。
10. 作为怀疑令牌泄露的用户，我想在本地**面板**点一下「吊销全部授权」（带二次确认），立即清空所有已签发 OAuth 令牌、待兑换授权码、**连接器**记录、活跃与持久化**会话**，并强制所有**连接器**重新授权。

## Implementation Decisions

- **全局中间件执行顺序（铁律，禁止重排导致状态码泄露）**：
  - `8787` 端口请求按固定顺序流转：**① 公网/本机判定与入口门禁（置于 `oauth.handle()` 与 `handleIconRequest()` 之前） → ② 配对锁判定 → ③ `/mcp` 的 `Host` / `Origin` 校验 → ④ 鉴权与 `invalid_token` 爆破锁 → ⑤ 业务路由**。
  - 确保未过门禁或命中配对锁的公网扫描请求一律止步于极简 `404 {"error":"Not Found"}`，绝不因后续 `Host`/`Origin`（`403`）或限速/爆破锁（`429`）提前泄露端点存在。
- **配置扩展（`config.json` 与**面板**快捷设置）**：
  - 新增 `ingressMode`: `"google" | "any"`，默认值 `"google"`；支持通过**面板**快捷设置（经 `blockUnsafeWrite()` 保护）免重启热更新并写回配置。
- **Google 官方 CIDR 匹配与缓存模块**：
  - 负责解析 IPv4 / IPv6（含 `::ffff:x.x.x.x` 映射地址）CIDR 匹配。
  - 启动时优先加载本地缓存文件（落盘在配置同目录旁），后台通过系统代理（`NODE_USE_ENV_PROXY=1`）静默刷新 `https://www.gstatic.com/ipranges/goog.json`（支持通过环境变量覆写抓取地址供本地桩服务测试隔离）；拉取失败保留旧缓存，首次纯离线则回退内置的一份最新 Google 官方 CIDR 快照，绝不退回全放行。
- **入口门禁判定（公网流量前置检查）**：
  - 仅作用于公网流量（即非 loopback 连接，或 loopback 连接且携带 `cf-connecting-ip` / `cf-ray` / `x-forwarded-for` / `x-real-ip` / `forwarded` 等代理转发头）；本机直连（loopback 且无代理转发头）直接放行。
  - **来源 IP 采信前提**：仅在 socket `remoteAddress` 为 loopback（经本机 `cloudflared` 转发）时才采信 `CF-Connecting-IP`；非 loopback 直连一律取 `socket.remoteAddress`，防止伪造 `CF-Connecting-IP` 绕过 CIDR 校验。
  - `ingressMode === "google"` 时：
    - `/health`：仅当携带与进程内随机生成的 `X-Nexus-Probe` 等值（`safeEqual`）的请求头时放行并返回 `200 {"ok":true}`；否则返回极简 `404`。`X-Nexus-Probe` 严禁写入**服务日志**，且公网探测结果不得驱动只读本地信号的**状态灯**。
    - `/oauth/authorize`：仅在**配对锁**处于开放态（0 个已授权**连接器**，或处于 5 分钟限时配对窗口）时放行，且豁免 Google IP 校验与浏览器 `Origin: null` 表单提交；锁定态一律返回极简 `404`。
    - `/mcp`、`/.well-known/oauth-*`：要求来源 IP 命中 Google CIDR 且 `User-Agent` 精确等于 `"Google"`。
    - `/oauth/register`、`/oauth/token`：要求来源 IP 命中 Google CIDR 且 `User-Agent` 精确等于 `"OpenAuth"`；其中 `/oauth/register` 在**配对锁**锁定态直接返回极简 `404`。
    - 公网静态图标路径（`src/icon.ts` 中的 `/favicon.ico`、`/favicon.svg`、`/icon.png`、`/apple-touch-icon.png`）及其他未匹配路径（含未匹配 `/oauth/*`）：直接返回极简 `404 {"error":"Not Found"}`，其中静态图标路径不计入 `ingressBlockedCount` 避免浏览器顺带请求污染计数。
- **配对锁状态机与**面板**接口**：
  - 自动判定：若 `oauth-store.json` 中持有未过期 access/refresh token 的**连接器**（`clients`）数为 0，则视为首次待配对开放态；一旦完成首次令牌签发，立即自动转入锁定态。
  - 限时窗口：**面板**提供 `POST /api/pairing/open`（开启 5 分钟窗口，返回 `openUntil` 截止时间戳）与 `POST /api/pairing/lock`（提前手动上锁），均经 `blockUnsafeWrite()` 校验；窗口到期或完成新配对令牌签发后自动恢复锁定态。`GET /api/status` 返回当前安全状态（`ingressMode`、`ingressBlockedCount`、`locked`、`openUntil`、`authorizedClients`）。
  - 同步扩展 `McpService` 接口向 `panel.ts` 暴露探针令牌、模式切换、拦截计数、配对锁控制、一键吊销，以及供 `panel.ts` 同步当前活跃动态公网 URL（**临时隧道** `quickTunnel` / 动态 Tailscale URL）的注入或回调接口；`status.ts` 的 `probePublicTunnel` / `probeEndpoint` 透传 `X-Nexus-Probe`。
- **防滥用与纵深加固**：
  - `/oauth/register`：每 IP 每分钟限速 10 次（超限回 `429`）；达到 `MAX_CLIENTS` 容量上限时，优先淘汰无任何有效令牌的僵尸注册记录，绝不淘汰持有活跃令牌的已授权**连接器**（若全部为活跃**连接器**则返回 `429`）。
  - `/mcp` `invalid_token` 爆破锁：与 `missing_credentials` 彻底分离；单 IP 每分钟 `invalid_token` 超过 10 次锁定 5 分钟（返回 `429`），正常无凭据 OAuth 发现不受此计数器影响。
  - `/mcp` `Host` / `Origin` 校验：无论是否配置静态 `token`，均校验 `Host` 与存在时的 `Origin`：
    - 允许的 `Host`：本机回环（`127.0.0.1`、`localhost`、`[::1]`，含端口）以及当前配置的 `config.tunnelUrl`、`config.tailscaleUrl` 与 `panel.ts` 同步给 `McpService` 的活跃动态**隧道**主机名；非法 `Host` 返回 `403`。
    - 允许的 `Origin`（当请求携带 `Origin` 头时校验；不带 `Origin` 如云端后端/CLI 放行）：仅允许与上述允许 `Host` 同源的 `http://`（本机回环）或 `https://`（当前公网隧道）Origin，明确拒绝 `Origin: null` 与跨站 Origin，非法返回 `403`。
  - 全局安全响应头：所有 `8787` 端口的 JSON、HTML 与 `404` 响应（含 `oauth.ts` 内部响应，统一收敛 `oauth.ts` 私有 `sendJson`/`sendHtml` 并把未匹配 `/oauth/*` 从 `405` 收敛为极简 `404`）均附带 `X-Content-Type-Options: nosniff`、`Cache-Control: no-store`、`Referrer-Policy: no-referrer`、`X-Robots-Tag: noindex, nofollow`。
  - **服务日志**降噪：`HEAD /mcp` + `missing_credentials` 与门禁/配对锁隐身 `404` 降为 `DEBUG`；`invalid_token` 与异常 `POST /mcp` 的 `auth.deny` 保持 `WARN` 并附脱敏来源字段；`debug` 日志中 `cred` 字段使用 `tok` / `other` / `none` 避免触发 `Bearer` 脱敏误吞后续字段。
  - 紧急吊销：**面板**提供 `POST /api/oauth/revoke-all`（经 `blockUnsafeWrite()` 校验，前端带二次确认），清空内存与 `oauth-store.json` 中所有**连接器**和令牌、清空 `oauth.ts` 内存待兑换授权码（`codes`）、释放全部活跃 MCP **会话**并清空 `sessions-store.json` 中的 `persistedSessions`（防止旧会话被 `handleResumedPost()` 复活）。

## Testing Decisions

- **好测试标准**：只验证外部可观察行为（HTTP 状态码、响应体、响应头、日志内容与脱敏断言、面板接口状态），不耦合内部私有状态或实现细节。
- **缝隙 1（主缝隙，复用既有 `tests/support/server.ts` 的 `startServer()` + 真实 `8787` / `8788` HTTP 入口）**：
  - 覆盖**入口门禁**（默认 `google` 与 `any` 切换、`CF-Connecting-IP` 仅 loopback 采信、Google CIDR + 精确 `Google`/`OpenAuth` UA 放行、非 Google 全路径与静态图标隐身 `404`、本机直连放行、公网 `/health` `X-Nexus-Probe` 校验与本机指纹）。
  - 覆盖**配对锁**（0 已授权**连接器**首次配对自动放行 → 签发令牌后自动上锁 → 锁定态 `/oauth/register` 与 `/oauth/authorize` 回 `404` → `POST /api/pairing/open` 临时放行与 `Origin: null` 表单提交 → 到期或完成新配对后重新上锁 → 已有**连接器**刷新令牌不受影响）。
  - 覆盖防滥用与纵深防御（`/oauth/register` 限速与保护已授权**连接器**、`invalid_token` 独立爆破锁不误伤 `missing_credentials`、`/mcp` `Host`/`Origin` 校验含多渠道隧道域名与拒绝 `Origin: null` 返回 `403`、全局安全头含 `oauth.ts`、`HEAD /mcp` 降级 `DEBUG`、日志严禁出现令牌/`X-Nexus-Probe`/`"authorization"` 字样、`POST /api/oauth/revoke-all` 即时失效所有令牌/授权码/活跃与持久化**会话**）。
  - 测试中通过环境变量注入本地桩 HTTP 地址替代真实公网 `gstatic.com`，确保测试离线、秒级、无网络波动。
- **缝隙 2（纯模块单测缝隙：Google CIDR 匹配与缓存加载模块）**：
  - 覆盖 IPv4 / IPv6 / `::ffff:` 边界匹配、本地缓存读取、离线回退内置快照、刷新失败不覆盖有效缓存。
- **既有测试先例**：参照 `tests/observability.test.ts`、`tests/http.test.ts`、`tests/oauth-http.test.ts`、`tests/panel.test.ts`（统一 `--pool=vmThreads`，跨 realm 异常只断言 `message`，禁用 `.toBeInstanceOf(Error)`）。

## Out of Scope

- **`opencode` 式 `bash` 体验升级**（去掉 `MSYS_NO_PATHCONV=1` 根治跨盘符 `npm`、退出后 1 秒管道防卡死、超时转后台、大输出落盘、`grep context` 放宽到 10）——留待后续单独规划。
- Cloudflare 后台 WAF / Rate Limiting 规则的自动化 API 下发（继续由用户在 Cloudflare 控制台按 `docs/research/cf-tunnel-security.md` 手动配置作为外层补充）。
- Refresh Token 家族重放检测与 MCP `2026-07-28` CIMD（Client ID Metadata Documents）迁移——后续独立演进。

## Further Notes

- 关联领域文档：`GLOSSARY.md`（**入口门禁**、**配对锁**）、`docs/adr/0012-ingress-gate-and-pairing-lock.md`、`docs/research/cf-tunnel-security.md`、`docs/research/code-level-security-hardening.md`。
- 既有 `tests/http.test.ts`、`tests/oauth-http.test.ts`、`tests/observability.test.ts` 等均走本机直连（无代理转发头）或可显式构造代理头场景，升级时需确保既有测试全部通过（若个别测试断言旧的 `404` 中文提示语或 `/oauth/*` 的 `405`，同步更新为极简 `404` 契约）。
