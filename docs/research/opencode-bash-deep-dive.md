# OpenCode `shell`（Bash）实现深度调研

> 调研日期：2026-11-29。严格只读分析本机参考仓 `cankaoproject/opencode`，逐项对照 `nexus-mcp` 的 `bash` / `job_*` 实现，定位 Windows 跨盘符 `npm` 报错根因以及 `opencode` 用起来顺手的关键设计。

## 1. 工具定义与动态描述

- 注册位置：`cankaoproject/opencode/packages/core/src/tool/plugin/shell.ts:28-562`，工具名为 `shell`。
- 参数（`shell.ts:29-30, 58-79`）：`command`（必填）、`workdir`（可选，显式引导模型传目录而非在命令里 `cd`）、`timeout`（前景默认 120s，Code Mode 600s；前景传 `0` 回退默认值；`background: true` 默认不超时）、`background`（一键后台启动）。
- **动态工具描述（`shell.ts:44-56, 552-560`）**：按当前会话实际解析出的 OS 与 shell 动态改写描述（如 `"Commands run on Windows using pwsh."`），模型不用猜当前是 PowerShell 还是 Bash。
- 结构化返回（`shell.ts:81-102, 117-134`、`packages/core/src/shell/result.ts:23-64`）：合并 stdout+stderr，含 `exitCode`、`wallTimeSeconds`、`outputPath`（截断或后台时）、`shellID` / `pid`（后台时）。

## 2. Windows Shell 选择与跨盘符 `npm` 根因（核心发现）

- **Shell 优先级（`packages/core/src/shell/select.ts:96-109, 175-188`）**：
  1. 显式配置 → `process.env.SHELL`（兼容模式过滤 `fish` / `nu`，`select.ts:13-23`）
  2. Windows 回退链：**`pwsh` → `powershell` → `gitbash` → `COMSPEC / cmd.exe`**
  3. 识别 Windows Store App Execution Alias（先查 `isAppExecutionAlias()` 再 `statSync`，避免 `EACCES`，`select.ts:89-90`）。
- **启动参数（`select.ts:165-172`）**：
  - `pwsh` / `powershell`：`["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", command]`
  - `bash` / `sh`：`["-c", command]`（非登录模式）
  - `zsh`：`["+o", "nomatch", "-c", command]`
- **为什么 `opencode` 从不踩 `D:\c\Users\...\npm-cli.js` 跨盘符坑？**
  1. **全仓从未设置 `MSYS_NO_PATHCONV=1` 或 `MSYS2_ARG_CONV_EXCL`**。
  2. `nexus-mcp` 在 `crates/executor/src/main.rs:188` 硬编码了 `MSYS_NO_PATHCONV=1`。正是这个环境变量禁用了 MSYS2 自动把 `/c/Users/.../npm-cli.js` 转成 `C:\Users\...\npm-cli.js` 的行为，导致工作目录在 `D:` 盘时原生 `node.exe` 把 `/c/...` 解析成了 `D:\c\...`。
  3. 同时 `opencode` 在 Windows 默认走 `pwsh`（直接调 `npm.ps1`/`npm.cmd`，不经过 MSYS2），且工具入参路径经 `FSUtil.windowsPath()`（`packages/util/src/fs-util.ts:252-259`）自动把 `/c/...`、`/d:/...`、`/cygdrive/c/...` 转为 Windows 盘符路径。

## 3. 命令解析与安全策略

- **手写零依赖扫描器（非 `tree-sitter-bash`）**：`packages/core/src/shell/scan.ts`（2,585 行）+ `packages/core/src/shell/parse.ts:162-256`，分别支持 POSIX/Bash/Zsh 与 PowerShell；有输入预算（64 KB、嵌套深度 32，`scan.ts:94-95`）；遇到 10 类无法静态拆解的语法（`OpaqueReason`，`scan.ts:3-13`）默认 fail-closed 报错。
- **复合命令全拆解**：递归拆解 `&&`/`||`/`;`/`|`、`(...)`/`{...}`、`$(...)`/反引号、控制流、函数体与未引号 heredoc，连同无命令重定向（`> file`）全部纳入权限校验（`parse.ts:181-189`、`test/shell-scan/bash-safety.test.ts:4-119`）。
- **权限评估（`packages/core/src/shell/permissions.ts:7-36`、`permission.ts:102-238`）**：
  - 按 `ARITY` 表生成前缀通配授权模式（如 `git status *`、`npm run *`、`rm *`，`parse.ts:21-160`）。
  - 规则采用 last-match-wins，但配置 `deny` 永远优先于已保存的 `always` 放行。
  - **为什么 `rm -rf "$TMPDIR"` 不被拦**：`opencode` 没有硬编码危险命令黑名单，默认 Agent 策略是 `{ action: "*", resource: "*", effect: "allow" }`（仅读 `*.env` 触发 `ask`，`packages/schema/src/agent.ts:46-51`），用户按需在配置里加 `deny`/`ask`。
  - 外部目录检查只针对 `CWD` 命令集（`cd`/`chdir`/`pushd`/`popd`/`Set-Location` 等，`parse.ts:12`），动态目标（如 `cd "$TMPDIR"`）回落普通 `shell` 权限。

## 4. 进程执行、落盘截断、超时与 Windows 管道防卡死

- **双后端（`packages/core/src/shell.ts`）**：本地优先走常驻 `opencode-pty` 守护进程（服务重启后可 `recover`/`reattach`，`shell.ts:459-551`）；降级走 `CrossSpawnSpawner`（`packages/util/src/cross-spawn-spawner.ts`）。
- **全量落盘 + 尾部截断（`shell.ts:298, 826-884`）**：
  - 输出实时写入 `<global.data>/shell/<project.id>/<shellID>.out`（保留 7 天，每小时清理）。
  - 返回模型时默认保留尾部 50 KiB / 2,000 行，并附 `[showing lines X-Y of TOTAL; full output saved to <path>]` 与 `outputPath`，模型可以直接 `read`/`grep` 中间被截掉的行，不用重跑命令。
- **前景超时自动转后台（不杀进程）（`tool/plugin/shell.ts:472-530`）**：前景命令超过 120s 不直接杀掉，而是转成后台任务返回 `shellID` + `outputPath`，避免长构建白跑。
- **Windows 孙进程继承管道防卡死（`cross-spawn-spawner.ts:438-465`）**：子进程 `exit` 后如果 1 秒内 stdout/stderr 还没 EOF（常见于 MSBuild/守护进程继承管道句柄），主动停止读取并排空管道，避免工具调用永久挂起。

## 5. 与 `nexus-mcp` 对照及最值得吸收的 5 项

| 维度 | `opencode` | `nexus-mcp` | 结论 |
| --- | --- | --- | --- |
| Windows `MSYS_NO_PATHCONV` | 不设（默认 `pwsh`，Git Bash 保留 MSYS2 路径转换） | 硬编码 `MSYS_NO_PATHCONV=1`（`main.rs:188`） | **直接借鉴**：去掉硬编码 `MSYS_NO_PATHCONV=1` 即可根治跨盘符 `npm` 报错 |
| 工具描述感知 Shell | 动态注入 OS + Shell 名称 | 静态描述 | **直接借鉴**：动态注入当前 `git-bash`/`pwsh` |
| 超时行为 | 自动转后台，返回 `shellID` | 超时直接杀进程 | **高价值借鉴**：`bash` 超时可选转入 `JobRegistry` 返回 `job_id` |
| 大输出截断 | 写盘 `.out`（7 天）+ 返回 `outputPath` | 内存头尾缓冲，中间永久丢弃 | **高价值借鉴**：保留头尾预览同时落盘完整日志返回路径 |
| Windows 退出后管道卡死 | `exit` 后 1s 宽限强制放行 | `reader.join()` 无限等 EOF（`main.rs:287`） | **直接借鉴**：给 `run_bash` 的 `reader.join()` 加 1s 宽限 |
| 进程树强杀 | `taskkill /T /F` 或 pty 守护 | 原生 Windows Job Object（0.21 ms） | **`nexus-mcp` 胜出，保留** |
| 无头终端降噪 | `TERM=xterm-256color` | `NO_COLOR=1` + UTF-8 强制 | **`nexus-mcp` 胜出，保留** |
