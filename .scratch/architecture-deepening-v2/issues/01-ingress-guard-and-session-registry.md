# 01: 协议层抽出 IngressGuard 与 SessionRegistry 深模块

**What to build:** 将 `src/mcpService.ts` 中混载的四级公网安全门禁与会话生命周期/持久化逻辑，拆分为 `IngressGuard` 与 `SessionRegistry` 两个可独立内存单测的深模块；`mcpService.ts` 退回薄 HTTP 装配层，`panel.ts` 不再跨缝隙传递 `preserveSessions` 策略参数。

**Blocked by:** None (可立即开工)

**Status:** done

## 推进节奏建议

建议按两段 TDD 红绿推进：先抽出 `IngressGuard` 并跑通其纯内存单测 → 再抽出 `SessionRegistry` 并跑通其纯内存单测 → 最后移除 `preserveSessions`、收薄 `mcpService.ts` 与 `panel.ts` 并跑全量门禁。

## 验收清单

- [x] 抽出 `IngressGuard` 深模块（通过参数注入配置引用、时钟函数、`GoogleCidrMatcher` 与 `isPairingOpen` / `validateAccessToken` / `wwwAuthenticate` 回调），对外提供分阶段检查方法（入口门禁、配对锁、`/mcp` Host/Origin 同源校验、鉴权与 `invalid_token` 按 IP 滑动窗锁定）、动态公网域名同步、拦截计数（公网静态图标 404 不计入）以及 `googleCidr` 后台刷新启停。
- [x] `src/mcpService.ts` 退回薄 HTTP 装配层并严格维持 ADR-0012 完整 8 步顺序：`入口门禁 → 配对锁 → OAuth 端点 → /health → 静态图标 → /mcp Host/Origin 校验 → 无凭据已知 sid DELETE 兼容（未知 sid 或错令牌仍落入下步 401）→ 鉴权与 invalid_token 独立防爆破锁`。
- [x] 抽出 `SessionRegistry` 深模块（注入配置引用、会话落盘路径与时钟函数），完整收敛内存 `sessions`、7 天 TTL + 500 条淘汰 + 60 秒节流刷盘的 `persistedSessions`、30 分钟空闲仅释放内存实例不遗忘持久化索引、旧/失效 `Mcp-Session-Id` 带 `initialize` 忽略旧头签发新会话、恢复态 `GET /mcp` 返回 `405`（`Allow: POST, DELETE`）、无凭据已知 `sid` `DELETE /mcp` 兼容以及显式 `DELETE` / `revokeAll` 遗忘。
- [x] `McpService.stop()` 在释放内存会话前刷盘保存最新 `persistedSessions` 并默认保留索引，移除对调用方暴露的 `preserveSessions` 策略开关（显式清空全部会话统一走 `revokeAllAuth()`）；`src/panel.ts` 与 `src/index.ts` 同步简化调用点。
- [x] 新增 `IngressGuard` 与 `SessionRegistry` 的纯内存单元测试（不拉起真实 HTTP 监听端口且无残留定时器），覆盖门禁顺序、滑动窗锁定与过期解封、7 天恢复与超期 404、空闲释放后透明恢复、旧头重 `initialize`、恢复态 `GET -> 405`、显式 `DELETE`/`revokeAll` 后 404。
- [x] `npm run typecheck`、既有 `tests/http.test.ts`、`tests/security-hardening.test.ts`、`tests/panel.test.ts`、`tests/observability.test.ts` 与全量 `npm run check` 全部通过，且服务日志严格遵守脱敏边界（不含令牌原文与 `"authorization"` 字样）。

## Comments

- **IngressGuard 抽出与纯内存单测**：新建 `src/ingressGuard.ts` 与 `tests/ingress-guard.test.ts`（4 条纯内存用例覆盖 `google` 模式探针头/图标静默 404/UA/Google CIDR、配对锁、动态公网域名 Host/Origin 校验、以及 `invalid_token` 按 IP 滑动窗 429 锁定与 5 分钟解封）。
- **SessionRegistry 抽出与 01b50a7 不变量收敛**：新建 `src/sessionRegistry.ts` 与 `tests/session-registry.test.ts`（5 条纯内存用例覆盖 `initialize`、`stop()` 默认保留索引、重启恢复与恢复态 `GET -> 405`、30 分钟空闲释放透明恢复、旧头重 `initialize`、无凭据已知 `sid` `DELETE` 兼容、`revokeAll()` 清空，以及 500 条淘汰同步清理 `lastPersistedAt`/`resumedLogged` 与写盘失败不推进节流时间戳）。
- **薄装配层与去 `preserveSessions`**：`src/mcpService.ts` 精简至 240 行并严格保持 ADR-0012 8 步顺序；移除 `McpService.stop()` 的 `preserveSessions` 参数，同步简化 `src/index.ts` 与 `src/panel.ts`。
- **全量验证**：`npm run typecheck` 与 `npm run check` 全绿（21 个 vitest 文件 258 条用例 + 164 条 Rust 用例 + `smoke` 全部通过）。
- **8-subagent 复审收口**：合并 `src/ingressGuard.ts` 中 `http:`/`https:` 默认端口同源校验分支；`src/sessionRegistry.ts` 抽出 `deletePersistedSession` 去重；`tests/session-registry.test.ts` 补齐鉴权后显式 `DELETE /mcp` 覆盖（活跃会话与仅持久化会话），复跑 `npm run typecheck && npm run check` 全绿（22 个 vitest 文件 266 条用例 + 168 条 Rust 用例 + `smoke`）。
