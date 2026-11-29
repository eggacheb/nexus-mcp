# 02: Google 官方 CIDR 缓存、公网入口门禁与面板模式切换

**What to build:** 实现 Google 官方 CIDR 匹配与缓存模块，并在 `8787` 端口 `route()` 最前段（`oauth.handle()` 与 `handleIconRequest()` 之前）接入可配置的**入口门禁**（默认 `google` 模式只放行来源 IP 命中 Google 官方 CIDR 且精确匹配对应路径 `Google` / `OpenAuth` UA 的公网请求，本票阶段临时豁免 `/oauth/authorize` 交由 03 号票接管配对锁；其余公网请求一律回极简 `404` 并记 `DEBUG` 与拦截计数；本机直连始终放行），同时在本地**面板**提供 `google` / `any` 免重启切换（写回配置）与拦截计数展示。

**Blocked by:** 01

**Status:** done

- [x] 新增独立的 Google CIDR 匹配与缓存模块，支持 IPv4、IPv6 与 `::ffff:x.x.x.x` 映射地址精确匹配。
- [x] CIDR 模块启动时优先读取配置同目录旁的本地缓存文件，后台经系统代理（`NODE_USE_ENV_PROXY=1`）静默刷新 `https://www.gstatic.com/ipranges/goog.json`（支持环境变量覆写抓取地址供本地桩服务测试）；刷新失败保留旧缓存，首次纯离线则回退内置官方 CIDR 快照，绝不退回全放行。
- [x] **入口门禁**位于 `route()` 最前段（`oauth.handle()` 与 `handleIconRequest()` 之前），复用仅 loopback 才采信 `CF-Connecting-IP` 的来源 IP 判定：`ingressMode === "google"` 时，公网 `/mcp` 与 `/.well-known/oauth-*` 要求命中 Google CIDR 且 `User-Agent` 精确等于 `"Google"`；`/oauth/register` 与 `/oauth/token` 要求命中 Google CIDR 且 `User-Agent` 精确等于 `"OpenAuth"`；`/health` 走 01 号票探针头逻辑；`/oauth/authorize` 在本票阶段临时豁免以保证中间态不破坏既有公网授权流程（由 03 号票接管**配对锁**判定）；公网静态图标路径（`src/icon.ts` 中的 `/favicon.ico`、`/favicon.svg`、`/icon.png`、`/apple-touch-icon.png`）及其他路径一律返回极简 `404 {"error":"Not Found"}`。
- [x] 本机直连（loopback 且无代理转发头）不受**入口门禁**限制；`ingressMode === "any"` 时公网跳过 Google CIDR 与 UA 门禁校验。
- [x] 被**入口门禁**拦截的请求记为 `DEBUG` 日志（严守脱敏红线，不记录令牌、`X-Nexus-Probe` 与 `"authorization"` 字样），并递增运行时 `ingressBlockedCount` 计数器（公网静态图标路径的 `404` 不污染 `ingressBlockedCount`）。
- [x] 本地**面板**支持经 `blockUnsafeWrite()` 免重启热更新 `ingressMode`（`google` / `any`）并持久化写回 `config.json`，`GET /api/status` 与**面板**页面展示当前 `ingressMode` 与 `ingressBlockedCount`。
- [x] 补齐纯模块单测（CIDR 边界、本地桩服务模拟拉取成功/失败/坏数据、缓存保留与离线内置回退）及 `8787` / `8788` 端到端集成测试，全量测试通过。

## Comments

- 实现：新增 `src/googleCidr.ts`（IPv4/IPv6/`::ffff:` CIDR 匹配、内置官方快照、配置同目录缓存读写与后台静默刷新，支持 `NEXUS_GOOGLE_CIDR_URL` 覆写）；`src/icon.ts` 导出 `isIconPath`；`src/mcpService.ts` 在 `route()` 最前段落地 `enforceIngressGate` 与 `ingressBlockedCount` 计数；`src/panel.ts` 与 `src/panelPage.ts` 增加 `security.{ingressMode, ingressBlockedCount}` 状态展示与 `POST /api/settings` 热切换持久化。
- 验收测试映射（全量 19 个测试文件 207/207 通过）：
  - CIDR 边界、本地缓存、离线回退与桩服务刷新容错：`tests/google-cidr.test.ts` 全部 3 个用例
  - `google` 入口门禁（CIDR + 精确 UA、公网静态图标 404 不污染计数、本机放行、`DEBUG` 日志与脱敏）：`tests/security-hardening.test.ts > Ticket 02 > google 模式下放行 Google CIDR + 精确 UA，拦截非 Google 与公网静态图标，且图标不污染拦截计数`
  - 面板免重启热切换 `ingressMode` 与 `config.json` 持久化：`tests/security-hardening.test.ts > Ticket 02 > 面板免重启热切换 ingressMode（google <-> any）并写回 config.json`
