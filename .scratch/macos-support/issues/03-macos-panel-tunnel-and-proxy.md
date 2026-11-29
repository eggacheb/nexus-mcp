# 03: macOS 面板选目录、动态 Shell 选项、隧道代理与最小手动验证 workflow

**What to build:** 打通 macOS 下的**面板**交互、**隧道**生命周期、系统代理继承，并落地最小版仅 `workflow_dispatch` 触发的 macOS runner 验绿 workflow：在进入托盘改造前先把核心跨平台底座在真实 macOS runner 上跑通编译与测试。

**Blocked by:** 01-macos-shell-env-and-process-tree, 02-macos-sandbox-paths-config-and-rg

**Status:** done

## Acceptance Criteria

- [x] `/api/settings` 动态返回当前平台支持的 Shell 选项列表（macOS 为 `auto`/`zsh`/`bash`，Windows 保持 `auto`/`git-bash`/`pwsh`），**面板**前端据此渲染 `#set-shell` 且不再在 macOS 显示 Windows 专属文案。
- [x] macOS 下 `POST /api/browse` 调用 `osascript` 的 `choose folder` 返回选中目录的 POSIX 路径（用户取消返回空串，支持可注入执行桩做自动化测试）；`src/index.ts` 启动打开**面板**在 macOS 调用 `/usr/bin/open`。
- [x] `cloudflared` 在 macOS 优先探测 `/opt/homebrew/bin/cloudflared`、`/usr/local/bin/cloudflared` 与 `PATH`；缺失时自动下载 `cloudflared-darwin-arm64.tgz` 解压至 `~/Library/Application Support/nexus-mcp/bin/cloudflared`（对齐 ADR-0014 单目录收口，去除 `src/quickTunnel.ts` 的 `~/.nexus-mcp/bin` 与 `.exe` 硬编码）、设置 `0o755` 并校验解压后二进制的 SHA-256；外部进程检测与停止使用 `pgrep -x` / `pkill -x`（继续兼容 `NEXUS_TUNNEL_EXTERNAL=off` 与外部桩隔离）；同步清理 `src/status.ts` 中的 `cloudflared.exe` 提示文案。
- [x] `tailscale` 在 macOS 探测 `/Applications/Tailscale.app/Contents/MacOS/Tailscale`、`/opt/homebrew/bin/tailscale`、`/usr/local/bin/tailscale` 与 `PATH`，提示文案按平台准确表述。
- [x] macOS 启动且未设置 `HTTPS_PROXY`/`HTTP_PROXY` 时，通过 `scutil --proxy` 只读解析系统启用中的 HTTP/HTTPS 代理并注入进程环境（解析失败静默降级不阻断启动，含纯解析单元测试）。
- [x] 改造 `tests/panel.test.ts`（按平台测试合法 Shell 切换，不再在 macOS 提交 `pwsh`）与 `tests/tunnel.test.ts`（去除 `cloudflared.exe` 硬编码），覆盖上述跨平台行为。
- [x] 新增最小版 `.github/workflows/build-macos.yml`：触发器**仅限 `workflow_dispatch`**（严禁配置 `push`/`pull_request` 自动 CI），在 `macos-arm64` runner 上仅跑核心底座验证——`npm run build:executor && tsc -p tsconfig.json`、`cargo clippy --manifest-path crates/executor/Cargo.toml --all-targets -- -D warnings`、`cargo test --manifest-path crates/executor/Cargo.toml`、`vitest`（显式排除尚未适配的 `tests/deploy-local.test.ts`）与 `npm run smoke`（待 06 票升级为全量 `npm run check` + `.app` 打包 + `package:smoke`）；补充静态断言确保 workflow 仅允许 `workflow_dispatch`，Windows 本机 `npm run check` 全绿。

## Comments

- AC1（动态 Shell 下拉与面板去 Windows 硬编码）：`src/panel.ts`、`src/panelPage.ts`；对应测试 `tests/panel.test.ts`「shell 切换为当前平台支持的非 auto 值：保存后接口返回新值且下发 supportedShells」。
- AC2（macOS `osascript` 选目录与 `/usr/bin/open`）：`src/panel.ts`（`pickFolderForPlatform`）、`src/index.ts`（`openPanelInBrowser`）；对应测试 `tests/panel.test.ts`「macOS 目录选择（pickFolderForPlatform）调用 osascript 返回 POSIX 路径且用户取消返回空串」。
- AC3（`cloudflared` 探测、tgz 解压后 SHA-256 校验、单目录收口、`pgrep`/`pkill` 与状态文案清理）：`src/quickTunnel.ts`、`src/tunnel.ts`、`src/status.ts`；对应测试 `tests/tunnel.test.ts`「macOS 下 cloudflared 缓存目录收口至 Application Support/nexus-mcp/bin 且不含 .exe」「按需下载 cloudflared」「外部已运行的 cloudflared 被采用而不重复拉起」。
- AC4（`tailscale` macOS 路径探测与平台文案）：`src/tailscale.ts`；对应测试 `tests/tunnel.test.ts`「Tailscale Funnel 与四态单通道互斥」。
- AC5（macOS `scutil --proxy` 只读解析与启动注入）：`src/proxy.ts`、`src/index.ts`；对应测试 `tests/tunnel.test.ts`「parseScutilProxy 正确解析启用中的 HTTP/HTTPS 代理，未启用或格式异常安全降级」。
- AC6 & AC7（跨平台测试改造与仅 `workflow_dispatch` 的 `.github/workflows/build-macos.yml`）：`.github/workflows/build-macos.yml`、`tests/panel.test.ts`、`tests/tunnel.test.ts`；对应测试 `tests/tunnel.test.ts`「.github/workflows/build-macos.yml 仅允许 workflow_dispatch，严禁 push/pull_request 自动 CI」，已通过 `npm run typecheck` 与 vitest 2 文件 45 passed。

## References (只读参考，严禁在 `cankaoproject/` 内修改或构建)

- `docs/research/macos-support.md`
- `docs/adr/0014-macos-support-and-zero-cost-distribution.md`
- `docs/adr/0003-no-github-actions.md`
- `cankaoproject/opencode/packages/desktop/src/main/service/shell-env.ts`
