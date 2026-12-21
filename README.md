# nexus-mcp

给云端 AI（Gemini 网页版自定义 MCP、ChatGPT 连接器）用的 **100% 纯 Rust 多节点沙箱 MCP 服务与 Tauri 2 跨平台桌面工作台**，将本机或远端已配对**工作节点**的指定目录（**沙箱根**）以 11 个稳定工具暴露给云端模型：
`read` / `write` / `edit` / `bash` / `glob` / `grep` / `job_start` / `job_output` / `job_kill` / `target_bind` / `file_transfer`。

提供两种产品形态，全面覆盖 **Windows (x64)**、**macOS (Apple Silicon / `darwin-arm64`)** 与 **Linux (`x64` 无头)**：
1. **统一桌面端（`nexus-mcp`，Tauri 2 + React 19）**：内置**面板**、**托盘宿主**与置顶**审批小窗**，支持**双模运行**——可在「本地一体化模式（自带本地**主控**）」与「远程纯客户端模式（零本地服务端，直连远端**无头服务端**）」间热切换。
2. **独立无头组合（`nexus-server` + `nexus-node`）**：面向服务器、NAS 或后台守护部署的纯 Rust **无头服务端**与**工作节点**，零图形界面与浏览器依赖。

---

## 快速上手（3 步连上云端 AI）

### 第 1 步：下载并启动

目标机器无需安装 Rust 或 Node.js，前往 **[GitHub Releases](https://github.com/eggacheb/nexus-mcp/releases)** 下载对应平台的预编译包（发布页均附 `SHA256SUMS*.txt` 供校验）：

| 平台 | 桌面端产物（含面板与双模运行） | 无头精简包（`nexus-server` + `nexus-node` + `nexus-executor`） |
|---|---|---|
| **Windows (x64)** | `nexus-mcp_<版本>_x64-setup.exe`（推荐，当前用户安装不弹 UAC） / `nexus-mcp-<版本>-win64.zip` | `nexus-mcp-headless-<版本>-win64.zip` |
| **macOS (Apple Silicon)** | `nexus-mcp-<版本>-darwin-arm64.zip`（或终端执行 `install-macos.sh` 安装到 `~/Applications/Nexus MCP.app`） | `nexus-mcp-headless-<版本>-darwin-arm64.zip` |
| **Linux (x64)** | — | `nexus-mcp-headless-<版本>-linux-x64.tar.gz` |

- **Windows 首次运行**：若被 SmartScreen 拦截，点 **「更多信息 → 仍要运行」**。
- **macOS 首次运行**：推荐终端一键安装（自动校验 SHA-256，免浏览器隔离弹窗）：
  ```sh
  curl -fsSL https://raw.githubusercontent.com/eggacheb/nexus-mcp/main/scripts/install-macos.sh | sh
  open "$HOME/Applications/Nexus MCP.app"
  ```
  若从浏览器手动下载 `.zip`，首次打开前执行 `xattr -dr com.apple.quarantine "$HOME/Applications/Nexus MCP.app"`（详见 `docs/adr/0014-macos-support-and-zero-cost-distribution.md`）。

启动桌面端后，程序常驻系统托盘 / macOS 菜单栏并展示内置**面板**（v2 起彻底去网页化，不再提供浏览器访问的网页界面）；首次启动会自动生成随机 **MCP 令牌**与默认 `workspace/` **沙箱根**。

> 文件工具（`read` / `write` / `edit` / `glob` / `grep`）开箱即用；Windows 上使用 `bash` 与 `job_*` 需安装 [Git for Windows](https://git-scm.com/download/win)（或 PowerShell 7 `pwsh`），macOS / Linux 直接复用系统 `/bin/zsh` 或 `/bin/bash`。

### 第 2 步：选择一种公网隧道渠道（单通道互斥）

在桌面端**面板**的 **「隧道」** 页面选择其中一种公网接入渠道（同一时刻仅激活一种，切换时自动停掉旧渠道）：

| 渠道 | 适合场景 | 需自有域名 | 特点与详细教程 |
|---|---|---|---|
| **临时隧道** | 首次试用 / 1 分钟跑通 | 否 | 零账号、零配置，一键自动下载校验版 `cloudflared` 并生成 `https://*.trycloudflare.com`；**重启后会换域名** |
| **Tailscale Funnel** | 零域名费长期使用 | 否 | 安装并登录 Tailscale 后一键开启即得永久固定 `https://<机名>.<tailnet>.ts.net` → **[查看配置教程](docs/guides/tailscale-funnel.md)** |
| **Cloudflare 命名隧道** | 自有域名最稳方案 | 是 | 绑定自有域名、永久固定地址、无流量上限，支持异常递增退避自动拉回（**隧道守护**） → **[查看详细配置教程](docs/guides/cloudflare-named-tunnel.md)** |

### 第 3 步：填进 Gemini / ChatGPT 连接器

1. 在桌面端**面板**复制公网 MCP 地址（形如 `https://<公网域名>/mcp`）与 **MCP 令牌**。
2. **Gemini 网页版自定义 MCP**：填入 MCP 地址，跳转至 OAuth **授权页**后粘贴 **MCP 令牌**批准即可。
3. **ChatGPT 连接器等非 Google 云端连接器**：先在桌面端**面板**将**入口门禁**（`ingressMode`）切为 `any`，再填入地址与 `Authorization: Bearer <MCP 令牌>`。

详细步骤、**配对锁**管理、远程纯客户端模式与本地 `stdio` 模式用法见 **[接入云端 AI 与本地客户端](docs/guides/client-setup.md)**。

---

## 详细教程索引

- **[Cloudflare 命名隧道配置教程](docs/guides/cloudflare-named-tunnel.md)** —— 安装 `cloudflared`、创建隧道、DNS 路由、`config.yml` 模板与桌面端**面板**验证
- **[Tailscale Funnel 配置教程](docs/guides/tailscale-funnel.md)** —— 免买域名获取永久固定 HTTPS 地址
- **[接入云端 AI 与本地客户端](docs/guides/client-setup.md)** —— Gemini 网页版自定义 MCP、ChatGPT 连接器、**配对锁**、**双模运行**远程接入与本地 `stdio` 模式
- **[HTTP 上游 MCP 与外部聚合器指南](docs/guides/upstream-mcp.md)** —— 直连远程/本机 Streamable HTTP **上游 MCP**、`prefix`/`allow`/`deny` 与双池**临时媒体链**配置，以及 `mcphub` / `mcpproxy-go` 快速部署
- **[配置参考与命令闸门](docs/guides/configuration.md)** —— 环境变量优先级、`config.json` 全表（含 `remoteAdminToken`、`lanDiscovery`、`upstreams`、`upstreamMedia`）与**命令闸门**规则
- **[常见排障手册](docs/guides/troubleshooting.md)** —— **状态灯**语义、`1033` 报错、系统代理干扰、隐身 404、**远程管理令牌**拦截、上游熔断与**服务日志**排查
- **[开发、本地构建与三平台发布指南](docs/guides/development-and-release.md)** —— 纯 Rust + Tauri 2 环境准备、隔离试跑、本地门禁、本机**热切换**、Windows / Linux / macOS（Codemagic）打包与发布

---

## 核心能力一览

### 11 个稳定内置工具

**主控**与**执行层**均以纯 Rust 实现（支持进程内 0ms 直调与独立 `nexus-executor`），所有路径严格限制在**沙箱根**与已授权目录内、越界直接报错：

| 工具 | 作用 |
|---|---|
| `read` | 读文本（带行号、分页与负 `offset` 尾读）、列目录直属子项、读取常见位图与 PDF（经一次性**临时媒体链** `/media/<token>` 下载，180 秒有效、单次拉取即焚） |
| `write` | 整文件覆盖写入，自动创建沙箱内缺失父目录，保留传入换行与 UTF-8 BOM |
| `edit` | 三级匹配降级精确替换（精确 → Unicode 排版归一化 → 行尾空白容错），保真 CRLF/LF 行尾 |
| `glob` | 并行遍历文件（`.gitignore` 感知、符号链接越界剪枝），按修改时间倒序返回 |
| `grep` | 基于 ripgrep 的正则/字面量搜索（缺失时自动下载固定校验版），支持 `content` / `files_with_matches` / `count` 模式 |
| `bash` | 执行 Shell 命令，默认 120 秒超时自动转入**后台任务**并返回 `job_id`，超大输出自动落盘可供分段回查 |
| `job_start` | 后台启动构建、测试或监听任务，纳入系统进程树/进程组托管 |
| `job_output` | 按字节偏移增量读取后台任务输出，支持 `wait_ms` / `wait_for_exit`，省略 `job_id` 返回任务概览 |
| `job_kill` | 原子**树杀**整棵进程树（含 detached 孙进程） |
| `target_bind` | 绑定、查看或切换当前**会话**的**工作目标**（本机或已配对远端**工作节点**的授权目录），并支持同步网页会话标题/直达链接与子代理归属标记 |
| `file_transfer` | 在本机与已配对**工作节点**之间经**主控**零落盘流式**跨机传输**文件 |

### 双模运行与三类令牌安全模型（ADR-0019 / ADR-0020）

- **双模运行**：同一份 `nexus-mcp` 桌面端默认运行在「本地一体化模式」（内嵌托管本地**主控**），也可随时热切换为「远程纯客户端模式」（不启动本地服务端，直连远端 `nexus-server`），并保留独立置顶**审批小窗**与可选挂载本机**工作节点**。
- **三类密钥严格隔离**：
  - **MCP 令牌（`token`）**：仅用于云端**连接器**调用 `/mcp` 与 OAuth **授权页**批准，**严禁**访问远程管理接口。
  - **本地面板令牌**：仅限本机回环管理端口（默认 `127.0.0.1:8788`）使用，供同机桌面端鉴权。
  - **远程管理令牌（`remoteAdminToken`）**：默认关闭；显式配置独立强密钥（至少 16 字符且不得与 `token` 相同）后，才允许远程纯客户端经主端口访问运维级 `/api/*` 接口，且严格禁止经远程接口修改 `root` / `allowedPaths` / `targets` / `token` / `remoteAdminToken` 或打开系统目录弹窗。
- **多层公网防护**：**入口门禁**（默认 `google`）+ 统一极简隐身 404（`text/plain` `"Not Found"`）+ **配对锁** + 三层**命令闸门**（**内置危险表** → **黑名单** → **白名单**，高危命令挂起等待**审批小窗**确认，队列上限 20 条）+ SQLite WAL `history.db` 全链路自动脱敏。

### HTTP 上游 MCP 聚合（ADR-0017）

- **仅聚合 Streamable HTTP 上游**：**主控**支持挂载 0 到多个 Streamable HTTP **上游 MCP**，与内置 11 工具统一经同一条 `/mcp` 端点对外服务；内置 11 工具始终保持原名且优先级最高。v2 起不再支持已退场的旧版 `sse` 传输（旧配置启动时告警跳过、**面板**新增/修改时明确拒绝）。
- **独立双池临时媒体链**：活跃公网**隧道**下，磁盘文件（`File` 池上限 128 条）与上游内存图片（`Buffer` 池上限 64 条，默认单张 20 MiB / 总预算 128 MiB）各自独立淘汰，互不挤占；每上游复用单一 HTTP 客户端与单探针半开熔断器。

---

## 从 v0.7 浏览器版升级与迁移说明

- **零重配平滑升级**：v2 完全兼容现有 v0.7 的 `config.json` 与 `oauth-store.json`。直接覆盖安装（Windows 运行新版 `setup.exe`，macOS 运行 `install-macos.sh`）后，既有**连接器**、OAuth 授权与**命名隧道**无需重新配置即可继续工作。
- **架构与行为演进差异**（历史已定稿的 `ADR-0012` / `ADR-0016` 保留其 v0.7 决策记录，v2 现状以本说明为准）：
  1. **彻底去网页化**：不再提供浏览器访问的网页界面，所有管理与监控统一在 Tauri 2 桌面端**面板**完成；`:8788` 仅保留本地纯 JSON 管理 API。
  2. **内置工具扩展**：由 9 个扩展为 11 个（新增 `target_bind` 与 `file_transfer`）。
  3. **临时媒体链双池**：采用 `File` 128 条 / `Buffer` 64 条独立双池淘汰机制。
  4. **隐身 404 响应体**：统一由 `stealth_404_response()` 返回极简 `text/plain` `"Not Found"` 并附带安全响应头。
  5. **上游传输收口**：`upstreams.<id>.transport` 仅支持 `"streamable-http"`；若旧 `config.json` 残留 `"sse"` 条目，启动时记录告警并跳过该条，不阻断服务启动。

---

## 发版节奏与 `v2.0.0` 切主放行清单

v2 先在 `v2-desktop` 分支发布 `v2.0.0-alpha`（GitHub Pre-release）进行真实日用试跑，以下 **5 项硬放行门槛全部通过**后再合并 `main` 发布正式版 `v2.0.0`：

1. `npm run check` 全绿（含 `build:web`、`lint:rs` 双特性、`lint:rs:macos`、`test:rs`、`test:scripts` 与 `crates/server/tests/smoke.rs`）。
2. 独立端口隔离试跑（`npm run dev:isolated`）验收通过。
3. 真实 Gemini 网页版**连接器**实测全部 11 个内置工具无描述截断且可正常调用。
4. Windows / macOS / Linux 三平台发布产物（含桌面端与三平台无头精简包）冒烟与 `SHA256SUMS` 校验通过。
5. 现有 v0.7 `config.json` 与 `oauth-store.json` 零重配无缝升级验证通过（既有**连接器**与**命名隧道**无需重配即可工作）。

---

## 卸载

- **Windows**：通过「设置 → 应用 → nexus-mcp」卸载（默认保留 `config.json`、`oauth-store.json` 与 `workspace/`）。
- **macOS**：在菜单栏取消「开机自启」并退出后，删除 `~/Applications/Nexus MCP.app`（如需彻底清除配置与日志，再删 `~/Library/Application Support/nexus-mcp/`）。

---

## 开发与本地构建

打包机需要 Rust（由 `rust-toolchain.toml` 锁定）与 Node.js >= 22.6（仅用于前端构建与打包脚本）；目标机器无需任何运行环境。完整步骤见 **[开发、本地构建与三平台发布指南](docs/guides/development-and-release.md)**（动手前请先读 `AGENTS.md` 与 `GLOSSARY.md`）。

```bash
npm run dev:isolated           # 隔离临时端口与目录试跑，不碰本机在线实例
npm run build                  # 构建全部 Rust 二进制与 web/ 前端
npm run check                  # 本地完整 CI：build:web + lint:rs + lint:rs:macos + test:rs + test:scripts
npm run package                # 产出 release/ 下的 Windows 安装包、绿色 zip 与无头精简包
npm run package:smoke          # 隔离临时端口验证打包产物（/health + MCP initialize/tools/read）
npm run package:linux:headless # 经 WSL 打包 Linux x64 无头精简包
npm run package:macos:remote   # 经 GitLab + Codemagic 手动触发 macOS (darwin-arm64) 远端打包
npm run release -- 2.0.0-alpha.1 --subtitle "桌面端试跑" --highlights-file .scratch/highlights.md
npm run deploy:local           # 本机一键热切换（保隧道不断，10 秒失败自动回滚）
```

克隆后执行 `git config core.hooksPath scripts/hooks` 启用本地提交钩子。

---

## 致谢

- **Nexus 项目**——本项目脱胎于上上游 [ysunyang4/Nexus](https://github.com/ysunyang4/Nexus) 与上游 [shixian64/Nexus](https://github.com/shixian64/Nexus)，以 **AGPL-3.0** 发布（见 `LICENSE` 与 `NOTICE`）。
- **[opencode](https://github.com/anomalyco/opencode)**（MIT）——`edit` 三级匹配、**命令闸门**通配匹配、`ripgrep` 发现与自动下载，以及 `read` 目录列举与大输出落盘等工具体验设计参考自它（详见 `NOTICE` 与 `docs/research/opencode-reusable-parts.md`）。
- **[codex](https://github.com/openai/codex)**（Apache-2.0）——输出有界缓冲、UTF-8 边界截断、**内置危险表**规则与可执行名归一化，以及跨平台 Shell/路径边界与工具 `instructions` 精简规范参考自它（详见 `NOTICE` 与 `docs/research/codex-reusable-parts.md`）。
- **[Tauri 2](https://v2.tauri.app/)**（MIT / Apache-2.0）、**[Axum](https://github.com/tokio-rs/axum)**（MIT）与 **[React 19](https://react.dev/)**（MIT）——跨平台桌面宿主、纯 Rust 服务内核与桌面**面板**核心依赖。
- **[ripgrep](https://github.com/burntsushi/ripgrep)**（MIT / Unlicense）——`grep` 工具底层搜索引擎（缺失时按校验和自动下载官方发布包）。
- **[cloudflared](https://github.com/cloudflare/cloudflared)**（Apache-2.0）与 **[Tailscale](https://tailscale.com/)**（BSD-3-Clause）——提供**临时隧道**、**命名隧道**与 Tailscale Funnel 三层公网通道支撑。
- **[tauri-apps/binary-releases](https://github.com/tauri-apps/binary-releases)**——Windows NSIS 安装包脚本（`scripts/package.mjs`）复用其固定版本与校验和的 `nsis-3.11.zip` 工具链。
