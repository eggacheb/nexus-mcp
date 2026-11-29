# 05: `/mcp` 防爆破锁、`Host`/`Origin` 校验与日志降噪脱敏修复

**What to build:** 在**入口门禁**之后的 `/mcp` 路径上，增加与 `missing_credentials` 彻底分离的 `invalid_token` 按 IP 滑动窗口防爆破锁定；无论是否配置静态 `token` 均对 `/mcp` 执行 `Host` 与 `Origin` 校验（通过 `McpService` 活跃公网 URL 同步接口兼容命名隧道、**临时隧道**与 Tailscale）；将 Google 正常的无凭据 `HEAD /mcp` 探测降级为 `DEBUG` 以消除 `WARN` 刷屏，保留真正凭据试探的 `WARN` 告警，并修复 debug 日志中 `cred=bearer` 触发脱敏正则误吞相邻 `sid=` 字段的问题。

**Blocked by:** 02

**Status:** done

- [x] 严格遵循全局中间件顺序（**入口门禁** → **配对锁**（03 号票落地后） → `/mcp` `Host`/`Origin` 校验 → 鉴权与 `invalid_token` 爆破锁），确保被门禁拦截的公网扫描请求仍返回极简 `404`，绝不提前泄露 `403` 或 `429`（03 号票未落地前本票仅需验证门禁优先顺序）。
- [x] `/mcp` 对 `invalid_token` 实施独立按 IP 滑动窗口锁定：单 IP 每分钟触发超过 10 次 `invalid_token` 后锁定 5 分钟并返回 `429`；无凭据的 `missing_credentials` OAuth 发现探测（含 `HEAD /mcp`）绝不计入该计数器，也不会被误锁。
- [x] 在 `McpService` 上提供活跃动态公网 URL 同步接口（由 `panel.ts` 同步 `quickTunnel.currentUrl()` 与动态 Tailscale URL），使 `mcpService.ts` 能拿到全部活跃公网主机名。
- [x] 无论 `config.json` 是否配置静态 `token`，`/mcp` 均校验 `Host` 与存在时的 `Origin`：允许的 `Host` 为本机回环（`127.0.0.1`、`localhost`、`[::1]`）及当前活跃公网**隧道**主机名（涵盖 `config.tunnelUrl`、`config.tailscaleUrl` 与动态同步的**临时隧道** URL），非法 `Host` 返回 `403`；若请求携带 `Origin`（不带则放行），仅允许与上述允许 `Host` 同源的 `http://`（回环）或 `https://`（公网隧道）Origin，明确拒绝 `Origin: null` 与跨站 Origin 并返回 `403`。
- [x] `HEAD /mcp` + `missing_credentials` 的正常 OAuth 发现探测降级为 `DEBUG` 日志；`invalid_token` 与异常 `POST /mcp` 的 `auth.deny` 保持 `WARN` 日志，并携带脱敏来源元数据（`method` / `ip` / `country` / `ua` / `ray`）。
- [x] `http.req` debug 日志中的凭据形态字段由 `cred=bearer` 改为 `cred=tok` / `other` / `none`，确保 `redactText` 不会误吞紧随其后的 `sid=` 字段，同时全量日志仍严禁出现真实令牌值、`X-Nexus-Probe` 与 `"authorization"`（大小写无关）字样。
- [x] 在主缝隙补齐中间件顺序、`invalid_token` 爆破锁与 `missing_credentials` 隔离、多渠道隧道 `Host`/`Origin` 校验（含拒绝 `Origin: null` 返回 `403`）、日志级别降噪及脱敏断言测试，全量测试通过。

## Comments

- 实现：`src/mcpService.ts` 在 `route()` 按固定顺序落地阶段 ③ `enforceMcpHostAndOrigin`（校验回环及 `config.tunnelUrl` / `config.tailscaleUrl` / `setDynamicPublicUrls` 同步主机名与同源 `Origin`，拒绝 `Origin: null` 与跨站 Origin 回 `403`）与阶段 ④ 独立按 IP 滑动窗口 `invalid_token` 防爆破锁（每分钟超 10 次锁 5 分钟回 `429`，`missing_credentials` 不计数也不被误锁）；`HEAD /mcp` + `missing_credentials` 降级为 `DEBUG [auth.deny]`；`extractDebugRequestMeta` 中 `cred` 改为 `tok`/`other`/`none` 避免 `redactText` 误吞相邻 `sid=`；`src/panel.ts` 新增 `syncDynamicPublicUrls()` 实时同步临时隧道与动态 Tailscale URL。
- 验收测试映射（`tests/security-hardening.test.ts`）：
  - 全局中间件顺序不提前泄露 `403`/`429`：`Ticket 05 > 中间件顺序铁律：非 Google 公网扫描即使带非法 Host/Origin 也止步于极简 404，绝不提前泄露 403/429`
  - `invalid_token` 爆破锁与 `missing_credentials` 隔离：`Ticket 05 > /mcp 对 invalid_token 独立按 IP 滑动窗口锁定（超过 10 次后回 429），不误伤 missing_credentials 与其他 IP`
  - `/mcp` `Host`/`Origin` 校验与拒绝 `Origin: null`：`Ticket 05 > /mcp Host 与 Origin 校验（允许回环与配置隧道域名，拒绝非法 Host、跨站 Origin 与 Origin: null 返回 403）`
  - `HEAD /mcp` 降级 `DEBUG`、`WARN` 来源元数据与 `cred=tok` + `sid=` 完整保留：`Ticket 05 > HEAD /mcp 无凭据探测降级 DEBUG，invalid_token 保持 WARN，且 debug 日志 cred=tok 不误吞 sid=`
