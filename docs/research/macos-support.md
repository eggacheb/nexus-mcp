# nexus-mcp 支持 macOS 运行调研笔记

> 调研日期：2026-11-29  
> 基线版本：`nexus-mcp` v0.2.1（TypeScript 协议层 + Rust 执行层 + Rust 托盘宿主）  
> 硬约束：禁用 GitHub Actions（全本地 CI/发布）；不改变 9 个工具的最小契约与沙箱安全边界。

---

## 1. 核心结论

1. **核心服务本身（执行层 + 协议层）跨平台改造量可控**：Rust 执行层的依赖隔离、`ripgrep` 自动下载（已内置 `macos-aarch64` / `x86_64`）与多数文件工具已具备跨平台基础；真正阻断 macOS 运行的是 **Shell 校验/启动（硬编码 `git-bash`/`pwsh` 与 `LC_ALL=C.UTF-8`）**、**隧道二进制查找/下载/进程管理（`.exe`/`tasklist`/`taskkill`）**、**面板目录选择（WinForms PowerShell）** 与 **Unix 进程组树杀**。
2. **最大分水岭不在代码，而在「应用形态、无 CI 构建与签名公证」**：
   - macOS Sequoia (15+) 已取消右键「打开」绕过 Gatekeeper（[Apple Developer News](https://developer.apple.com/news/?id=saqachfa)），Homebrew 5.0.0（2025-11-12）也弃用了 `--no-quarantine` 并将在 2026 年 9 月前从官方 Tap 移除未公证 Cask（[Homebrew 5.0.0](https://brew.sh/2025/11/12/homebrew-5.0.0/)、[Acceptable Casks](https://docs.brew.sh/Acceptable-Casks)）。
   - 如果对外分发带菜单栏的 `.app`，想让普通用户免于进「系统设置 -> 隐私与安全性」点「仍要打开」，**$99/年 Apple Developer ID + Hardened Runtime + `notarytool` 公证**几乎是必选项（[Apple Developer Program](https://developer.apple.com/programs/enroll/)、[Customizing the notarization workflow](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow)）。
   - 在禁用 GitHub Actions 的前提下，Windows 开发机难以可靠交叉编译依赖 `AppKit`/`Cocoa` 的菜单栏 `.app`（[Xcode SLA](https://www.apple.com/legal/sla/docs/xcode.pdf)、[Wails Cross-Compilation Discussion](https://github.com/wailsapp/wails/discussions/4267)）。
3. **强烈建议拆分为两到三个阶段**：先完成「核心跨平台化 + CLI/LaunchAgent 形态」（不依赖 `.app` 与公证，走 Homebrew Formula 或 `curl | sh` 不触发浏览器 `com.apple.quarantine` 弹窗，[Unit 42](https://unit42.paloaltonetworks.com/gatekeeper-bypass-macos/)），再视受众与 Mac 构建条件推进「菜单栏 `.app` 宿主 + Developer ID 公证」。

---

## 2. 代码库现状 ↔ macOS 改造对照矩阵

### 2.1 Rust 执行层 (`crates/executor/`)

| 文件与位置 | 当前 Windows 实现 | 耦合等级 | macOS 等价原语与改造要点 |
| :--- | :--- | :--- | :--- |
| `crates/executor/Cargo.toml:17-23` | `windows-sys` 已限定在 `[target.'cfg(windows)'.dependencies]` | **已跨平台** | macOS 不拉取 `windows-sys`；Unix 侧按需在 `cfg(unix)` 下加 `libc`（或 `CommandExt::process_group(0)`） |
| `crates/executor/src/win_job.rs:1-90`、`jobs.rs:99-139, 265-269, 302-306, 334-338`、`main.rs:18-19, 586-597, 1086-1097` | Windows Job Object (`KILL_ON_JOB_CLOSE`) + `TerminateJobObject` + `taskkill /T /F`；非 Windows 仅 `child.kill()` | **需适配** | 抽象 `ProcessGroup`：Unix 用 Rust 1.64+ `CommandExt::process_group(0)`（[Rust CommandExt](https://doc.rust-lang.org/std/os/unix/process/trait.CommandExt.html)），终止时 `killpg(pgid, SIGTERM)` 后升级 `SIGKILL` 并 `waitpid`（[tokio-process-tools](https://docs.rs/tokio-process-tools)）；保留 post-exit EOF 排空超时防止孙进程持写端 FD 卡死（[Stack Overflow](https://stackoverflow.com/questions/13182130/are-stdin-stderr-guaranteed-to-be-closed-after-process-terminates)、[codex #26984](https://github.com/openai/codex/issues/26984)） |
| `crates/executor/src/main.rs:190-391`、`command_policy.rs:116-157, 629-670` | `build_shell_command` 仅认 `"git-bash"` / `"pwsh"`；固定注入 `LANG=zh_CN.UTF-8` 与 `LC_ALL=C.UTF-8` | **硬阻塞** | 扩展 `ShellKind` 与 `build_shell_command` 支持 `/bin/zsh`（macOS 10.15+ 默认，[Apple Support](https://support.apple.com/guide/terminal/change-the-default-shell-trml113/mac)）和 `/bin/bash`（注意 macOS 自带为 3.2.57 GPLv2，[Moving to zsh](https://scriptingosx.com/2019/06/moving-to-zsh/)）；**严禁在 macOS 设 `LC_ALL=C.UTF-8`**（见第 4 节深坑），改用 `en_US.UTF-8` 或继承宿主 UTF-8 locale |
| `crates/executor/src/sandbox.rs:28-52, 73-82, 156-174`、`file_lock.rs:29-39` | 非 Windows 分支 `classify` 精确区分大小写比较；`file_lock.rs` 非 Windows 保留原大小写 | **需适配** | 对沙箱根与目标路径**双端执行 `fs::canonicalize()`**（未创建文件逐级解析最近存在祖先），消除 `/tmp -> /private/tmp`、`/var -> /private/var` 前缀失配（[macOS Forensics](https://tryhackme.com/room/macosforensicsbasics)）；兼顾默认大小写不敏感 APFS 下的路径规范化与锁键去重（[Apple File System Guide](https://developer.apple.com/library/archive/documentation/FileManagement/Conceptual/FileSystemProgrammingGuide/MacOSXDirectories/MacOSXDirectories.html)） |
| `crates/executor/src/ripgrep.rs:38-260` | 已内置 `macos-aarch64` / `x86_64` 的 `.tar.gz` 资产与 SHA-256（[ripgrep Releases](https://github.com/burntsushi/ripgrep/releases)），Unix 走 `curl` + `tar -xzf` + `0o755` | **已跨平台** | 建议在 `find_in_path()` 中补充 `/opt/homebrew/bin` 与 `/usr/local/bin` 探测，应对 GUI/LaunchAgent 精简 `PATH` |
| `output_store.rs`、`glob_search.rs`、`grep_search.rs`、`edit_match.rs`、`string.rs`、`suggest.rs` 等 | 纯跨平台 Rust | **已跨平台** | 无需平台改造 |

### 2.2 Rust 托盘宿主 (`crates/tray/`)

| 文件与位置 | 当前 Windows 实现 | 耦合等级 | macOS 等价原语与改造要点 |
| :--- | :--- | :--- | :--- |
| `crates/tray/Cargo.toml:16-26`、`build.rs:85-101` | `windows-sys` 限定 `cfg(windows)`；`build.rs` 仅 Windows 嵌入 `.ico` | **已跨平台**（图标需适配） | macOS 图标放 `.app/Contents/Resources/*.icns` 并在 `Info.plist` 声明 |
| `crates/tray/src/win_tray.rs:1-448`、`main.rs:309-445` | Win32 `Shell_NotifyIconW` + GDI 圆点图标 + `TrackPopupMenu`；主循环被 `#[cfg(windows)]` 包裹 | **硬阻塞** | 抽象 `TrayBackend`：macOS 用 `tray-icon` + `muda` + `tao`/`winit`，主线程跑 AppKit `NSApplication` 循环，在 `StartCause::Init` 后建图标（[tray-icon Docs](https://docs.rs/tray-icon)）；`Info.plist` 设 `LSUIElement = true` 防 Dock 闪烁（[Launch Services Keys](https://developer.apple.com/library/archive/documentation/General/Reference/InfoPlistKeyReference/Articles/LaunchServicesKeys.html)、[tauri #15005](https://github.com/tauri-apps/tauri/issues/15005)）；构建期设 `with_icon_as_template(true)` 适配明暗模式（[tauri #9332](https://github.com/tauri-apps/tauri/issues/9332)） |
| `crates/tray/src/single_instance.rs:1-49` | Win32 `CreateMutexW`；非 Windows 为空实现恒返回 `Acquired` | **硬阻塞** | Unix 改用 `flock(2)` 文件锁或 Unix Domain Socket（进程异常退出由内核自动释放，[vmlab CHANGELOG](https://github.com/edihasaj/vmlab/blob/main/CHANGELOG.md)） |
| `crates/tray/src/main.rs:57-94` | `cmd /c start` 与 `explorer.exe` | **需适配** | `#[cfg(target_os = "macos")]` 调用 `/usr/bin/open`（[open(1) man page](https://www.unix.com/man_page/osx/1/open/)） |
| `crates/tray/src/autostart.rs:1-118` | 写 `%APPDATA%\...\Startup\nexus-mcp.lnk` | **硬阻塞** | 轻量化/无签阶段写 `~/Library/LaunchAgents/com.nexus-mcp.tray.plist` 并调 `launchctl bootstrap gui/$UID` / `bootout`（[LaunchAgents Guide](https://inventivehq.com/knowledge-base/macos/how-to-manage-launchagents-launchdaemons-macos)）；正式 `.app`（macOS 13+）可用 `SMAppService.mainApp`（[SMAppService](https://developer.apple.com/documentation/servicemanagement/smappservice)） |
| `crates/tray/src/main.rs:112-117, 313`、`server_proc.rs:1-158` | 硬编码 `nexus-server.exe` 与 Windows Job Object | **硬阻塞** | 按 `cfg!(windows)` 拼接 `.exe`；Unix 侧 `ManagedServer` 改用进程组 + `killpg` |
| `crates/tray/src/hotswap.rs:165-178, 210-360, 549-593` | 硬编码 `nexus-executor.exe`；`fs::copy` 循环原地覆写；`DETACHED_PROCESS` 脱离 | **硬阻塞** | 去 `.exe` 硬编码；macOS **必须写临时文件 → `chmod 0o755` → `fs::rename` 原子换新 inode**，严禁原地覆写已签名 Mach-O（[Updating Mac Software](https://developer.apple.com/documentation/security/updating-mac-software)）；`/spawn-worker` 用 `setsid`/`setpgid` 脱离 |

### 2.3 TypeScript 协议层 (`src/`)

| 文件与位置 | 当前 Windows 实现 | 耦合等级 | macOS 等价原语与改造要点 |
| :--- | :--- | :--- | :--- |
| `src/config.ts:9, 199-204, 272-302` | `ShellKind` 仅认 `auto`/`git-bash`/`pwsh`/`powershell`；`validateShell` 开发态找不到 `bash.exe` 直接抛错 | **硬阻塞** | 按 `process.platform` 分流：`darwin` 下 `auto` 探测 `$SHELL`/`/bin/zsh`/`/bin/bash`，新增 `zsh`/`bash`；评估配置与日志目录归属（`~/Library/Application Support/nexus-mcp` vs `~/.config/nexus-mcp`） |
| `src/executor.ts:10-13, 227-252, 424-439` | `resolveShell` 默认返回 `git-bash`；`close()` 在非 Windows 仅 `child.kill()` | **硬阻塞** | 扩展 `resolveShell` 对齐 Rust 执行层；Unix `spawn` 设 `detached: true`，超时用 `process.kill(-pid, "SIGKILL")` 树杀 |
| `src/tunnel.ts:62-75, 104-107, 266-269`、`quickTunnel.ts:11-15, 36-113`、`tailscale.ts:25-59` | 写死 `Program Files` 路径、`tasklist`/`taskkill`、Windows `cloudflared-windows-amd64.exe` 下载 URL 与 `tailscale.exe` | **硬阻塞** | `tunnel.ts` 查 `/opt/homebrew/bin` & `/usr/local/bin`，改 `pgrep -x`/`pkill -x`；`quickTunnel.ts` 下载 `cloudflared-darwin-{arm64,amd64}.tgz`（[cloudflared Releases](https://github.com/cloudflare/cloudflared/releases)）解压并 `chmod 0o755`；`tailscale.ts` 探测 `/Applications/Tailscale.app/Contents/MacOS/Tailscale` 及 Homebrew `tailscale`（[Tailscale macOS Variants](https://tailscale.com/docs/concepts/macos-variants)） |
| `src/panel.ts:155-213, 402-414`、`panelPage.ts:205-212`、`status.ts:294`、`tools.ts:105-106` | `pickFolder` 调 PowerShell WinForms；shell 下拉框与提示文案写死 `git-bash`/`pwsh`/`cloudflared.exe` | **硬阻塞** | `darwin` 下 `pickFolder` 调 `osascript -e 'POSIX path of (choose folder ...)'`；`/api/settings` 动态返回当前平台可用 shell 列表 |
| `src/index.ts:18-25` | 非 `win32` 直接 `return` 不打开浏览器 | **需适配** | `darwin` 分支调用 `spawn("open", [url], { detached: true, stdio: "ignore" }).unref()`；如需继承 macOS 系统代理，补充解析 `scutil --proxy`（[scutil man page](https://www.unix.com/man_page/osx/8/scutil/)） |

### 2.4 打包、部署、发布与测试 (`scripts/` & `tests/`)

| 文件与位置 | 当前 Windows 实现 | 耦合等级 | macOS 改造要点 |
| :--- | :--- | :--- | :--- |
| `scripts/package.ts`、`installer/nexus-mcp.nsi` | 非 `win32` 直接 `fail`；硬编码 `.exe`/NSIS；`postject` 未做 Mach-O 签名处理 | **硬阻塞** | Node 22/24 走 `codesign --remove-signature` → `postject --macho-segment-name NODE_SEA` → `codesign --sign -`（[Node v22 SEA Docs](https://nodejs.org/download/release/v22.11.0/docs/api/single-executable-applications.html)）；升级 Node 25.5+/26 可用 `--build-sea` 免 `postject`（[Node 25.5.0](https://nodejs.org/en/blog/release/v25.5.0)）；用 `.app` + `ditto` `.zip` 或 `hdiutil` `.dmg` 替代 NSIS（[Packaging Mac software](https://developer.apple.com/documentation/xcode/packaging-mac-software-for-distribution)） |
| `scripts/deploy-local.mjs`、`release.mjs`、`smoke-package.ts` | 硬编码 `.exe`、`%LOCALAPPDATA%`、`taskkill`、`copyFileSync`、`C:\Windows\System32` | **硬阻塞** | 按 `process.platform` 去除 `.exe`、切换默认目录与最小测试环境；macOS 热部署用 `renameSync` 原子替换防签名缓存失效 |
| `tests/jobs.test.ts`、`bash.test.ts`、`deploy-local.test.ts` | 依赖 `sleep.exe`/`PING.EXE`/`tasklist`、`pwsh`、`X:\...` 路径与 `.exe` 后缀 | **硬阻塞** | 抽象跨平台测试辅助（Unix 用 `/bin/sleep` + `pgrep -f`），`pwsh` 按平台条件跳过并补 `zsh`/`bash` 用例 |
| `scripts/hooks/pre-commit`、`pre-push`、`record-check-ok.mjs`、`smoke.ts` | 标准 POSIX sh / 纯 Node | **已跨平台** | 直接可用（`smoke.ts` 随 `config.ts` 解锁） |

---

## 3. 打包、签名公证与无 GitHub Actions 分发对比

### 3.1 Node SEA 与架构策略
- **Node 22/24 LTS vs Node 25.5+/26**：`--build-sea` 自 Node.js 25.5.0（2026-01-26）才引入（[Node.js 25.5.0 Release](https://nodejs.org/en/blog/release/v25.5.0)），Node 24.13.1 LTS 不包含（[Node.js 24.13.1 Release](https://nodejs.org/en/blog/release/v24.13.1)）。继续使用 Node 22/24 时，macOS 必须先 `codesign --remove-signature`、注入 `NODE_SEA_BLOB`、再 `codesign --sign -`（或正式证书）；Apple Silicon (`arm64`) 缺少签名会被内核直接 `SIGKILL`（[macOS Big Sur Release Notes](https://developer.apple.com/documentation/macos-release-notes/macos-big-sur-11_0_1-universal-apps-release-notes)）。
- **`arm64` vs `x64` / Universal Binary**：Node.js 官方 SEA 文档明确仅在 `macOS arm64` 运行 CI 测试，`x64` 在测试中被跳过（[Node.js SEA Docs](https://nodejs.org/api/single-executable-applications.html)）；`lipo` 合并 Universal Binary 与 `NODE_SEA` 注入的官方兼容性**未确认**。建议优先发布 `darwin-arm64` 单架构包。
- **替代协议层运行时**：除继续用 Node SEA 外，macOS 侧也可评估「依赖系统/Homebrew Node + 极小 JS Bundle」（规避 Mach-O 注入与数十 MB 体积，但 `.app` 需主动探测 `/opt/homebrew/bin/node`，[Homebrew FAQ](https://docs.brew.sh/FAQ)），或 `bun build --compile`（[Bun Codesign Guide](https://bun.com/guides/runtime/codesign-macos-executable)）/ `deno compile`（[Deno Compile Docs](https://docs.deno.com/examples/deno_compile/)）。

### 3.2 分发形态与 Gatekeeper 体验对比

| 分发路线 | 是否需要 $99/年 Developer ID | 2026 年 Gatekeeper 体验 | 适用场景 |
| :--- | :--- | :--- | :--- |
| **Homebrew Formula / `curl \| sh`（纯 CLI + LaunchAgent）** | 不强制（`arm64` 仅需 ad-hoc `codesign --sign -`） | CLI 下载不打浏览器 `com.apple.quarantine`，不弹 GUI 拦截窗（[Unit 42](https://unit42.paloaltonetworks.com/gatekeeper-bypass-macos/)、[Formula Cookbook](https://docs.brew.sh/Formula-Cookbook)） | 开发者/技术用户、早期快速落地 |
| **浏览器下载未公证 `.app`/`.dmg`（仅 ad-hoc 签名）** | 否 | macOS Sequoia 15+ 取消右键「打开」，用户必须进「系统设置 -> 隐私与安全性」点「仍要打开」或手敲 `xattr -dr com.apple.quarantine`（[Apple Support](https://support.apple.com/en-us/102445)） | 自用或小范围技术内测 |
| **正式签名公证 `.app`（`.dmg` / `.zip` / Homebrew Cask）** | **是**（$99/年 + Hardened Runtime + `notarytool` + `stapler`） | 零拦截直接打开，可进 Homebrew Cask（[Customizing notarization](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow)、[Homebrew 5.0.0](https://brew.sh/2025/11/12/homebrew-5.0.0/)） | 面向普通 Mac 用户的正式桌面发行 |

---

## 4. 必须避开的 8 个 macOS 工程深坑

1. **`LC_ALL=C.UTF-8` 在 macOS 不存在**：强行注入会导致 CLI 报错或退回 ASCII，macOS 必须改用 `en_US.UTF-8` 或继承宿主 UTF-8 locale（[Stack Overflow](https://stackoverflow.com/questions/78578705/unable-to-export-lc-all-c-utf-8-on-macos)、[codex #9354](https://github.com/openai/codex/issues/9354)、[codex #18574](https://github.com/openai/codex/issues/18574)）。
2. **热切换原地覆写已签名 Mach-O 会 `SIGKILL`**：macOS 内核按 inode 缓存代码签名，覆写原文件不刷新缓存；必须写入临时文件后 `rename` 产生新 inode（[Updating Mac Software](https://developer.apple.com/documentation/security/updating-mac-software)）。
3. **macOS 无内核级跨 `setsid` 进程树边界**：无 Linux `PR_SET_PDEATHSIG`/cgroup，`kqueue` 的 `EVFILT_PROC` 不支持 `NOTE_TRACK`（[kqueue(2)](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/kqueue.2.html)、[proc-janitor](https://github.com/jhlee0409/proc-janitor)、[wait-for-process-group-darwin](https://jmmv.dev/2019/11/wait-for-process-group-darwin.html)）；需以 `process_group(0)` + `killpg` 为主，并用管道 EOF 排空超时兜底（必要时辅以 `libproc` 枚举，[libproc-rs](https://github.com/andrewdavidmackenzie/libproc-rs/blob/master/doc/MacosVersions.md)）。
4. **`/tmp`、`/var`、`/etc` 指向 `/private/*` 与 APFS 大小写**：沙箱校验必须对根与目标双端 `canonicalize()`，否则 `starts_with` 必然误判越界。
5. **`.app` / `LaunchAgent` 缺失开发工具 `PATH` 与系统代理**：默认 `PATH` 仅 `/usr/bin:/bin:/usr/sbin:/sbin`（不含 `/opt/homebrew/bin`、`~/.nvm`、`~/.cargo/bin`），需启动期探测常见路径或一次性运行 `$SHELL -ilc 'env'` 缓存（[KiroCrew cli.md](https://github.com/kirodotdev/KiroCrew/blob/main/docs/system-specs/modules/cli.md)、[path_helper(8)](https://www.unix.com/man_page/osx/8/path_helper/)）；系统代理存放在 `scutil --proxy` 而非 `HTTPS_PROXY`。
6. **`cloudflared` macOS Release 的 SHA-256 校验对象**：Release 说明中的哈希对应解压后的内部二进制，而非 `.tgz` 压缩包本身（[cloudflared #1648](https://github.com/cloudflare/cloudflared/issues/1648)）。
7. **Tailscale Funnel 文档差异**：虽然总览表将 Standalone/App Store 变体的 Funnel 标为 `no`，但官方 CLI 文档明确澄清二者支持端口转发（仅禁止文件静态服务），适用于暴露本地 MCP 端口，但仍需实机验证（[Tailscale Funnel Docs](https://tailscale.com/docs/reference/tailscale-cli/funnel)）。
8. **`.app` 在 `/Applications` 内自举更新会触发 TCC App Management 拦截**：建议把可热切换的运行件放在用户可写目录（如 `~/Library/Application Support/nexus-mcp/`）或以原子替换流程配合权限设计；且纯二进制裸跑调用 `UNUserNotificationCenter` 会直接崩溃（[Stack Overflow](https://stackoverflow.com/questions/70808394/using-the-new-unusernotification-api-in-a-standalone-objective-c-program)）。

---

## 5. 待确认与未覆盖项

- **`lipo` Universal Binary 与 Node SEA 兼容性**：未检索到 `nodejs.org` 或 `postject` 关于向 Fat Mach-O 注入 `NODE_SEA_BLOB` 的正式支持文档，建议默认按 `arm64` 单架构打包。
- **Hardened Runtime 下 Node SEA 的 V8 JIT entitlements**：开启 `codesign --options runtime` 后是否必须附加 `com.apple.security.cs.allow-jit` 等 entitlement 需在真实 macOS 机器上验证。
- **`tailscale funnel` 在 macOS Standalone 变体上的端口转发实测**：需在真实 Mac 上复测确认。
