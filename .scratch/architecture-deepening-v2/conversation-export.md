# 架构深化 v2（architecture-deepening-v2）规划对话导出

## 背景与触发事件

本轮规划紧接在 `v0.4.0` 发布与连续排雷之后，直接由以下已验证的真实故障驱动：

1. **原对话 404 会话锁死事故（commit `425fe3a`）**：
   - `src/mcpService.ts` 将 `IDLE_SESSION_MS`（30 分钟）混用作持久化会话 TTL，且 `releaseSession(..., "idle", forgetSession)` 误删 `sessions-store.json`；
   - `src/panel.ts` 的 `stop` / `restart` / `reload` 调用 `service.stop()` 漏传 `{ preserveSessions: true }`，把刚建好的活跃会话清空；
   - `POST /mcp` 先判 `if (sessionId)` 再判 `hasInitializeMessage`，导致带旧头重试 `initialize` 被 404 拦死；
   - 已恢复会话收到 `GET /mcp` 返回 404 而非 405。
2. **macOS CI 暴露的执行器关停死锁（commit `b0965db`）**：
   - `crates/executor/src/main.rs` 中 `LanePool::shutdown(&self)` 未释放结构体内部的 `out_tx`，导致 `writer.join()` 死锁，`kill_all_running()` 在任何平台均未执行；
   - Windows 本地因 `2.5s` 超时后 `taskkill /T /F` 与 Job Object（`KILL_ON_JOB_CLOSE`）掩盖了死锁；修完后本地相关测试耗时直降 2–3 秒；
   - macOS CI 同步暴露 `tests/support/server.ts` 先 `rmSync` 后等 `exit`（`ENOTEMPTY`）、`tests/http.test.ts` 复用目录写 `sessions-store.json` 被异步 `SIGTERM` 覆盖、以及 `crates/tray/src/hotswap.rs` 缺 `shutdown(Shutdown::Write)` 导致 `ECONNRESET`（commit `8618462`）。
3. **复盘环境改进已单独提交（commit `9cddd80`）**：
   - `tests/jobs.test.ts` 补 `orphanSession.close()` `< 2200ms` 关停死锁门禁；
   - `scripts/hooks/pre-commit` 补 `child.kill()` 紧跟 `rmSync(` 静态护栏；
   - `scripts/release.mjs` 补 `--update-draft`（叠加 `--publish` 转正）及 `tests/release.test.ts` 单测与 30s 超时放宽；
   - `AGENTS.md` 补跨平台测试约定与 `mcpService.ts` 会话持久化导航指针。

## 热点代码实测体量（`wc -l`）

- `crates/executor/src/main.rs`：1440 行
- `src/mcpService.ts`：1050 行
- `src/panel.ts`：849 行（配合 `tunnel.ts` 353 行、`quickTunnel.ts` 373 行、`tailscale.ts` 215 行）
- `src/tools.ts`：752 行 + `src/executor.ts`：520 行

## 用户拍板决策

1. **范围**：4 个架构深化候选全部纳入同一份规格 `.scratch/architecture-deepening-v2/spec.md`（可视化报告已存 `.scratch/architecture-review-20261129.html`）。
2. **三个公开测试缝隙已确认**：
   - 缝隙 1：复用既有端到端入口（`http` / `security-hardening` / `panel` / `tunnel` / `mcp` / `jobs` / `bash` / `log` / `observability`）作为零行为回退总闸；
   - 缝隙 2：协议层新增 `IngressGuard`、`SessionRegistry`、`TunnelCoordinator` 纯内存单测；
   - 缝隙 3：执行层新增 `runtime::run(BufRead, Write, ...)` 泛型 I/O 内存管道 Rust 单测。
3. **4 张垂直切片任务票与依赖已确认**：
   - `01-ingress-guard-and-session-registry`（Blocked by: None）
   - `02-tunnel-coordinator-and-adapters`（Blocked by: 01）
   - `03-executor-runtime-and-op-modules`（Blocked by: None）
   - `04-typed-executor-client`（Blocked by: None）

## 关键红线与范围边界

- 纯内部深化重构，不改对外 MCP 工具名/Schema/返回格式、面板 API 契约、配置文件与持久化 JSON 格式。
- 不触碰 `crates/tray/` 与打包/发布脚本；不启用日常 GitHub Actions CI（遵守 ADR-0003 / ADR-0014）。
- 严格遵守 `GLOSSARY.md` 领域词与禁用词（如禁止「强杀」「默认黑名单」「桥接层」）。
- 严禁读取或打印仓库根 `config.json`；未经用户确认不执行 `git commit` / `git push` 或热切换线上服务。
