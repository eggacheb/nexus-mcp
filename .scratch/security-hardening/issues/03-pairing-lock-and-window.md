# 03: 配对锁自动锁定与面板 5 分钟限时配对窗口

**What to build:** 在**协议层**落地**配对锁**状态机并接管 02 号票临时豁免的 `/oauth/authorize` 判定：0 个已授权**连接器**时自动放行首次配对，首个令牌签发后立即自动上锁；锁定期间公网 `/oauth/register` 与 `/oauth/authorize` 均返回极简 `404 {"error":"Not Found"}`（已配对**连接器**的 `/oauth/token` 与 `/mcp` 不受影响）；同时在本地**面板**提供「开放配对 5 分钟」与「立即锁定」接口及按钮，窗口期内放行浏览器（豁免 Google IP 校验与 `Origin: null` 表单提交）完成新增或重连配对。

**Blocked by:** 02

**Status:** done

- [x] `oauth-store.json` 中持有未过期 access/refresh token 的已授权**连接器**（`clients`）数为 0 时，**配对锁**处于自动开放态，公网首次 OAuth 配对流程可顺利完成；首个**连接器**成功签发令牌后，**配对锁**立即自动切入锁定态。
- [x] **配对锁**处于锁定态时，公网访问 `/oauth/register` 与 `/oauth/authorize` 一律返回极简 `404 {"error":"Not Found"}`（记 `DEBUG` 日志，不泄露端点存在），本机直连不受限；已配对**连接器**调用 `/oauth/token` 刷新令牌与调用 `/mcp` 工具均不受影响。
- [x] 本地**面板**提供 `POST /api/pairing/open`（开启 5 分钟限时配对窗口并返回 `openUntil` 截止时间戳）与 `POST /api/pairing/lock`（提前手动上锁），两路由均经 `blockUnsafeWrite()` 校验；`GET /api/status` 返回 `locked`、`openUntil`、`authorizedClients`。
- [x] 处于开放态（0 个已授权**连接器**的首次配对，或 5 分钟限时窗口内）时，公网 `/oauth/authorize` 豁免 Google IP 校验并允许浏览器提交表单时的 `Origin: null`；窗口到期或完成新**连接器**令牌签发后自动恢复锁定态。
- [x] 本地**面板**页面展示当前**配对锁**状态（已锁定/开放中与倒计时、已授权**连接器**数），并提供「开放配对 5 分钟」与「立即锁定」操作按钮。
- [x] 在主缝隙补齐完整端到端测试（首次自动放行 → 签发后自动锁定 → 锁定态 `404` → 已配对刷新不受影响 → `POST /api/pairing/open` 与 `Origin: null` 表单提交 → 到期/配对完成/手动重新上锁），全量测试通过。

## Comments

- 实现：`src/oauth.ts` 新增 `PairingStatus` 与配对锁状态机（`authorizedClientIds`/`authorizedClientCount`/`isPairingOpen`/`pairingStatus`/`openPairingWindow`/`lockPairing`，并在 `authorization_code` 签发后自动清空 `pairingOpenUntil` 上锁）；`src/mcpService.ts` 在 `route()` 阶段 ② 落地 `enforcePairingLock`（锁定态公网 `/oauth/register` 与 `/oauth/authorize` 回极简 `404` 并记 `DEBUG [pairing.block]`）；`src/panel.ts` 与 `src/panelPage.ts` 增加 `POST /api/pairing/open`、`POST /api/pairing/lock`（均经 `blockUnsafeWrite()`）、`security.{locked, openUntil, authorizedClients}` 与前端状态/按钮。
- 验收测试映射：`tests/security-hardening.test.ts > Ticket 03 > 首次 0 连接器自动放行 -> 签发令牌后自动上锁 -> 锁定态 /oauth/register 与 /oauth/authorize 回 404 -> 已配对刷新不受影响 -> 面板开窗/配对重锁/手动锁/到期自动锁`（配套 `oauth.test.ts` / `oauth-http.test.ts` / `panel.test.ts` 全部通过）。
