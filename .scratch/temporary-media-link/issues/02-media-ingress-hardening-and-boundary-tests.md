# 02: 入口门禁 CIDR 固化、动态隧道切换回归与边界对抗测试

**What to build:** 基于 01 号票实机拉取门禁测得的远程计算机出口 IP 实况，在**入口门禁**固化 `ingressMode: "google"` 下 `/media/<token>` 的最终来源 IP 策略并脱敏回写 `ADR-0016`；完善单一活跃公网 origin 在**临时隧道** / Tailscale（含未开启 Funnel 时不劫持）切换与清空场景的端到端回归；并在公开测试缝隙补齐 TTL 精确边界、消费后跨 TTL 传输不中断、容量淘汰、并发双拉取竞态、方法限制不消耗令牌、签发后文件变更（删除/超限/内容被替换为非白名单）、吊销授权清空令牌及按生效分支划分的门禁全矩阵测试。

**Blocked by:** 01 (`01-temporary-media-link-core-and-live-gate.md`，依赖核心链路落地及实机经 Cloudflare 隧道测得的远程计算机出口 IP 与 `goog.json` 匹配结论)

**Status:** done

## 参考文件路径

- 规格与决策：`nexus-mcp/.scratch/temporary-media-link/spec.md`、`nexus-mcp/docs/adr/0016-temporary-media-link.md`、`nexus-mcp/docs/adr/0012-ingress-gate-and-pairing-lock.md`、`nexus-mcp/GLOSSARY.md`
- 前置票实测结论：`nexus-mcp/.scratch/temporary-media-link/issues/01-temporary-media-link-core-and-live-gate.md`（`## Comments` 中的出口 IP 与 `google_cidr` 实测记录）
- 协议层源码：`nexus-mcp/src/ingressGuard.ts`、`nexus-mcp/src/googleCidr.ts`、`nexus-mcp/src/mcpService.ts`、`nexus-mcp/src/tunnelCoordinator.ts`、`nexus-mcp/src/tailscale.ts`、`nexus-mcp/src/mediaLinks.ts`、`nexus-mcp/src/tools.ts`
- 协议层测试：`nexus-mcp/tests/ingress-guard.test.ts`、`nexus-mcp/tests/http.test.ts`、`nexus-mcp/tests/tunnel-coordinator.test.ts`、`nexus-mcp/tests/support/server.ts`

## 验收清单

- [x] **入口门禁 CIDR 策略固化与 ADR 脱敏回写**：根据 01 号票 `## Comments` 记录的远程计算机出口 IP 实测结论，在 `src/ingressGuard.ts` 锁定 `ingressMode: "google"` 下 `/media/<token>` 的最终策略：
  - **分支 A（全部实测出口 IP 稳定落入 Google 官方 `goog.json` CIDR）**：对公网 `/media/<token>` 同步强制校验 `googleCidr.matches(ip)` 与 `Google-Agent` UA（任一未命中返回隐身 `404`；并注明与 `/mcp` 一致，Tailscale Funnel 无 `CF-Connecting-IP` 时需切 `ingressMode: "any"`）。
  - **分支 B（任一实测出口 IP 落在 `goog.json` 之外或存在波动）**：正式固化 `Google-Agent` UA + 256-bit 一次性短时令牌 + 隐身 `404` 策略（不叠加 IP 拦截），并在代码注释中写明实测依据。
  - 将实测日期、`google_cidr` 命中结论、网段/归属概况与最终生效策略同步回写 `docs/adr/0016-temporary-media-link.md` 与 `spec.md` 备注（**不得将原始出口 IP 硬编码进公开 ADR**）。
- [x] **入口门禁与令牌时效纯内存单测（补充缝隙 B）**：
  - 在 `tests/ingress-guard.test.ts` 按上方实际生效分支验证 `/media/<token>` 矩阵：
    - 若走分支 A：断言 `google` 模式下「合规 UA + 匹配 Google IP」放行、「合规 UA + 非 Google IP」隐身 `404`、「公网代理头但无有效 `CF-Connecting-IP`」隐身 `404`、「非合规 UA」隐身 `404`；
    - 若走分支 B：断言 `google` 模式下「合规 UA + 非 Google IP」仍放行、「非合规 UA」隐身 `404`；
    - 两分支均须覆盖：非法空路径 `/media/` 与多段路径 `/media/a/b` 在门禁层走 `path_not_allowed` 返回隐身 `404`、`ingressMode: "any"` 无 UA 放行、无代理头本机回环直连放行。
  - 针对 `src/mediaLinks.ts` 注入 `now()` 校验 `180 秒` 精确边界（到期前有效、到期即失效）、`consume()` 成功后即便推进时钟越过 `expiresAt` 也不影响已取出记录的后续传输、`64` 条容量上限（满额时优先清过期项、仍满则淘汰最旧项）以及 `clear()` 清空行为。
- [x] **端到端并发、对抗与动态隧道切换回归（主缝隙）**：
  - 并发向同一有效 `/media/<token>` 发起双 `GET` 请求时，仅 1 个请求返回 `200` 与完整字节，另 1 个立即返回隐身 `404`（验证原子消费）。
  - 非 `GET` 方法（`POST`、`HEAD`、`PUT`）访问有效令牌返回隐身 `404` 且**不得消耗令牌**（紧随其后的合法 `GET` 仍成功返回 `200` 与完整字节）。
  - `read` 签发后、下载前目标文件被删除、膨胀超过 `40 MiB` 或内容被替换为非白名单字节时，`GET /media/<token>` 均返回隐身 `404` 且服务不崩溃（绝不返回 JSON-RPC 500）；调用 `revokeAllAuth()` 后已签发未消费的令牌立即失效返回隐身 `404`。
  - 在测试进程内直接组合 `createMcpService(config)` + `TunnelCoordinator`（或经 `startServer({ env: { NEXUS_QUICK_TUNNEL_STUB / NEXUS_TAILSCALE_STUB } })` 注入动态隧道桩），验证已有 MCP 会话在**临时隧道** / Tailscale 启动、切换、未开启 Funnel 的 Tailscale 不劫持命名隧道与关闭清空后，无需重连即可实时切换签发 origin 或恢复「需先启用公网**隧道**」可读提示，且带尾部 `/` 或路径的隧道地址均被正确归一为纯 origin。
- [x] **全量与跨平台门禁**：`npm run check` 与 `cargo clippy --manifest-path crates/Cargo.toml --target aarch64-apple-darwin --all-targets -- -D warnings` 均退出码 0 通过。

## Comments

### 验收映射与双轴审查结论
1. **入口门禁分支 B 固化与脱敏回写**：依据 01 号票 `2026-12-01` Cloudflare 隧道实测结论（两次拉取 `google_cidr=false`），在 `src/ingressGuard.ts` 正式固化分支 B（`Google-Agent` UA + 256-bit 一次性短时令牌 + 隐身 `404`，不叠加 IP 拦截），并将实测日期、结论与网段概况脱敏回写 `docs/adr/0016-temporary-media-link.md` 与 `spec.md`（零原始出口 IP 硬编码）。
2. **补充缝隙 B（门禁矩阵与令牌时效单测）**：`tests/ingress-guard.test.ts` 新增 `临时媒体链 /media/<token> 入口门禁矩阵（分支 B：google 模式校验 Google-Agent UA，非法路径走 path_not_allowed，any 与本机直连放行）` 与 `MediaLinkStore 精确校验 180 秒 TTL 边界、消费后跨 TTL 不中断、64 条容量淘汰与 clear()`。
3. **主缝隙（并发/对抗/动态隧道切换回归）**：`tests/media-link.test.ts` 新增 `并发双 GET 原子消费、非 GET 方法不消耗令牌、签发后文件删除/超限/篡改均返回隐身 404` 与 `动态隧道切换（临时隧道 / Tailscale Funnel 未开启不劫持 / 命名隧道 / 清空）与 revokeAllAuth() 实时生效`。
4. **单票双轴审查**：Spec 轴 **PASS**；Standards 轴指出 `tests/media-link.test.ts` 动态隧道用例中 `process.env` 与 `service.start()` 在 `try` 外存在异常泄漏风险，已将 `try` 提前并在 `finally` 判空清理恢复；未修低风险建议：单测内联 3 套隧道桩可按需抽离。复测全量 `npm run check` 与 macOS `cargo clippy` 均退出码 0 通过。
