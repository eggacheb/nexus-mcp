# macOS 跨平台路线、零成本分发与手动构建边界

Status: accepted

为支持 macOS 同时严守零额外付费与低维护成本，确定以下架构与分发边界：

1. **一步到位三件套 `.app` 交付（保留 headless 兜底）**：不再为 macOS 单独维护过渡 CLI 启停脚本，直接交付与 Windows 同构的三件套（`Nexus MCP.app/Contents/MacOS/{nexus-mcp, nexus-server, nexus-executor}`，设置与管控仍在浏览器面板），同时保留 `NEXUS_TRAY_HEADLESS=1` 供无头测试与调试。
2. **仅官方支持 `darwin-arm64` 且协议层统一打 Node SEA**：与 Windows 共享 `esbuild` 单文件打包链，macOS 构建执行 `codesign --remove-signature` → `postject --macho-segment-name NODE_SEA` → `codesign --sign -`，避免用户本机 Node 依赖与后台进程丢失 Homebrew `PATH`。
3. **全程零成本分发**：不购买 Apple Developer ID 证书，全程使用免费 ad-hoc 签名（`codesign --sign -`）。主安装渠道统一走 `curl | sh` 安装脚本，将 `Nexus MCP.app` 安装至 `~/Applications/Nexus MCP.app`（不打浏览器 `com.apple.quarantine`，免 Gatekeeper 弹窗）；浏览器手动下载在 Release Notes 附 `xattr -dr com.apple.quarantine` 或系统设置放行指引，不依赖已弃用 `--no-quarantine` 的 Homebrew Cask。
4. **单目录收口与新 inode 原子热切换**：macOS 配置、日志与数据统一收口于 `~/Library/Application Support/nexus-mcp/`（保留 `NEXUS_MCP_CONFIG` 覆盖），开机自启统一走 `~/Library/LaunchAgents/*.plist`（不依赖强绑定正式签名的 `SMAppService`）；热切换必须写临时文件再 `rename` 换出新 inode，严禁原地覆写已签名 Mach-O，避免触发内核代码签名缓存 `SIGKILL`。
5. **macOS 运行时约定**：`shell: "auto"` 过滤非 POSIX 的 `fish`/`nu` 回退 `/bin/zsh` → `/bin/bash`，执行走 `-c` 并在启动期补齐常见 Homebrew/用户 `PATH`；严禁注入 macOS 不存在的 `LC_ALL=C.UTF-8`（兜底 `LANG=en_US.UTF-8`）；树杀采用 Unix 独立进程组 + `killpg` 两阶段升级与管道排空超时；沙箱根与目标双端 `canonicalize()` 处理 `/private/*` 与 APFS；`HTTPS_PROXY` 未设时以 `scutil --proxy` 只读回退。
6. **严守 ADR-0003 的零 GitHub Actions 边界**：彻底移除 `.github/workflows/`，日常检查全部在本地 `npm run check` 执行；macOS `darwin-arm64` 预编译产物通过 GitLab 镜像仓 + Codemagic 免费版（Apple Silicon `mac_mini_m2`，`codemagic.yaml` 仅手动触发、严禁配置 `triggering` 自动 CI）经 `scripts/build-macos-codemagic.mjs` 触发构建并下载到本地 `release/`，再由 `gh release upload` 附挂到 GitHub Release（选型调研见 `docs/research/macos-build-alternatives.md`）。

## Considered Options

- **GitHub Actions `workflow_dispatch` 手动构建**：放弃。虽可手动触发，但仓库存在 `.github/workflows/` 仍会增加 GitHub 账号风控风险，已彻底移除并迁至 GitLab + Codemagic。
- **Windows 本机交叉编译 macOS**：放弃。Apple SDK 许可与 `AppKit`/`codesign` 限制导致无法可靠产出与验证 macOS 原生包。
- **购买 $99/年 Apple Developer ID + `notarytool` 公证 + Homebrew Cask**：放弃。不符合零预算约束；`curl | sh` 已能覆盖技术用户与自用场景的无弹窗安装。
- **macOS 改用系统/Homebrew Node + JS Bundle**：放弃。后台 `LaunchAgent`/`.app` 易丢失 Homebrew `PATH`，且破坏与 Windows Node SEA 的同构维护。

## Consequences

- 浏览器直接下载未公证的 `.zip`/`.dmg` 在 macOS Sequoia+ 会触发 Gatekeeper 拦截，必须引导用户优先使用 `curl | sh` 或执行一次性 `xattr` 放行。
- Intel Mac（`darwin-x64`）不做官方预编译承诺，仅可自行从源码构建。
- 阶段 2 菜单栏 `.app` 的交互、TCC 权限与 Tailscale Funnel 端口转发需在真实 Mac 上完成人工实测后再对外发布。
