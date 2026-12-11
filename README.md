# nexus-mcp

给云端 AI（Gemini 网页版自定义 MCP、ChatGPT 连接器）用的本地 MCP 服务，将单个指定目录（**沙箱根**）以 9 个稳定工具暴露给云端模型：
`read` / `write` / `edit` / `bash` / `glob` / `grep` / `job_start` / `job_output` / `job_kill`。

支持 **Windows (x64)** 与 **macOS (Apple Silicon / `darwin-arm64`)**。服务仅监听 `127.0.0.1`，通过**托盘宿主**（Windows 系统托盘 / macOS 菜单栏）常驻，并在浏览器**面板**提供三种公网**隧道**渠道（单通道互斥）与多层公网安全防护。

---

## 快速上手（3 步连上云端 AI）

### 第 1 步：安装并启动

无需安装 Node.js 或 Rust，直接下载预编译包即可运行：

- **Windows (x64)**：前往 **[GitHub Releases](https://github.com/eggacheb/nexus-mcp/releases)** 下载最新版本：
  - **`nexus-mcp_<版本>_x64-setup.exe`**（推荐）—— 当前用户安装包（不弹 UAC），默认装到 `%LOCALAPPDATA%\Programs\nexus-mcp`，自带桌面与开始菜单快捷方式。
  - **`nexus-mcp-<版本>-win64.zip`** —— 绿色便携版，解压后双击 `nexus-mcp.exe` 即可。
  - 首次运行若被 SmartScreen 拦截，点 **「更多信息 → 仍要运行」**（发布页附 `SHA256SUMS.txt` 供校验）。
- **macOS (Apple Silicon / `darwin-arm64`)**：终端一键安装到 `~/Applications/Nexus MCP.app`（自动校验 SHA-256，免浏览器隔离弹窗）：
  ```sh
  curl -fsSL https://raw.githubusercontent.com/eggacheb/nexus-mcp/main/scripts/install-macos.sh | sh
  open "$HOME/Applications/Nexus MCP.app"
  ```
  - 数据目录固定收口于 `~/Library/Application Support/nexus-mcp/`。若从浏览器手动下载 `.zip`，首次打开前执行 `xattr -dr com.apple.quarantine "$HOME/Applications/Nexus MCP.app"`（Intel Mac 暂不提供预编译包，详见 `docs/adr/0014-macos-support-and-zero-cost-distribution.md`）。

启动后程序常驻系统托盘/菜单栏，并自动打开本地**面板**（`http://127.0.0.1:8788`）；首次启动会自动生成随机令牌与默认 `workspace/` 沙箱根。

> 文件工具（`read` / `write` / `edit` / `glob` / `grep`）开箱即用；Windows 上使用 `bash` 与 `job_*` 需安装 [Git for Windows](https://git-scm.com/download/win)（或 PowerShell 7 `pwsh`），macOS 直接复用系统 `/bin/zsh` 或 `/bin/bash`。

### 第 2 步：选择一种公网隧道渠道（单通道互斥）

打开面板 `http://127.0.0.1:8788`，在 **「隧道」** 卡选择其中一种渠道（同一时刻仅激活一种，切换时自动停掉旧渠道）：

| 渠道 | 适合场景 | 需自有域名 | 特点与详细教程 |
|---|---|---|---|
| **临时隧道** | 首次试用 / 1 分钟跑通 | 否 | 零账号、零配置，面板一键切换自动下载校验版 `cloudflared` 并生成 `https://*.trycloudflare.com`；**重启后会换域名** |
| **Tailscale Funnel** | 零域名费长期使用 | 否 | 安装并登录 Tailscale 后，面板一键开启即得永久固定 `https://<机名>.<tailnet>.ts.net` → **[查看配置教程](docs/guides/tailscale-funnel.md)** |
| **Cloudflare 命名隧道** | 自有域名最稳方案 | 是 | 绑定自有域名、永久固定地址、无流量上限，支持异常 10 秒自动拉回（隧道守护） → **[查看详细配置教程](docs/guides/cloudflare-named-tunnel.md)** |

### 第 3 步：填进 Gemini / ChatGPT 连接器

1. 在面板 **「连接信息」** 卡点击 **「复制地址+令牌」**（地址形如 `https://<公网域名>/mcp`）。
2. **Gemini 网页版自定义 MCP**：填入 MCP 地址，跳转至 OAuth **授权页**后粘贴本地令牌批准即可。
3. **ChatGPT 连接器等非 Google 云端连接器**：先在面板「快捷设置」将**入口门禁**（`ingressMode`）切为 `any`，再填入地址与 `Authorization: Bearer <令牌>`。

详细图文步骤、配对锁管理及本地 `stdio` 模式用法见 **[接入云端 AI 与本地客户端](docs/guides/client-setup.md)**。

---

## 详细教程索引

- **[Cloudflare 命名隧道配置教程](docs/guides/cloudflare-named-tunnel.md)** —— 从安装 `cloudflared`、创建隧道、DNS 路由、`config.yml` 模板到 `config.json` 与面板验证的完整步骤
- **[Tailscale Funnel 配置教程](docs/guides/tailscale-funnel.md)** —— 免买域名获取永久固定 HTTPS 地址
- **[接入云端 AI 与本地客户端](docs/guides/client-setup.md)** —— Gemini 网页版自定义 MCP、ChatGPT 连接器、配对锁窗口与本地 `stdio` 接入
- **[HTTP 上游 MCP 与外部聚合器指南](docs/guides/upstream-mcp.md)** —— 直连远程/本机 HTTP **上游 MCP**、`prefix`/`allow`/`deny` 与内存型**临时媒体链**配置，以及 `mcphub` / `mcpproxy-go` 快速部署
- **[配置参考与命令闸门](docs/guides/configuration.md)** —— 环境变量优先级、`config.json` 字段全表（含 `upstreams` / `upstreamMedia`）与命令白/黑名单规则
- **[常见排障手册](docs/guides/troubleshooting.md)** —— 状态灯语义、`1033` 报错、系统代理干扰、配对锁 404、上游 MCP 降级/鉴权与日志排查
- **[开发、本地构建与双端发布指南](docs/guides/development-and-release.md)** —— 环境准备、目录分层、本地检查与钩子、本机热切换、Windows 发布与 macOS（Codemagic）远端打包流程

---

## 核心能力一览

### 9 个稳定工具

执行层采用 Rust 实现并经双车道多路复用 IPC 与协议层通信（慢命令不阻塞并发 `read` / `job_kill`），同文件写锁防并发覆盖，所有路径严格限制在**沙箱根**内、越界直接报错：

| 工具 | 作用 |
|---|---|
| `read` | 读文本（带行号、分页与负 `offset` 尾读）、列目录直属子项、读取常见位图与 PDF（经一次性**临时媒体链** `/media/<token>` 下载，180 秒有效、单次拉取即焚） |
| `write` | 整文件覆盖写入，自动创建沙箱内缺失父目录，保留传入换行与 UTF-8 BOM |
| `edit` | 三级匹配降级精确替换（精确 → Unicode 排版归一化 → 行尾空白容错），保真 CRLF/LF 行尾，返回改动上下文 |
| `glob` | 并行遍历文件（`.gitignore` 感知、符号链接越界剪枝），按修改时间倒序返回 |
| `grep` | 基于 ripgrep 的正则/字面量搜索（缺失时自动下载固定校验版），支持 `content` / `files_with_matches` / `count` 模式 |
| `bash` | 执行 Shell 命令，默认 45 秒超时自动转入**后台任务**并返回 `job_id`，超大输出自动落盘可供分段回查 |
| `job_start` | 后台启动构建、测试或监听任务，纳入系统进程树/进程组托管 |
| `job_output` | 按字节偏移增量读取后台任务输出，支持 `wait_ms` / `wait_for_exit`，省略 `job_id` 返回任务概览 |
| `job_kill` | 原子**树杀**整棵进程树（含 detached 孙进程） |

### HTTP 上游 MCP 聚合

- **零额外连接器聚合**：在**协议层**支持挂载 0 到多个 HTTP **上游 MCP**（默认 `streamable-http`，兼容旧版 `sse`），与内置 9 工具统一经同一条 `/mcp` 端点对外提供服务；内置 9 工具始终保持原名且优先级最高。
- **隔离与容错**：每条上游独立维护三态熔断器与短超时部分成功拉取，单上游离线、超时或撞名绝不阻断内置工具或其他健康上游；支持 `<prefix>__<toolName>` 或 `prefix: ""` 命名、48 字符截断与 `allow`/`deny` 双向过滤。
- **上游图片临时媒体链**：活跃公网**隧道**下自动将**上游 MCP** 返回的合法光栅 `ImageContent` 转为一次性内存型**临时媒体链**（默认单张 20 MiB / 总预算 128 MiB），兼顾 Gemini 网页版兼容与内存可控。
- **面板热管理与外部聚合器**：支持在本地**面板**免重启增删改启停与增量热加载（不断**隧道**与活跃**会话**），`headers` 密钥只写不回显且日志全程脱敏；如需托管本地 `stdio` MCP 或大规模路由，可按 **[HTTP 上游 MCP 与外部聚合器指南](docs/guides/upstream-mcp.md)** 快速接入 `mcphub` 或 `mcpproxy-go`。

### 多层公网安全防护

- **入口门禁（`ingressMode`）**：默认 `google` 模式仅放行 Google 官方来源与本机回环，其余来源与未匹配路径一律返回极简 404 隐身拒绝；面板支持免重启切换至 `any`。
- **配对锁**：首个连接器完成 OAuth 授权后自动上锁，禁止公网继续注册新连接器；新增设备可在面板开启 5 分钟限时配对窗口，并支持「吊销全部授权」。
- **命令闸门**：`bash` 与 `job_start` 经「内置危险表 → 黑名单 → 白名单」三层校验，开箱拦截 `rm -rf`、`format`、`diskpart` 等破坏性命令（详见 [配置参考与命令闸门](docs/guides/configuration.md)）。
- **托盘与开机自启**：右键托盘/菜单栏可快速打开面板、启停隧道、打开日志目录、勾选静默开机自启（Windows 写入启动文件夹快捷方式，macOS 写入 `~/Library/LaunchAgents/com.nexus-mcp.tray.plist`）与「退出（同时停止服务与隧道）」。

---

## 升级与卸载

- **覆盖升级**：Windows 直接双击新版 `setup.exe` 安装即可；macOS 重新执行一键安装脚本 `install-macos.sh`。两种方式均保留现有 `config.json`、OAuth 凭证与 `workspace/`。
- **卸载**：Windows 走「设置 → 应用 → nexus-mcp」（保留配置与 `workspace/`）；macOS 在菜单栏取消「开机自启」并退出后删除 `~/Applications/Nexus MCP.app`（如需彻底清除配置与日志，再删 `~/Library/Application Support/nexus-mcp/`）。

---

## 开发与本地构建

打包机需要 Rust 与 Node 24；目标机器无需任何运行环境。完整环境配置、提交钩子、本机热切换与 Windows / macOS 双端发布步骤见 **[开发、本地构建与双端发布指南](docs/guides/development-and-release.md)**（动手前建议先读 `AGENTS.md` 与 `GLOSSARY.md`）。

```bash
npm run build         # cargo build --release（执行器 + 托盘宿主），再 tsc
npm run check         # build + typecheck + lint:rs + test:vitest + test:rs + smoke
npm run package       # 产 release/ 下的 Windows NSIS 安装包与绿色 zip
npm run package:smoke # 在最小环境下验证打包产物（stdio + HTTP）
npm run release -- 0.7.0 --publish     # 本地一键发布 Windows 产物（可附 --subtitle 与 --highlights-file）
node scripts/build-macos-codemagic.mjs # 通过 Codemagic 手动触发 macOS (darwin-arm64) 远端打包并拉回 release/
node scripts/deploy-local.mjs          # 本机一键热切换（保隧道不断，10 秒失败自动回滚）
```

克隆后执行 `git config core.hooksPath scripts/hooks` 启用本地提交钩子。

---

## 致谢

- **Nexus 项目**——本项目脱胎于上上游 [ysunyang4/Nexus](https://github.com/ysunyang4/Nexus) 与上游 [shixian64/Nexus](https://github.com/shixian64/Nexus)。OAuth 鉴权模块移植自其 `apps/bridge/src/oauth.ts`，因此本仓库以 **AGPL-3.0** 发布（见 `LICENSE` 与 `NOTICE`）；工具层按「少而清楚」重写。
- **[opencode](https://github.com/anomalyco/opencode)**（MIT）——`edit` 三级匹配、命令闸门通配匹配、`ripgrep` 发现与自动下载，以及 `read` 目录列举 / 缺文件 `Did you mean` 建议与大输出落盘等工具体验设计参考自它（详见 `NOTICE` 与 `docs/research/opencode-reusable-parts.md`）。
- **[codex](https://github.com/openai/codex)**（Apache-2.0）——输出有界缓冲、UTF-8 边界截断、内置危险命令规则与可执行名归一化，以及跨平台 Shell/路径边界与工具 `instructions` 精简规范参考自它（详见 `NOTICE` 与 `docs/research/codex-reusable-parts.md`）。
- **[Model Context Protocol TypeScript SDK](https://github.com/modelcontextprotocol/typescript-sdk)**（MIT）——协议层核心依赖。
- **[ripgrep](https://github.com/burntsushi/ripgrep)**（MIT / Unlicense）——`grep` 工具底层搜索引擎（缺失时按校验和自动下载官方发布包）。
- **[cloudflared](https://github.com/cloudflare/cloudflared)**（Apache-2.0）与 **[Tailscale](https://tailscale.com/)**（BSD-3-Clause）——提供临时隧道、命名隧道与 Tailscale Funnel 三层公网通道支撑。
- **[tauri-apps/binary-releases](https://github.com/tauri-apps/binary-releases)**——Windows NSIS 安装包打包脚本（`scripts/package.ts`）复用其固定版本与校验和的 `nsis-3.11.zip` 工具链。
