# macOS 跨平台支持规格

Status: ready-for-agent

## Problem Statement

当前 `nexus-mcp` 虽然在架构上把**协议层**（TypeScript）、**执行层**（Rust）与**托盘宿主**（Rust）解耦，但运行期、打包脚本与测试套件深度绑定 Windows：默认 Shell 强依赖 `git-bash` 与 `pwsh`、**执行层**在非 Windows 下缺少真正的进程树**树杀**且强注 macOS 不存在的 `LC_ALL=C.UTF-8`、**沙箱根**路径校验未处理 macOS `/private/*` 别名与 APFS 大小写、**隧道**与**面板**选目录依赖 `.exe`/`tasklist`/`taskkill`/PowerShell WinForms、**托盘宿主**仅实现 Win32 托盘与 `.lnk` 自启、**热切换**原地覆写会破坏 macOS 内核签名缓存，导致 Apple Silicon Mac 用户无法安装、运行或更新本服务。

## Solution

以零额外付费（不购买 Apple Developer ID）为前提，一步到位交付与 Windows 同构的 Apple Silicon（`darwin-arm64`）三件套 `Nexus MCP.app`（内含**托盘宿主** `nexus-mcp`、Node SEA **协议层** `nexus-server` 与 Rust **执行层** `nexus-executor`，并保留 `NEXUS_TRAY_HEADLESS=1` 无头运行模式）。

用户通过 `scripts/install-macos.sh`（`curl | sh`）将 `Nexus MCP.app` 装入 `~/Applications/Nexus MCP.app`（免浏览器 `com.apple.quarantine` 拦截），运行期配置、凭证、**服务日志**与控制文件统一收口于 `~/Library/Application Support/nexus-mcp/`（保持 `.app` 包内部运行期只读），开机自启走 `~/Library/LaunchAgents/*.plist`，**热切换**通过写临时文件后原子 `rename` 换出新 inode 保持**隧道**不断；macOS 预编译产物由仅手动触发（`workflow_dispatch`）的 GitHub Actions `macos-arm64` workflow 构建并附挂到 Draft Release，日常 CI 仍全部留在本地 `npm run check`。

## User Stories

1. 作为 Apple Silicon Mac 用户，我想通过一条 `curl | sh` 命令把 `Nexus MCP.app` 安装到 `~/Applications/` 且不弹出 Gatekeeper 拦截窗，以便零门槛启动服务并在浏览器打开**面板**完成**连接器**配对。
2. 作为 Mac 用户，我想在顶部菜单栏看到**托盘宿主**的**状态灯**图标与完整快捷菜单（打开**面板**、重启服务、启停**隧道**、打开日志目录、开关开机自启、退出全停），且 Dock 中不显示多余图标，以便像 Windows 端一样无感常驻。
3. 作为 Mac 用户，我想双击或重复启动 `Nexus MCP.app` 时不会拉起重复实例，而是直接复用已有运行实例并唤起浏览器**面板**，以便避免端口冲突。
4. 作为在 Mac 上使用云端 AI 的开发者，我想 `bash` 与 `job_start` 在 `shell: "auto"` 下自动选用我的 POSIX Shell（`/bin/zsh` 或 `/bin/bash`，自动跳过非 POSIX 的 `fish`/`nu`），默认能找到 Homebrew 与常用用户开发工具，且不会出现 `C.UTF-8` locale 警告或乱码。
5. 作为 Mac 用户，我想在**面板**里只看到当前平台可用的 Shell 选项，并能点击按钮弹出原生 macOS 文件夹选择框设置**沙箱根**，以便不手敲长路径。
6. 作为 Mac 用户，我想把**沙箱根**设在 `/tmp/...`、`/var/...` 或默认大小写不敏感 APFS 卷的任意目录时，文件读写、搜索与写锁都能正确识别边界且严防嵌套符号链接越界。
7. 作为 Mac 用户，我想在超时强停、调用 `job_kill` 或退出**托盘宿主**时，子进程连同派生出的孙进程被完整**树杀**，且残留管道句柄不会卡死工具返回。
8. 作为 Mac 用户，我想在**面板**中一键开启**临时隧道**、**命名隧道**或 Tailscale Funnel（自动探测 Homebrew / `/Applications/Tailscale.app` 路径，缺失 `cloudflared` 时自动下载 `darwin-arm64` 并校验解压后二进制的 SHA-256），且开了系统代理时无需手动配 `HTTPS_PROXY` 也能正常下载依赖和连通外网。
9. 作为开发者，我想在本机或通过热部署脚本执行**热切换**更新 `nexus-server` / `nexus-executor` 时，通过新 inode 原子替换避免 Apple Silicon 内核签名缓存触发 `SIGKILL`，同时保持**隧道**不断并在健康检查失败时自动回滚。
10. 作为维护者，我想在不启用 `push`/`pull_request` 自动 CI 的前提下，手动触发一次 `workflow_dispatch` 就能在 macOS runner 上跑通 `npm run check`、编出 `darwin-arm64` 三件套、完成 ad-hoc 签名、跑通无头冒烟并把产物与独立校验和附挂到指定 Draft Release。

## Implementation Decisions

遵循 `docs/adr/0014-macos-support-and-zero-cost-distribution.md` 与 `GLOSSARY.md`：

### 1. 执行层跨平台（Rust）
- **Shell 与环境**：扩展 Shell 类型支持 `zsh` 与 `bash`（沿用类 bash 的**命令闸门**语法分支）；macOS 下命令执行使用 `-c`（避免 `/usr/libexec/path_helper` 重排用户 `PATH`），启动期自动将 `/opt/homebrew/bin`、`/usr/local/bin`、`~/.cargo/bin`、`~/.local/bin` 拼入保底 `PATH`，并短超时探测一次登录 Shell 环境补充（超时直接回退不丢保底 `PATH`）。macOS 严禁注入 `LC_ALL=C.UTF-8`，默认继承宿主 UTF-8，未设时兜底 `LANG=en_US.UTF-8`。
- **Unix 进程组树杀与卫生**：抽象跨平台进程组管理；Unix 侧在子进程启动前建立独立进程组（`process_group(0)` / `setsid`）并关闭多余继承 FD，终止时先向 `-pgid` 发 `SIGTERM`、宽限后升级 `SIGKILL` 并异步/非阻塞回收防僵尸，保留退出后管道排空宽限超时防止孙进程持写端 FD 卡死。
- **沙箱根与文件锁**：macOS 下对**沙箱根**与目标路径（未创建文件解析至最近存在祖先）双端 `canonicalize()` 消除 `/tmp`→`/private/tmp`、`/var`→`/private/var` 前缀失配，同时拒绝用户目录内越界软链；在大小写不敏感 APFS 上保证词法边界判断与每文件写锁键归一化一致。
- **`ripgrep` 探测**：复用既有 `macos-aarch64` 自动下载逻辑，在 `find_in_path` 中补充 `/opt/homebrew/bin` 与 `/usr/local/bin` 探测。

### 2. 协议层跨平台（TypeScript）
- **程序目录与数据目录分离**：拆分程序二进制目录 `appRoot`（用于定位同目录 `nexus-executor`）与默认数据目录 `dataDir`（Windows 保持等于 `appRoot`；macOS 打包态收口于 `~/Library/Application Support/nexus-mcp/`，开发态沿用仓库根以保持本地开发与既有测试兼容，且始终支持 `NEXUS_MCP_CONFIG` 覆盖），避免打包态往 `.app/Contents/MacOS/` 写入 `config.json`、`oauth-store.json`、`logs/` 或 `workspace/`。
- **Shell 解析与面板适配**：`shell: "auto"` 在 macOS 读 `$SHELL`，过滤 `fish`/`nu` 后回退 `/bin/zsh` → `/bin/bash`；`/api/settings` 动态下发当前平台可选 Shell 列表供**面板**渲染；`bash`/`job_start` 工具描述与状态文案去除 Windows 硬编码。
- **原生选目录与打开浏览器**：macOS 下 `/api/browse` 调用 `osascript` 的 `choose folder`（用户取消返回空串，保留可注入命令执行桩以便测试）；`src/index.ts` 启动弹浏览器调用 `/usr/bin/open`。
- **隧道与系统代理**：
  - `cloudflared`：探测 `/opt/homebrew/bin/cloudflared`、`/usr/local/bin/cloudflared` 与 `PATH`；缺失时下载 `cloudflared-darwin-arm64.tgz` 解压至 `~/Library/Application Support/nexus-mcp/bin/cloudflared`（去除 `~/.nexus-mcp/bin` 与 `.exe` 后缀）并设 `0o755`，SHA-256 校验对象为解压后的二进制文件；外部进程检测与停止改用 `pgrep -x` / `pkill -x`；清理 `src/status.ts` 中的 `cloudflared.exe` 提示文案。
  - `tailscale`：探测 `/Applications/Tailscale.app/Contents/MacOS/Tailscale`、`/opt/homebrew/bin/tailscale`、`/usr/local/bin/tailscale` 与 `PATH`。
  - 系统代理：macOS 启动时若未设置 `HTTPS_PROXY`/`HTTP_PROXY`，通过 `scutil --proxy` 只读解析系统 HTTP/HTTPS 代理并注入环境，供 Node `NODE_USE_ENV_PROXY=1` 与 `curl` 使用。
- **执行层关闭**：Unix 侧拉起 `nexus-executor` 时启用独立进程组（`detached: true`），超时关闭时按进程组发送 `SIGKILL`。

### 3. 托盘宿主跨平台与 `.app` 菜单栏（Rust）
- **托盘数据目录收口与热切换双目录拆分**：macOS 未设 `NEXUS_MCP_CONFIG` / `NEXUS_TRAY_WORKDIR` 时，**托盘宿主**将 `config.json`、`logs/`、`.tray-control.json` 与 `flock` 锁文件统一收口至 `data_dir`（`~/Library/Application Support/nexus-mcp/`），确保 `Nexus MCP.app/Contents/MacOS/` 运行期只读，而 `nexus-server`/`nexus-executor` 定位与**热切换**替换目标始终走 `bin_dir`（`exe_dir()`），避免单一 `runtime_dir` 导致热切换错位。
- **抽象 `TrayBackend`**：保留 Windows Win32 实现不变；macOS 侧基于 `tray-icon` + `muda` + 主线程 AppKit 事件循环实现菜单栏常驻、内存合成 RGBA 模板图标（适配明暗模式）与**状态灯**状态同步，菜单项完整对齐 Windows 全部 6 项（含「启停**隧道**」）；`.app/Contents/Info.plist` 设置 `LSUIElement = true` 隐藏 Dock 图标，并声明 `NSDesktopFolderUsageDescription` / `NSDocumentsFolderUsageDescription` / `NSDownloadsFolderUsageDescription` 避免 TCC 静默拒绝。
- **单实例、打开动作与开机自启**：macOS 单实例锁改用 `flock(2)`（对锁名中的 `\`/`/` 做安全文件名归一化后落于应用数据目录）；打开**面板**与日志目录改用 `/usr/bin/open`；开机自启统一读写 `~/Library/LaunchAgents/com.nexus-mcp.tray.plist` 并经 `launchctl bootstrap gui/$UID` / `bootout` 生效（不使用强依赖正式签名的 `SMAppService`）。
- **二进制命名与新 inode 原子热切换**：所有 `nexus-server` / `nexus-executor` / `nexus-mcp` 文件名按平台决定是否带 `.exe`；macOS **热切换**（`hotswap.rs` 与 `scripts/deploy-local.mjs` 的替换与回滚分支）严禁原地覆写已签名 Mach-O，必须先写同目录临时文件 → `chmod 0o755` → `rename` 原子替换以生成新 inode，同时保持**隧道**进程脱离父进程组存活。

### 4. 打包、零成本分发与手动构建 workflow
- **macOS Node SEA 与 `.app` 组装**：扩展打包脚本支持 `darwin-arm64`：编译 Rust **执行层**与**托盘宿主**，Node SEA 走 `codesign --remove-signature` → `postject --macho-segment-name NODE_SEA` → `codesign --sign -`（对三件套全部执行 ad-hoc 签名），生成/嵌入 `.icns` 图标（声明 `CFBundleIconFile`）组装 `Nexus MCP.app`（`Contents/MacOS/{nexus-mcp, nexus-server, nexus-executor}` + `Contents/Resources/nexus-mcp.icns` + `Info.plist`），经 `ditto -c -k --keepParent` 打出 `nexus-mcp-<ver>-darwin-arm64.zip` 与独立校验和 `SHA256SUMS-darwin-arm64.txt`（绝不覆盖 Windows 的 `SHA256SUMS.txt`）。
- **零成本安装脚本**：提供 `scripts/install-macos.sh`（`curl -fsSL ... | bash`），校验 `uname -m == arm64`，下载指定或最新 Release 的 `darwin-arm64.zip` 与 `SHA256SUMS-darwin-arm64.txt` 核验后安装至 `~/Applications/Nexus MCP.app`（升级时优先优雅停旧实例且不触碰 `~/Library/Application Support/nexus-mcp/`）。Release Notes 为浏览器手动下载用户附 `xattr -dr com.apple.quarantine` 放行说明。
- **手动触发 macOS 构建 workflow**：新增仅由 `workflow_dispatch` 触发的 `.github/workflows/build-macos.yml`（绝不配 `push` / `pull_request` 触发器）——前半段（03 票）先在 `macos-arm64` runner 上跑核心底座构建、执行层 `clippy`/单测与协议层核心单测（排除尚未适配的 `crates/tray` 与 `tests/deploy-local.test.ts`），后半段（06 票）升级为全量 `npm run check`、`.app` 打包、`package:smoke` 无头冒烟及上传产物与 `SHA256SUMS-darwin-arm64.txt` 到指定 Draft Release。
- **平台逻辑收敛**：跨平台路径、二进制后缀与平台分支优先收口至独立平台辅助模块（如 TS 侧平台路径/Shell helper、Rust 侧平台模块、打包脚本按平台拆分子模块），避免散落重复判断。

## Testing Decisions

坚持只测外部可观察行为，不绑定内部实现细节，复用仓库既有高层缝隙：

1. **MCP 客户端入口（复用既有 `tests/support/server.ts` 缝隙）**：
   - 拉起真实的 `dist/index.js` + `nexus-executor`，端到端验证跨平台 Shell 选择（含过滤 `fish`/`nu`、`-c` 执行、不注入 `LC_ALL=C.UTF-8`）、Unix 进程组**树杀**（替换 Windows `sleep.exe`/`PING.EXE`/`tasklist` 为跨平台测试辅助，Unix 用 `/bin/sleep` + `pgrep`）与管道排空、**沙箱根**双端 `canonicalize()`（`/tmp`→`/private/tmp` 与越界软链拒绝），以及 `rg` 探测。
   - 既有先例：`tests/bash.test.ts`、`tests/jobs.test.ts`、`tests/mcp.test.ts`、`tests/command-policy.test.ts`、`tests/read-write.test.ts`、`tests/glob-grep.test.ts`、`scripts/smoke.ts`。
2. **面板 HTTP API 与隧道控制缝隙（复用既有 `tests/panel.test.ts`、`tests/tunnel.test.ts`）**：
   - 验证 `/api/settings` 按平台返回可选 Shell 列表、`/api/browse`（通过可注入执行桩隔离真实 `osascript` / PowerShell 弹窗）、`cloudflared`/`tailscale` 跨平台探测与启停（沿用 `NEXUS_TUNNEL_EXTERNAL=off` 与桩隔离真隧道），以及 `scutil --proxy` 只读解析逻辑。
3. **打包产物无头冒烟与托盘子模块隔离缝隙（复用 `scripts/smoke-package.ts`、`tests/deploy-local.test.ts` 与 `cargo test`）**：
   - `npm run package:smoke` 在精简环境（macOS 注入隔离 `HOME`、`TMPDIR`、`PATH=/usr/bin:/bin`）拉起 `Nexus MCP.app/Contents/MacOS/nexus-mcp`（`NEXUS_TRAY_HEADLESS=1`），验证 Node SEA 启动、`$HOME/Library/Application Support/nexus-mcp/` 首次初始化（不污染 `.app` 包内部）、`/health`、MCP 工具调用与退出全停。
   - Rust 侧对 `flock` 单实例锁（含 `Local\` 锁名归一化）、`LaunchAgents` plist 读写（传入临时目录，绝不碰真实 `~/Library/LaunchAgents`）、Unix `lifecycle.rs` 进程存活检测，以及 `hotswap.rs` + `deploy-local.test.ts` 的新 inode 原子**热切换**（校验替换前后 inode 变更、**隧道**不断与回滚）做自动化验证；Windows 专属用例按平台条件化，确保双端 `npm run check` 全绿。

## Out of Scope

- 不购买 Apple Developer ID 证书，不做 `notarytool` 公证与 `stapler` 装订，也不维护 Homebrew Cask。
- 不提供 Intel Mac（`darwin-x64`）或 Universal Binary（`lipo`）官方预编译包。
- 不为 macOS 单独引入操作系统级内核沙箱（如 Seatbelt / `sandbox-exec`），沿用既有单目录**沙箱根**与**命令闸门**模型。
- 不为 macOS 单独制作 `.dmg` / `.pkg` 安装器或额外 CLI 管理子命令包装层（统一由 `Nexus MCP.app` + `scripts/install-macos.sh` + 浏览器**面板**承载）。
- 不启用任何 `push` / `pull_request` 触发的 GitHub Actions 自动 CI。

## Further Notes

- **真 Mac 人工验收清单（不可由无头 CI 替代）**：发版前需在真实 Apple Silicon Mac 上手工确认：① 菜单栏图标在浅色/深色模式下的模板渲染与**状态灯**切换；② `LSUIElement = true` 启动无 Dock 图标闪烁；③ 首次访问 `~/Desktop` / `~/Documents` / `~/Downloads` 时的 TCC 权限弹窗文案；④ `scripts/install-macos.sh` 安装后免 Gatekeeper 直接启动；⑤ macOS Tailscale Standalone 变体下 `tailscale funnel` 端口转发实测。
- **拆票建议顺序**：前半段（01、02、03）先把核心跨平台底座与最小 `workflow_dispatch` 的 `npm run check` 在 macOS runner 上跑绿，再进入后半段（04、05、06）完成托盘底座、AppKit 菜单栏、`.app` 打包与 `scripts/install-macos.sh`。
- **相关参考文档**：`docs/research/macos-support.md`、`docs/research/codex-opencode-cross-platform.md`、`docs/adr/0014-macos-support-and-zero-cost-distribution.md`。
