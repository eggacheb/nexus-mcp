# 02: Google 官方 CIDR 缓存、公网入口门禁与面板模式切换

**What to build:** 实现 Google 官方 CIDR 匹配与缓存模块，并在 `8787` 端口 `route()` 最前段（`oauth.handle()` 与 `handleIconRequest()` 之前）接入可配置的**入口门禁**（默认 `google` 模式只放行来源 IP 命中 Google 官方 CIDR 且精确匹配对应路径 `Google` / `OpenAuth` UA 的公网请求，本票阶段临时豁免 `/oauth/authorize` 交由 03 号票接管配对锁；其余公网请求一律回极简 `404` 并记 `DEBUG` 与拦截计数；本机直连始终放行），同时在本地**面板**提供 `google` / `any` 免重启切换（写回配置）与拦截计数展示。

**Blocked by:** 01

**Status:** ready-for-agent

- [ ] 新增独立的 Google CIDR 匹配与缓存模块，支持 IPv4、IPv6 与 `::ffff:x.x.x.x` 映射地址精确匹配。
- [ ] CIDR 模块启动时优先读取配置同目录旁的本地缓存文件，后台经系统代理（`NODE_USE_ENV_PROXY=1`）静默刷新 `https://www.gstatic.com/ipranges/goog.json`（支持环境变量覆写抓取地址供本地桩服务测试）；刷新失败保留旧缓存，首次纯离线则回退内置官方 CIDR 快照，绝不退回全放行。
- [ ] **入口门禁**位于 `route()` 最前段（`oauth.handle()` 与 `handleIconRequest()` 之前），复用仅 loopback 才采信 `CF-Connecting-IP` 的来源 IP 判定：`ingressMode === "google"` 时，公网 `/mcp` 与 `/.well-known/oauth-*` 要求命中 Google CIDR 且 `User-Agent` 精确等于 `"Google"`；`/oauth/register` 与 `/oauth/token` 要求命中 Google CIDR 且 `User-Agent` 精确等于 `"OpenAuth"`；`/health` 走 01 号票探针头逻辑；`/oauth/authorize` 在本票阶段临时豁免以保证中间态不破坏既有公网授权流程（由 03 号票接管**配对锁**判定）；公网静态图标路径（`src/icon.ts` 中的 `/favicon.ico`、`/favicon.svg`、`/icon.png`、`/apple-touch-icon.png`）及其他路径一律返回极简 `404 {"error":"Not Found"}`。
- [ ] 本机直连（loopback 且无代理转发头）不受**入口门禁**限制；`ingressMode === "any"` 时公网跳过 Google CIDR 与 UA 门禁校验。
- [ ] 被**入口门禁**拦截的请求记为 `DEBUG` 日志（严守脱敏红线，不记录令牌、`X-Nexus-Probe` 与 `"authorization"` 字样），并递增运行时 `ingressBlockedCount` 计数器（公网静态图标路径的 `404` 不污染 `ingressBlockedCount`）。
- [ ] 本地**面板**支持经 `blockUnsafeWrite()` 免重启热更新 `ingressMode`（`google` / `any`）并持久化写回 `config.json`，`GET /api/status` 与**面板**页面展示当前 `ingressMode` 与 `ingressBlockedCount`。
- [ ] 补齐纯模块单测（CIDR 边界、本地桩服务模拟拉取成功/失败/坏数据、缓存保留与离线内置回退）及 `8787` / `8788` 端到端集成测试，全量测试通过。
