# nexus-mcp

给云端 AI（Gemini 自定义 MCP、ChatGPT 连接器）用的本地 MCP 服务，暴露 9 个稳定工具：
`read` / `write` / `edit` / `bash` / `glob` / `grep` / `job_start` / `job_output` / `job_kill`。

支持 **Windows (x64)** 与 **macOS (Apple Silicon / `darwin-arm64`)**，只监听 `127.0.0.1`，通过内置托盘宿主（Windows 系统托盘 / macOS 菜单栏）常驻，并在浏览器控制面板内提供三层公网接入渠道（单通道互斥）与公网入口安全防护。

## 快速上手（3 步连上云端 AI）

### Windows (x64)

前往 **[GitHub Releases](https://github.com/eggacheb/nexus-mcp/releases)** 下载最新版本，两个包任选其一（无需安装 Node.js 或 Rust）：

- **`nexus-mcp_<版本>_x64-setup.exe`**（推荐）—— Windows 安装包。双击按当前用户安装到 `%LOCALAPPDATA%\Programs\nexus-mcp`（不弹 UAC），自带桌面与开始菜单快捷方式，卸载走「设置 → 应用」。
- **`nexus-mcp-<版本>-win64.zip`** —— 绿色便携版。解压到任意目录直接双击 `nexus-mcp.exe` 即可。

> **首次运行提示**：当前安装包未购买商业代码签名证书，Windows Defender SmartScreen 首次可能会拦截，点「**更多信息 → 仍要运行**」即可放行。发布页同时附带 `SHA256SUMS.txt` 供核对校验和。

### macOS (Apple Silicon / `darwin-arm64`)

推荐通过终端一键安装到 `~/Applications/Nexus MCP.app`（无需安装 Node.js 或 Rust，免浏览器 `com.apple.quarantine` Gatekeeper 弹窗，自动校验 `SHA256SUMS-darwin-arm64.txt`）：

```sh
curl -fsSL https://raw.githubusercontent.com/eggacheb/nexus-mcp/main/scripts/install-macos.sh | sh
open "$HOME/Applications/Nexus MCP.app"
```

- **菜单栏常驻与数据目录**：启动后常驻顶部菜单栏（Dock 不显示多余图标），配置、凭证、日志与默认 `workspace/` 统一收口于 `~/Library/Application Support/nexus-mcp/`（保持 `.app` 内部只读）；在菜单栏勾选「开机自启」会写入 `~/Library/LaunchAgents/com.nexus-mcp.tray.plist` 并自动注册。
- **浏览器手动下载放行**：若从 Releases 页面直接用浏览器下载 `nexus-mcp-<版本>-darwin-arm64.zip`（免费 ad-hoc 签名），首次打开前执行一次清除隔离属性命令即可：
  ```sh
  xattr -dr com.apple.quarantine "$HOME/Applications/Nexus MCP.app"
  ```
- **Intel Mac**：按 `docs/adr/0014-macos-support-and-zero-cost-distribution.md` 不提供 `darwin-x64` 预编译包，可自行从源码构建。

### 第一步：安装并启动

- **Windows**：安装完成界面默认勾选「**现在启动 nexus-mcp**」（平时也可双击桌面图标 `nexus-mcp`），无黑框常驻右下角系统托盘，就绪后自动打开控制面板（`http://127.0.0.1:8788`）；首次启动在程序目录生成 `config.json` 与默认沙箱根目录 `workspace/`。
- **macOS**：安装完成后运行 `open "$HOME/Applications/Nexus MCP.app"` 或从启动台打开，程序仅驻留右上角菜单栏（不占 Dock），就绪后自动打开控制面板；首次启动在 `~/Library/Application Support/nexus-mcp/` 下生成 `config.json` 与默认沙箱根目录 `workspace/`。

### 第二步：选一种公网接入渠道（单通道互斥）

在面板「**隧道**」卡选择其中一种渠道（同一时刻仅激活一种，切换时自动停掉旧渠道）：

| 渠道 | 适合场景 | 是否需买域名 | 特点 |
|---|---|---|---|
| **临时隧道**（Cloudflare Quick Tunnel） | 首次试用 / 1 分钟跑通 | 否 | 零账号、零配置；点击切换后按需下载固定校验版 `cloudflared`（Windows 为 `cloudflared.exe`，macOS 优先复用 Homebrew 否则自动下载 `darwin-arm64` 版），几秒获得 `https://*.trycloudflare.com`；**重启进程后会换域名** |
| **Tailscale Funnel** | 零域名费长期使用 | 否 | 本机装好并登录 [Tailscale](https://tailscale.com/download) 后，面板一键开启即得永久固定 `https://<机名>.<tailnet>.ts.net`（无拦截页、无请求数硬上限）；账号首次使用按面板弹出的链接点一下启用即可 |
| **Cloudflare 命名隧道** | 自有域名最稳方案 | 是 | 兼容既有 `~/.cloudflared/config.yml`，无流量/请求上限，支持 10 秒异常自动拉回；老用户已有 `tunnel` 配置时默认保持此渠道，绝不被本机 Tailscale 覆盖 |

### 第三步：填进 Gemini / ChatGPT 连接器

1. 在面板「**连接信息**」卡点「**复制地址+令牌**」。
2. **Gemini 网页版自定义 MCP**：填入 `https://<公网地址>/mcp`，自动跳到 OAuth 授权页后输入面板上的令牌批准即可（首个连接器授权完成后自动开启**配对锁**；后续配对新设备可在面板开启 5 分钟限时配对窗口）。
3. **ChatGPT 连接器等支持自定义请求头的客户端**：填入相同地址，请求头带 `Authorization: Bearer <令牌>`（如非 Google 官方来源，需先在面板将「公网入口门禁」切至 `any`）。

> `read` / `write` / `edit` / `glob` / `grep` 开箱即用（`grep` 首次优先复用本机/Homebrew `rg`，缺失时自动下载固定校验版 ripgrep 到全局缓存）；`bash` 与 `job_*` 在 Windows 需要 [Git for Windows](https://git-scm.com/download/win)（或 PowerShell 7 `pwsh`），在 macOS 直接复用系统 `/bin/zsh` 或 `/bin/bash`。

## 9 个工具与并发能力

执行器采用**双车道多路复用 IPC**（慢 `bash` / 长等待不阻塞并发 `read`、`job_kill` 与健康检查）与**按文件写锁**（同文件并发 `write`/`edit` 串行不丢改动）；全部 9 个工具统一启用严格入参校验（`additionalProperties: false`），拼错参数名直接回显未知键名且不泄露字段值；所有路径工具均经词法与真实路径双道验根、拦截 Windows 盘符相对路径（如 `C:sub`），报错统一输出相对沙箱根路径（附多级缺失父目录定位与最多 3 条 `Did you mean` 建议），并在 MCP `initialize` 握手与关键工具描述中动态注入沙箱根、系统与 Shell 信息：

| 工具 | 能力亮点 |
|---|---|
| `read` | 读文本文件（带行号、`offset`/`limit`、负 `offset` 尾读）、常见位图与 PDF（PNG / JPEG / WebP / GIF / PDF，前 16 字节纯魔数识别、硬上限 40 MiB，通过跟随当前活跃公网隧道的一次性**临时媒体链** `/media/<token>` 下载，180 秒有效、单次拉取即焚；无公网隧道或 `stdio` 模式返回可读提示）或传目录自动分页列直属子项（目录优先带 `/` + 字母序，默认 200 项，标注包含隐藏与 gitignore 条目，过滤越界/悬空链接）；自动剥离单前导 UTF-8 BOM 并于首行标注 `UTF-8 BOM` / `CRLF`；支持同目录唯一形态静默恢复（Unicode NFC / NBSP / 窄空格 / 弯单引号）；其他二进制拦截 NUL 并附字节数与 `bash` 排查引导；越界 `offset` 自动回退末尾最多 100 行，单行超 `maxOutputBytes` 时按 2,000 字符与剩余字节双上限摘录 |
| `write` | 整文件覆盖写入，自动创建沙箱内缺失的父目录，区分「已新建 / 已覆盖」回执并汇报字节数与总行数；保留传入换行风格，覆写带 UTF-8 BOM 文件时自动保留单个 BOM |
| `edit` | 三级匹配降级（精确 → Unicode 排版归一化 → 行尾空白容错）、混合 CRLF/LF 行尾保真与 LF 大文件零拷贝匹配；单处替换成功返回改动后行号区间与前后 2 行上下文（降级匹配附原因标注）；UTF-8 BOM 读写闭环、NUL 二进制拦截；多处命中报行号与前 5 处匹配行预览，未命中给出 `miss_hint` 附近行提示（>1 MiB 大文件跳过扫描并提示改用 `grep`） |
| `glob` | 多线程并行遍历 + `.gitignore` 感知 + 符号链接越界剪枝，按修改时间倒序返回；支持 `limit`（1–1000，默认 100）与 `hidden`（默认 `true`，`.git` 始终排除）；自动清洗 `"null"` / `"undefined"` 等伪目录参数，顶层模式 0 匹配时引导改用 `**/...` |
| `grep` | 基于 ripgrep，支持 `output_mode`（`content` / `files_with_matches` / `count`）、`limit`（1–1000，默认 100）、`hidden`（默认 `true`）、`glob`、`ignore_case`、`literal: true` 与 `context`（0–10 行）；按文件分组输出并附匹配数/文件数汇总，含正则元字符 0 匹配时引导传 `literal: true`；超长行提供 2,000 字符居中窗口与同行多匹配计数，叠加 50 KB 整条边界字节上限 |
| `bash` | 默认 Git Bash（不硬编码 `MSYS_NO_PATHCONV`，跨盘符 `npm`/`npx`/`pnpm` 开箱即用；`pwsh` 透传原生退出码），统一注入 `NO_COLOR=1`、`PAGER=cat`、`TERM=dumb`、`GIT_TERMINAL_PROMPT=0`（不设 `CI`）；空输出明确标注 `（无输出）`；默认 **45 秒**超时自动转入后台任务并返回 `job_id` 与续读 `offset`（传 `kill_on_timeout: true` 可改为立即树杀）；超大输出头尾预览并自动落盘至沙箱外 `logs/outputs/`（10 MB 上限）附只读 `job_id` 供 `job_output` 分段回查，退出后 1 秒管道宽限防孙进程卡死 |
| `job_start` | 后台启动构建/测试/监听任务并立即返回 `job_id` 与 `pid`，进程树纳入 Windows Job Object / Unix 进程组托管，工具描述动态显示沙箱根、系统与 Shell |
| `job_output` | 传入 `job_id` 按字节偏移增量读取有界输出（单任务 10 MB 上限，省略 `wait_ms` 默认等待 `5000ms`，支持 `wait_for_exit`、多字节 UTF-8 跨页对齐、`elapsed` 耗时、剩余字节进度与 `（无输出）`/`（已读至输出末尾）` 区分，运行中 `wait_ms=0` 提示避免空轮询）；省略 `job_id` 返回运行中优先的任务概览，命令预览自动脱敏密钥与 URL 凭据 |
| `job_kill` | 经 `TerminateJobObject`（Windows）或 `killpg` 两阶段信号（macOS/Unix）原子终止整棵进程树（含 detached 孙进程），立刻返回回执，已结束任务幂等返回退出码与终止原因 |

## 公网安全与鉴权

`token` 非空时静态 Bearer 与 OAuth 2.1 并存，并默认开启多层公网防护（`token` 为空时仅限本机调试，切勿配合公网隧道使用）：

- **公网入口门禁（`ingressMode`）**：默认 `google` 模式仅放行 Google 官方 CIDR + 精确 UA 与本机回环，未匹配来源与未匹配路径一律返回极简 404 隐身拒绝；需要接入 ChatGPT 等非 Google 客户端时，可在面板免重启热切换为 `any`。
- **临时媒体链（`/media/<token>`）**：`read` 命中白名单位图/PDF 时签发 256-bit 一次性短时令牌（180 秒过期、容量上限 64 条、单次 `GET` 原子消费即焚，停服或吊销授权时同步清空）；`google` 模式下要求合规 `Google-Agent` UA，`any` 模式下凭令牌放行，非 `GET` 方法、失效令牌或文件越界/篡改均返回极简隐身 404，服务日志三路自动脱敏为 `/media/***`（详见 `docs/adr/0016-temporary-media-link.md`）。
- **配对锁（Pairing Lock）**：首次 0 连接器自动放行注册与授权，签发首个 OAuth 令牌后自动上锁（锁定态 `/oauth/register` 与 `/oauth/authorize` 隐身 404，已配对连接器刷新令牌不受影响）；后续配对新设备可在面板开启 5 分钟限时配对窗口或手动立即上锁，并支持「一键吊销全部授权」（`POST /api/oauth/revoke-all`）。
- **OAuth 2.1 与防爆破**：动态注册客户端与 refresh token 哈希落盘在 `config.json` 旁的 `oauth-store.json`；`/oauth/register` 按 IP 每分钟 10 次限速并保护已授权活跃连接器不被淘汰；`/mcp` 对令牌失败独立按 IP 滑动窗口限速，并强制校验 `Host` / `Origin` 与全局安全响应头（兼容 Gemini 无凭据 `DELETE /mcp` 清理真实会话）。
- **静态 Bearer**：能自定义请求头的客户端直接携带 `Authorization: Bearer <令牌>` 即可。

## 托盘快捷操作与开机自启

- **托盘状态灯**：绿灯（正常）、黄灯（启动/连接中或仅本机模式）、红灯（面板/服务异常）。
- **右键菜单**：打开控制面板、重启服务、启停隧道、打开日志目录、勾选「**开机自启**」、安全退出（优雅停服并连同受管隧道一并关闭）。
- **静默开机自启**：勾选「开机自启」会在 Windows 用户启动文件夹创建带 `--minimized` 的 `nexus-mcp.lnk`（在 macOS 写入 `~/Library/LaunchAgents/com.nexus-mcp.tray.plist`），开机静默驻留托盘/菜单栏不弹浏览器；平时手动启动则自动弹出控制面板。

## 升级与卸载

- **覆盖升级**：
  - **Windows**：直接双击新版 `nexus-mcp_<版本>_x64-setup.exe` 安装即可；安装器先经托盘控制端口优雅退出旧托盘（保隧道不断），不改动 `config.json`、`oauth-store.json`、`sessions-store.json` 与 `workspace/`。
  - **macOS**：重新运行一键安装脚本 `install-macos.sh` 即可原子替换 `~/Applications/Nexus MCP.app`，保留 `~/Library/Application Support/nexus-mcp/` 下的全部配置、凭证与工作区。
- **卸载**：
  - **Windows**：走「设置 → 应用 → nexus-mcp」，清理程序文件与快捷方式并保留配置与 `workspace/`。
  - **macOS**：在菜单栏先退出并取消勾选「开机自启」，删除 `~/Applications/Nexus MCP.app`（如需连同配置与日志一并清除，再删 `~/Library/Application Support/nexus-mcp/`）。

## 控制面板

面板独立监听 `8788`（`panelPort`，默认 `port + 1`），停服务时面板不掉线：

- **三盏状态灯**：执行器 / MCP 服务 / 隧道（命名隧道灯只读 `127.0.0.1:20241/ready` 本地信号，不靠公网往返，详见 `docs/tunnel.md`）。
- **服务控制**：停止 / 启动 / 重启 / 重载配置。
- **连接信息与安全卡**：自动跟随当前激活隧道渠道显示 MCP 地址、令牌与 OAuth 授权入口；支持免重启热切换 `ingressMode`、开关 5 分钟限时配对窗口与一键吊销全部授权。
- **隧道卡**：四态单通道切换（关闭 / 临时隧道 / Tailscale Funnel / 命名隧道）、一键启停与公网可达性探测。
- **根目录与快捷设置**：可视化选目录、改 `shell` / 超时 / `logLevel`（免重启热切换）/ 命令闸门，保存即写回 `config.json`；可用工具卡（9 个）与最近日志（支持四级着色与筛选）。
- **排障与可观测端点**：
  - `GET http://127.0.0.1:8787/health` / `GET http://127.0.0.1:8788/api/status`：返回运行指纹 `{ version, buildId, startedAt, pid }` 与最近热切换结果；
  - `GET http://127.0.0.1:8788/api/hotswap`：返回最近一次本机热切换脱敏结果（`logs/last-hotswap.json`）；
  - `GET http://127.0.0.1:8788/api/logs?level=&limit=&q=`：过滤最近 1000 行脱敏服务日志（默认末尾 200 行）。

## 配置

优先级：**环境变量 > 数据目录的 config.json > 内置默认**（Windows 为程序目录，macOS 打包态为 `~/Library/Application Support/nexus-mcp/`）。

| 环境变量 | 对应 config.json 字段 | 说明 |
|---|---|---|
| `NEXUS_MCP_CONFIG` | — | 指定配置文件位置，直接顶掉数据目录的 `config.json` |
| `NEXUS_MCP_TOKEN` | `token` | Bearer 令牌 |
| `NEXUS_MCP_ROOT` | `root` | 沙箱根目录，越界访问直接报错 |
| `NEXUS_MCP_PORT` | `port` | MCP 端口，`panelPort` 未配时取 `port + 1` |

只存在于 `config.json` 的常用字段：

| 字段 | 默认 | 说明 |
|---|---|---|
| `transport` | `http` | `stdio` 给本机客户端；打包版 `nexus-server --stdio`（Windows 为 `nexus-server.exe`）可无视配置强制 stdio |
| `shell` | `auto` | `bash` / `job_*` 用的 shell：Windows 支持 `auto`/`git-bash`/`pwsh`（`powershell` 5.1 启动即报错），macOS 支持 `auto`/`zsh`/`bash` |
| `ingressMode` | `google` | 公网入口门禁：`google`（仅放行 Google 官方来源与本机回环）或 `any`（放行所有来源），面板支持免重启热切换 |
| `commandPolicy` | 空 | 命令白/黑名单，见「命令闸门」 |
| `tunnelMode` | 自动推导 | 激活的公网渠道：`none` / `quick` / `tailscale` / `named`（省略时有 `tunnel` 段推导为 `named`，否则 `none`） |
| `tunnelUrl` | — | 命名隧道固定公网地址（切换其他渠道时不覆盖） |
| `tailscaleUrl` | — | Tailscale Funnel 固定公网地址（由面板开启时自动写入） |
| `tunnel` | — | Cloudflare 命名隧道管理段（路径 / 配置 / `autoStart` / `autoRestart` / `metricsPort`） |
| `logLevel` | `info` | 服务日志等级：`debug` / `info` / `warn` / `error`（面板支持免重启热切换，日志按日滚动且严守脱敏边界） |
| `maxOutputBytes` / `defaultTimeoutMs` | 64KB / 45s | 单工具输出上限 / `bash` 默认超时（超时默认自动转后台任务） |

字段全表与校验规则见 `src/config.ts`。

## 命令闸门

`bash` 与 `job_start` 里的每条命令在 spawn 前过闸门（`crates/executor/src/command_policy.rs`），两个工具共用同一套判定与话术。三层判定顺序固定，**任一子命令被拒则整条命令拒绝**：

1. **内置危险表**——无条件生效，开箱即拦 `rm -rf`、`format`、`diskpart`、`reg delete`、`cmd /c del /f` / `rd /s /q`、pwsh `Remove-Item -Force` 等。
2. **黑名单** `commandPolicy.deny`：通配模式，任一子命令命中即拒。
3. **白名单** `commandPolicy.allow`：通配模式，非空即启用；未命中按 `onUnmatched` 处理（默认 `deny`）。

```json
"commandPolicy": {
  "allow": ["git *", "npm run *", "cargo *"],
  "deny": ["git push --force*"],
  "onUnmatched": "deny"
}
```

闸门不绕沙箱：越出 `root` 的文件访问一律报错，不静默裁剪。

## 开发与本地分发

打包机需要 Rust 与 Node 24；目标机器什么都不用装。

```bash
npm run build         # cargo build --release（执行器 + 托盘宿主），再 tsc
npm run typecheck     # tsc 校验源码与测试类型（含未使用变量严格检查）
npm run lint:rs       # cargo clippy --all-targets -- -D warnings（零告警门禁）
npm run lint:rs:macos # macOS (aarch64-apple-darwin) 交叉 clippy 零告警门禁
npm run test          # vitest（--pool=vmThreads），跨组件验收一律走 MCP 客户端入口
npm run test:rs       # Rust 侧单测与集成测试（nexus-executor + nexus-tray）
npm run smoke         # 起服务、列出工具、调一次 read
npm run check         # build + typecheck + lint:rs + test:vitest + test:rs + smoke，全绿且工作区干净时写 .git/last-check-ok
npm run package:stage # 仅产 build/package/ 最小三件套（供本机热切换）
npm run package       # 产 release/ 下的 NSIS 安装包与绿色 zip
npm run package:smoke # 在最小环境下验证打包产物（stdio + HTTP）
npm run release -- 0.3.0 --publish   # 本地一键发布：同步版本号 → check（命中 .git/last-check-ok 自动跳过，--force-check 强跑）→ 打包 → package:smoke → SHA256SUMS → gh Release（省略 --publish 为 Draft）
node scripts/deploy-local.mjs        # 本机一键热切换（保隧道不断，10 秒失败自动回滚；加 --reuse-stage 跳过重复构建与冒烟）
```

克隆后执行一次 `git config core.hooksPath scripts/hooks` 启用本地钩子：`pre-commit` 拦构建产物与测试陷阱并跑 `typecheck` + `lint:rs`；`pre-push` 跑全量 `npm run check`（工作区干净且 `HEAD` 命中 `.git/last-check-ok` 时自动跳过）。

产物落在 `release/`（不进版本库），文件名版本号取自 `package.json`：

| 文件 | 说明 |
|---|---|
| `nexus-mcp_<版本>_x64-setup.exe` | Windows NSIS 安装包，含托盘三件套（`nexus-mcp.exe`、`nexus-server.exe`、`nexus-executor.exe`）与 `使用说明.txt` |
| `nexus-mcp-<版本>-win64.zip` | Windows 绿色便携版，相同四文件平铺（校验和见 `SHA256SUMS.txt`） |
| `nexus-mcp-<版本>-darwin-arm64.zip` | macOS Apple Silicon 预编译包（内含 ad-hoc 签名 `Nexus MCP.app`，校验和见 `SHA256SUMS-darwin-arm64.txt`） |

目录：`src/` TypeScript 协议层、`crates/executor/` Rust 执行层、`crates/tray/` Rust 托盘宿主、`scripts/` 打包/热切换/发布、`docs/adr/` 架构决策记录。动手前读 `AGENTS.md` 与 `GLOSSARY.md`。

## 致谢

- **Nexus 项目**——本项目脱胎于它：上上游 [ysunyang4/Nexus](https://github.com/ysunyang4/Nexus)、
  上游 [shixian64/Nexus](https://github.com/shixian64/Nexus)。OAuth 桥接层自其 `apps/bridge/src/oauth.ts`
  移植而来，因此本仓库整体以 **AGPL-3.0** 发布（见 `LICENSE` 与 `NOTICE`）；工具层按「少而清楚」重写。
- **[opencode](https://github.com/anomalyco/opencode)**（MIT）——`edit` 的三级匹配、命令闸门的通配匹配、
  ripgrep 的发现与调用组合从它移植；明细见 `NOTICE` 与 `docs/research/opencode-reusable-parts.md`。
- **[codex](https://github.com/openai/codex)**（Apache-2.0）——输出有界缓冲、UTF-8 边界截断、
  命令策略的危险规则与可执行名归一化来自它；明细见 `NOTICE` 与 `docs/research/codex-reusable-parts.md`。
