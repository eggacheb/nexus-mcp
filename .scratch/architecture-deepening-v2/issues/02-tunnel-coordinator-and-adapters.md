# 02: 协议层抽出 TunnelCoordinator 与统一 TunnelAdapter 缝隙

**What to build:** 在面板与三种真实隧道渠道（命名隧道、临时隧道、Tailscale Funnel）之间建立统一 `TunnelAdapter` 缝隙，并抽出 `TunnelCoordinator` 深模块统一承接四态单通道互斥、状态灯聚合、动态公网域名同步、Tailscale 探测缓存与优雅关停，消除 `src/panel.ts` 与 `src/status.ts` 中的重复四态分支。

**Blocked by:** 01: 协议层抽出 IngressGuard 与 SessionRegistry 深模块

**Status:** ready-for-agent

## 验收清单

- [ ] 定义统一 `TunnelAdapter` 内部缝隙，并为命名隧道（`TunnelManager`）、临时隧道（`QuickTunnelManager`）与 Tailscale Funnel（`tailscale`）提供三个真实 adapter，保留各自既有守护、按需下载、状态信号语义及测试导出（`TunnelManager`、`TunnelManagerOptions`、`cloudflaredBinaryName`）。
- [ ] 抽出 `TunnelCoordinator` 深模块并移除 `src/status.ts` 中的四态 `tunnelStatus()` 分支（导出 `probeMetrics`，保留其余既有探测与运行身份导出）；对外仅暴露精简接口（`switchMode`、`start`、`stop`、`reloadConfig`、`status`、`activePublicUrl`、`detectTailscale`、`autoStartIfConfigured`、`shutdown(includeTunnel)`），内部集中负责四态单通道互斥（切往新渠道前先停旧渠道）、配置持久化、Tailscale 3 秒探测缓存与 `approvalUrl` 防覆盖保护，以及每次渠道变更后自动同步动态公网域名到 `McpService.setDynamicPublicUrls`。
- [ ] 由 `src/index.ts` 构造单一 `TunnelCoordinator` 实例并注入 `startPanel`（同时经 `autoStartIfConfigured()` 处理命名隧道自启）；`src/panel.ts` 移除所有 `activeMode === "quick" | "tailscale" | "named"` 重复分支与闭包内 `lastTailscale` 缓存状态，`POST /api/shutdown` 与 `panel.close()` 统一经 `coordinator.shutdown(includeTunnel)` 收口（遵守 ADR-0004 / ADR-0009：`includeTunnel=false` 时绝不停命名隧道，仅取消其自动重启计划）。
- [ ] 新增 `TunnelCoordinator` 的纯内存单元测试（注入内存 stub adapter，不拉起真实 `cloudflared` 或 `tailscale` 进程），覆盖四态互斥切换（切前停旧）、命名隧道缺失配置拒绝、动态公网域名同步回调、Tailscale 3 秒缓存与 `approvalUrl` 防覆盖、`reloadConfig` 重建/回收旧受管隧道与 `shutdown(includeTunnel=true/false)` 行为。
- [ ] `npm run typecheck`、既有 `tests/tunnel.test.ts`、`tests/panel.test.ts`、`tests/observability.test.ts` 与全量 `npm run check` 全部通过。
