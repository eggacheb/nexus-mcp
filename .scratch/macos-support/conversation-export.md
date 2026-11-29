# macOS 跨平台支持规划对话导出

> 导出日期：2026-11-29  
> 对应规格：`nexus-mcp/.scratch/macos-support/spec.md`  
> 对应 ADR：`nexus-mcp/docs/adr/0014-macos-support-and-zero-cost-distribution.md`（并修订 `0003-no-github-actions.md`）

## 1. 背景与调研事实沉淀

在规划阶段完成了两轮并行一手调研并已落盘：
- **`docs/research/macos-support.md`**：
  - 盘点了 `nexus-mcp` v0.2.1 全部 4 层（`crates/executor/`、`crates/tray/`、`src/`、`scripts/` + `tests/`）的 Windows 耦合点。
  - 核实 macOS 运行时原语：`CommandExt::process_group(0)` + `killpg`、管道排空 EOF 超时、`tray-icon` + `muda` 主线程事件循环、`LSUIElement = true`、`flock(2)`、`LaunchAgents` plist vs `SMAppService`、`/usr/bin/open`、`/bin/zsh` 与 macOS 不存在 `C.UTF-8` locale、`scutil --proxy`、APFS 大小写与 `/private/*` 符号链接、`ripgrep`/`cloudflared`（SHA-256 对应解压后二进制）/`tailscale` macOS 路径。
  - 核实 macOS 打包与签名：Node 22/24 SEA 必须 `codesign --remove-signature` → `postject --macho-segment-name NODE_SEA` → `codesign --sign -`（Node SEA 官方 CI 仅测 `darwin-arm64`）；macOS Sequoia 15+ 取消右键「打开」绕过；Homebrew 5.0 弃用 `--no-quarantine` 并将在 2026-09 前移除未公证 Cask；Apple 官方禁止原地覆写已签名 Mach-O（内核按 inode 缓存签名，原地覆写导致 `SIGKILL`），热切换必须写临时文件再 `rename` 换新 inode。
- **`docs/research/codex-opencode-cross-platform.md`**：
  - 对比 OpenAI Codex（`openai/codex` `rust-v0.172.0`）与 OpenCode（`anomalyco/opencode` `v2.x`）的一手跨平台实现。
  - 直接借鉴：Codex `spawn.rs` / `child_reaper.rs` 的 Unix 进程组 + macOS 关闭多余继承 FD + 异步回收、Codex 区分系统顶层别名与嵌套软链防御、OpenCode `Shell.acceptable()` 过滤非 POSIX 的 `fish`/`nu`、Codex 统一单目录口径避免目录分裂。
  - 明确避坑：绝不向 macOS 注入 `LC_ALL=C.UTF-8`（Codex `#9354`）；恢复 GUI `PATH` 先拼 Homebrew/用户常见路径保底再短超时探测登录 Shell（OpenCode `#62732`）；`.app` 的 `Info.plist` 声明 Desktop/Documents/Downloads TCC 描述（OpenCode `#56479`）。

## 2. 用户拍板的关键决策与硬约束

1. **全程零预算（不花钱）**：不购买 $99/年 Apple Developer ID，不做 `notarytool` 公证，不维护 Homebrew Cask；全程免费 ad-hoc 签名（`codesign --sign -`），主安装渠道走 `curl | sh`（免浏览器 `com.apple.quarantine`），浏览器手动下载附 `xattr -dr com.apple.quarantine` 指引。
2. **一步到位三件套 `.app`（保留 headless 兜底）**：用户主动询问阶段 1 与阶段 2 能否同时干，确认合在一起一步到位交付 `Nexus MCP.app`（内置 `nexus-mcp`、`nexus-server`、`nexus-executor`）并保留 `NEXUS_TRAY_HEADLESS=1` 供无头测试，省掉过渡 CLI 启停脚本；拆票上前半段先稳核心底座，后半段接续托盘与打包。
3. **GitHub Actions 边界松动（仅限 macOS 手动构建）**：用户明确「GitHub Actions 只用来构建 Mac 没问题，只要不把 CI 检查放在 GitHub 上跑就行」。因此修订 `ADR-0003` 与 `AGENTS.md`，继续严禁 `push`/`pull_request` 自动 CI，仅允许 `workflow_dispatch` 手动触发 macOS runner 构建并附挂产物到 Draft Release。
4. **架构与运行时**：仅官方支持 `darwin-arm64`；协议层统一打 Node SEA 单文件；配置、凭证、**服务日志**与默认**沙箱根**统一收口于 `~/Library/Application Support/nexus-mcp/`（保留 `NEXUS_MCP_CONFIG` 覆盖）；开机自启统一走 `~/Library/LaunchAgents/*.plist`；热切换强制临时文件 + `rename` 换新 inode。
5. **领域术语同步**：已更新 `nexus-mcp/GLOSSARY.md` 中 **托盘宿主** 与 **树杀** 两词，完成去 Windows 化并剥离具体 API 名称。
6. **测试缝隙确认**：确认复用 3 个高层公开缝隙——① MCP 客户端入口（`tests/support/server.ts`）、② 面板 HTTP API 与隧道控制缝隙（`tests/panel.test.ts` / `tests/tunnel.test.ts`）、③ `scripts/smoke-package.ts` 无头冒烟 + `cargo test` 临时目录单测；真实菜单栏渲染、明暗模式、TCC 弹窗与 Tailscale Funnel 端口转发列为真 Mac 人工验收项。
7. **参考文件要求**：用户明确要求将 `cankaoproject/codex` 与 `cankaoproject/opencode` 的参考文件路径写入对应任务票（注明只读参考、严禁修改或构建）。
