# Codex 与 OpenCode 跨平台实现深度调研

> 调研日期：2026-11-29  
> 调研对象：**OpenAI Codex**（[`openai/codex`](https://github.com/openai/codex)，截至 2026-11 `rust-v0.172.0`）与 **OpenCode**（[`anomalyco/opencode`](https://github.com/anomalyco/opencode)，截至 2026-11 `v2.x` `dev`）  
> 目标：拆解两者在 macOS / Windows / Linux 上的核心跨平台工程实现，为 `nexus-mcp`（TypeScript 协议层 + Rust 执行层 + Rust 托盘宿主，且禁用 GitHub Actions）的 macOS 适配提供直接参照与避坑清单。

---

## 1. 全景横向对比

| 维度 | OpenAI Codex (`openai/codex`, `rust-v0.172.0`) | OpenCode (`anomalyco/opencode`, `v2.x`) |
| :--- | :--- | :--- |
| **核心技术栈与打包** | Rust Cargo workspace（`codex-rs/`，60+ crate）+ 极薄 npm 包装器（`codex-cli/bin/codex.js`）；通过 npm `optionalDependencies` 按 6 平台拆包解包至 `vendor/<targetTriple>/`（[openai/codex](https://github.com/openai/codex)、[Issue #41145](https://github.com/openai/codex/issues/41145)） | TypeScript + Bun 1.4.4 `Bun.build(..., compile)` 产出 12 个目标单文件二进制 + Node `26.4.0` 变体（`opencode2-node`）；V2 桌面端从 Tauri v2 迁移至 Electron 42.3.3（[publish.yml](https://github.com/anomalyco/opencode/blob/dev/.github/workflows/publish.yml)、[Issue #37977](https://github.com/anomalyco/opencode/issues/37977)） |
| **端间通信与常驻形态** | 桌面端已合并入 `ChatGPT.app` / MSIX `OpenAI.Codex`（[codex-app.rb](https://github.com/Homebrew/homebrew-cask/blob/master/Casks/c/codex-app.rb)）；桌面端、IDE 扩展与 SDK 统一经 **`codex app-server`** 走双向 JSON-RPC 2.0（`stdio://` JSONL、`unix://`、`ws://`）（[Codex App Server Docs](https://learn.chatgpt.com/docs/app-server)） | 本地 C/S 架构（`opencode serve` 暴露 HTTP REST + SSE，[serve.ts](https://github.com/anomalyco/opencode/blob/dev/packages/opencode/src/cli/cmd/serve.ts)）；macOS/Linux 默认脱离终端后台常驻（`--standalone` 可禁用，[Issue #62699](https://github.com/anomalyco/opencode/issues/62699)）；Electron 主进程释放 `resources/opencode-cli(.exe)` 到 `userData/cli/` 拉起服务（[Issue #56016](https://github.com/anomalyco/opencode/issues/56016)） |
| **Shell 选择与参数** | Unix 读 `$SHELL`，默认 `-lc`（可 `allow_login_shell = false` 切 `-c`）；Windows 优先 `pwsh.exe` 回退 `powershell.exe`（`-NoProfile -Command`），`cmd.exe` 兜底（[Issue #58004](https://github.com/openai/codex/issues/58004)、[Issue #18937](https://github.com/openai/codex/issues/18937)） | Unix 读 `$SHELL` 并过滤非 POSIX 的 `fish`/`nu` 回退 `bash`/`sh`；Windows 按 `OPENCODE_GIT_BASH_PATH` → `Bun.which("git")` 推算 Git Bash → `COMSPEC` 探测，PowerShell 显式传 `-NoLogo -NoProfile -NonInteractive -Command`（[Issue #20573](https://github.com/anomalyco/opencode/issues/20573)、[Issue #5662](https://github.com/anomalyco/opencode/issues/5662)） |
| **PATH 与编码/Locale** | `cmd.env_clear()` 后按 `shell_environment_policy` 白名单重注；`unified_exec` 曾硬编码 `C.UTF-8` 触发 macOS `setlocale` 警告后按平台修复（[spawn.rs](https://github.com/openai/codex/blob/main/codex-rs/core/src/spawn.rs)、[Issue #9354](https://github.com/openai/codex/issues/9354)） | Electron 端调 `zsh -il -c 'env -0'`（5s 超时）修复 `.app` 丢失 `PATH`（[Issue #62732](https://github.com/anomalyco/opencode/issues/62732)）；Windows 用 `execSync("chcp.com")` 探测代码页（[Issue #31775](https://github.com/anomalyco/opencode/issues/31775)） |
| **进程树树杀与排空** | Unix `pre_exec` 调 `setsid()` + `killpg`（2s 升 `SIGKILL`），Linux 加 `PR_SET_PDEATHSIG`，macOS 闭多余 FD，全局 `ChildReaper` 线程非阻塞 `WNOHANG` 回收；Windows `CreateProcess` 原子绑定 `JOB_LIST` + `HANDLE_LIST`；退出后 2s `IO_DRAIN_TIMEOUT_MS` 排空（[spawn.rs](https://github.com/openai/codex/blob/main/codex-rs/core/src/spawn.rs)、[child_reaper.rs](https://github.com/openai/codex/blob/main/codex-rs/utils/pty/src/child_reaper.rs)、[proc_thread_attr.rs](https://github.com/openai/codex/blob/main/codex-rs/windows-sandbox-rs/src/proc_thread_attr.rs)） | Unix `detached: true` + `process.kill(-pid)`（约 5s 升 `SIGKILL`）；Windows `detached: false` + `windowsHide: true` + `taskkill /PID <pid> /T /F`（[Issue #36424](https://github.com/anomalyco/opencode/issues/36424)）；统一 `Truncate.output()` 超过 50KB/2000 行落盘临时文件（[DeepWiki: Tool System](https://deepwiki.com/onel/anomalyco-opencode/3.3-tool-system)） |
| **沙箱与路径边界** | OS 原生强制隔离：macOS `/usr/bin/sandbox-exec`（Seatbelt）、Linux `bwrap` + seccomp、Windows 推荐 **MXC** 回退 `elevated`/`unelevated`；macOS 仅解析 `/tmp`->`/private/tmp` 顶层别名并拒绝嵌套软链；Windows 用 `dunce` 剥离 `\\?\`（[Sandbox Docs](https://learn.chatgpt.com/docs/sandboxing)、[Windows Sandbox Docs](https://learn.chatgpt.com/docs/windows/windows-sandbox)、[Issue #13845](https://github.com/openai/codex/issues/13845)） | 无 OS 级内核沙箱；`web-tree-sitter` 解析 bash AST 校验权限，`assertExternalDirectory()` 检查越界后弹窗向用户请求授权（[DeepWiki: Tool System](https://deepwiki.com/onel/anomalyco-opencode/3.3-tool-system)） |
| **外部工具 (`rg`) 与配置目录** | 构建期用 DotSlash 清单预下载 `rg`（16.0.0）放入 `codex-path/rg[.exe]`（[scripts/codex_package/README.md](https://github.com/openai/codex/blob/main/scripts/codex_package/README.md)）；三平台统一目录 `CODEX_HOME`（默认 `~/.codex`）（[Config Advanced](https://learn.chatgpt.com/docs/config-file/config-advanced)） | 运行时按 `PATH` → 缓存 → 自动从 GitHub Releases 下载 `rg`（15.1.0）（[Issue #24489](https://github.com/anomalyco/opencode/issues/24489)）；CLI 遵循 `xdg-basedir`（`~/.config/opencode` 等），Desktop 另用 Electron `userData`（[Issue #6669](https://github.com/anomalyco/opencode/issues/6669)、[Issue #56016](https://github.com/anomalyco/opencode/issues/56016)） |
| **桌面/托盘与签名分发** | npm `optionalDependencies` 直接带平台包；桌面端合并至 ChatGPT App | 无系统 `Tray` 图标，macOS 靠 Dock/Menu Bar 保活（[Issue #42349](https://github.com/anomalyco/opencode/issues/42349)）；`electron-updater` 增量更新；macOS CLI 用 `--options runtime` + `entitlements.plist` 签名，Desktop 走 `notarytool` 公证；Windows 用 Azure Trusted Signing（[publish.yml](https://github.com/anomalyco/opencode/blob/dev/.github/workflows/publish.yml)） |

---

## 2. 关键跨平台机理拆解

### 2.1 架构与分发：为什么两边都没有走单一脚本？
- **Codex 的“Rust 单核 + 平台原生 npm 拆包”**：业务全部收敛在 Rust `codex-rs/` 里，npm 主包 `@openai/codex` 只是 100 行级的薄壳，靠 `optionalDependencies` 绑定 6 个平台包（如 `@openai/codex-darwin-arm64`），安装时包管理器自动只下载当前 OS/Arch 对应的包，避免 `postinstall` 网络下载失败（[Issue #13555](https://github.com/openai/codex/issues/13555)、[Issue #52683](https://github.com/openai/codex/issues/52683)）。桌面端与 IDE 通过 `codex app-server` 的 stdio JSONL 或 Unix Socket（`/private/tmp/codex-daemon-<uid>`）解耦 UI 与核心（[daemon_directory.rs](https://github.com/openai/codex/blob/main/codex-rs/uds/src/daemon_directory.rs)）。
- **OpenCode 的“TypeScript 编译为单二进制 + 独立后端常驻”**：CLI/Server 统一用 Bun 1.4.4 `compile` 打包成 12 个目标单文件（同时保留 Node 26.4 `opencode2-node` 变体）（[publish.yml](https://github.com/anomalyco/opencode/blob/dev/.github/workflows/publish.yml)）。在 macOS/Linux 上默认启动即脱离终端成为后台常驻服务，让 TUI、Web 和 Desktop 共享同一进程；Electron 桌面端则把 CLI 作为 `resources/opencode-cli` 打包，首次启动释放到 `userData/cli/<version>-<arch>/` 再拉起（[Issue #56016](https://github.com/anomalyco/opencode/issues/56016)、[Issue #55772](https://github.com/anomalyco/opencode/issues/55772)）。

### 2.2 Shell、PATH 与 Locale：macOS 上最容易翻车的 3 个细节
1. **macOS `.app` / `launchd` 丢失用户 `PATH`**：OpenCode V2 Electron 主进程在 `shell-env.ts` 里执行 `zsh -il -c 'env -0'` 抓完整环境，但设了 **5 秒超时且超时后直接返回 `null` 不回退 `-l`**，导致 `.zshrc` 加载慢的用户整次会话停留在 `/usr/bin:/bin:/usr/sbin:/sbin`（[Issue #62732](https://github.com/anomalyco/opencode/issues/62732)）。
2. **macOS 登录 Shell 的 `/usr/libexec/path_helper` 重排**：Codex 默认用 `zsh -lc` / `bash -lc` 执行命令，但 `/etc/zprofile` 里的 `path_helper` 会把系统默认路径重新插到自定义 `PATH`（Homebrew/Nix）前面，破坏工具优先级（[Issue #4210](https://github.com/openai/codex/issues/4210)）。
3. **macOS 没有 `C.UTF-8` Locale**：Codex `unified_exec` 曾硬编码 `LC_ALL=C.UTF-8`，导致 macOS 子进程启动即打印 `setlocale` 警告并退回 ASCII，后被迫按平台切换为合法 UTF-8 locale（[Issue #9354](https://github.com/openai/codex/issues/9354)、[Issue #18574](https://github.com/openai/codex/issues/18574)）。

### 2.3 进程树树杀、FD 泄漏与管道排空
- **Codex（Rust 侧最完备的跨平台范式）**：
  - **Unix**：`pre_exec` 调用 `setsid()` 建立独立会话与进程组；终止时 `SIGTERM` → 2 秒宽限 → `killpg(pgid, SIGKILL)`；**macOS 专属**在 `pre_exec` 中遍历关闭 `STDERR_FILENO + 1..rlim_cur` 的所有继承 FD 防止泄漏（[spawn.rs](https://github.com/openai/codex/blob/main/codex-rs/core/src/spawn.rs)、[Issue #37971](https://github.com/openai/codex/issues/37971)）；全局单例后台线程 `ChildReaper` 用 `waitpid(..., WNOHANG)` 异步批量回收被丢弃的子进程防僵尸（[child_reaper.rs](https://github.com/openai/codex/blob/main/codex-rs/utils/pty/src/child_reaper.rs)）。
  - **Windows**：用 `PROC_THREAD_ATTRIBUTE_JOB_LIST` 在 `CreateProcess` 时**原子入组**（防启动瞬间逃逸），并用 `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` 严格白名单化继承句柄（[proc_thread_attr.rs](https://github.com/openai/codex/blob/main/codex-rs/windows-sandbox-rs/src/proc_thread_attr.rs)）。
  - **管道排空**：`stdin` 显式设 `Stdio::null()` 防挂起；直接子进程退出后用 2 秒 `IO_DRAIN_TIMEOUT_MS` 排空，防止未退出的孙进程持有写端 FD 永久卡死返回（[Issue #57413](https://github.com/openai/codex/issues/57413)）。
- **OpenCode（Node/Bun 侧轻量范式）**：Unix `detached: true` + `process.kill(-pid)`（5s 升级 `SIGKILL`），Windows `taskkill /PID <pid> /T /F`（[Issue #36424](https://github.com/anomalyco/opencode/issues/36424)）。

### 2.4 路径边界与符号链接防御
- Codex 在 macOS 上专门区分了**系统顶层别名**与**用户嵌套软链**：只允许把 `/tmp` -> `/private/tmp`、`/var` -> `/private/var` 这类系统顶层别名规范化，同时**拒绝用户目录内的嵌套符号链接**，防止攻击者用软链绕过沙箱写边界（[daemon_directory.rs](https://github.com/openai/codex/blob/main/codex-rs/uds/src/daemon_directory.rs)）。
- Windows 上 Codex 全面使用 `dunce::canonicalize` / `dunce::simplified` 剥离 `\\?\` 前缀，避免破坏下游工具（[Issue #13845](https://github.com/openai/codex/issues/13845)）。

### 2.5 macOS 签名公证与真实踩坑（来自 OpenCode 2026 生产环境）
- **Hardened Runtime 导致 CLI 无法访问局域网（`Errno 65 EHOSTUNREACH`）**：OpenCode v2.2.6 对 macOS CLI 开启了 `codesign --options runtime` 但未配置 `com.apple.security.network.client` entitlement，叠加 CLI 默认脱离终端挂载到 `launchd` 后失去 Terminal 的本地网络隐私授权，导致访问局域网服务直接报 `No route to host`（[Issue #62699](https://github.com/anomalyco/opencode/issues/62699)）。
- **TCC 目录权限描述缺失**：OpenCode Electron 桌面端因 `Info.plist` 漏写 `NSDocumentsFolderUsageDescription` / `NSDesktopFolderUsageDescription` / `NSDownloadsFolderUsageDescription`，在受保护目录打开工作区时被 TCC 静默报 `EPERM`（[Issue #56479](https://github.com/anomalyco/opencode/issues/56479)）。
- **Windows `%APPDATA%` 释放可执行文件被企业策略拦截**：OpenCode V2 Desktop 把 `opencode-cli.exe` 释放到 `%APPDATA%` 执行，在开启 AppLocker 的企业机器上直接被拦截（[Issue #56016](https://github.com/anomalyco/opencode/issues/56016)）。

---

## 3. 对 `nexus-mcp` 的直接借鉴 vs 避坑清单

### 可以直接照抄的好设计
1. **进程树与 FD 卫生（抄 Codex `spawn.rs` + `child_reaper.rs`）**：`nexus-mcp` 的 `crates/executor/` 本身就是 Rust，极适合直接采用 Codex 的三件套——Unix `pre_exec` 设独立进程组（`process_group(0)` / `setsid`）+ `killpg` 两阶段升级、macOS 关闭多余继承 FD、配合 `nexus-mcp` 现有的 1s 管道排空宽限期与后台非阻塞回收。
2. **macOS 系统别名 vs 嵌套软链（抄 Codex `seatbelt.rs` 思路）**：`crates/executor/src/sandbox.rs` 适配 macOS 时，对 `/tmp` -> `/private/tmp`、`/var` -> `/private/var` 做双端 `canonicalize`，同时保持对沙箱内越界软链的严格拒绝。
3. **非 POSIX Shell 过滤（抄 OpenCode `Shell.acceptable()`）**：macOS `auto` 探测 `$SHELL` 时，如果用户默认 Shell 是 `fish` 或 `nu`，自动过滤并回退到 `/bin/zsh` 或 `/bin/bash`，避免模型生成的 POSIX bash 命令语法全错。
4. **配置目录统一优先于过度拆分（参考 Codex `~/.codex`）**：`nexus-mcp` 强调单目录便携与零心智负担，CLI/核心态保持统一配置目录（或环境变量 `NEXUS_MCP_CONFIG` 覆盖），避免像 OpenCode 那样出现 `xdgConfig`、`~/.config` 与 `userData` 三处口径不一致（[Issue #22020](https://github.com/anomalyco/opencode/issues/22020)）。
5. **`ripgrep` 自动下载机制**：`nexus-mcp/crates/executor/src/ripgrep.rs` 已经比 OpenCode V2 做得更好（纯原生 `curl` + `tar`，未踩 OpenCode Windows `Expand-Archive` 失败的坑，[Issue #24291](https://github.com/anomalyco/opencode/issues/24291)），只需在 macOS 上补齐 `/opt/homebrew/bin` 与 `/usr/local/bin` 的查找路径。

### 必须绕开的真实生产深坑
1. **绝不向 macOS 注入 `LC_ALL=C.UTF-8`**（Codex `#9354` 已踩过），改用 `en_US.UTF-8` 或继承宿主 UTF-8。
2. **探测 macOS GUI `PATH` 必须有回退链**（OpenCode `#62732` 已踩过）：不能只依赖 `zsh -il` 5 秒探测失败就返回空；先直接拼接 `/opt/homebrew/bin`、`/usr/local/bin`、`~/.cargo/bin` 保底，再异步/带回退探测登录 Shell（`-l` 优先于 `-il`）。
3. **macOS 若开启 Hardened Runtime 签名，务必配置完整网络与 TCC 声明**（OpenCode `#62699`、`#56479` 已踩过）：给 `.app` 补齐 `com.apple.security.network.client` 及 `NSDesktop/Documents/DownloadsFolderUsageDescription`，防止访问本地/局域网端口或用户目录时静默 `EHOSTUNREACH` / `EPERM`。
4. **macOS 热切换严禁原地覆写 Mach-O**：必须写临时文件后 `rename` 换出新 inode，避免触发内核代码签名缓存 `SIGKILL`。
