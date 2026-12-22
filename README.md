# nexus-mcp

给云端 AI（Gemini 网页版自定义 MCP、ChatGPT 连接器）用的 **纯 Rust 多节点沙箱 MCP 服务与 Tauri 2 跨平台桌面工作台**。它将本机或远端已配对**工作节点**的授权目录（**沙箱根**）以 11 个核心工具暴露给云端模型：
`read` / `write` / `edit` / `bash` / `glob` / `grep` / `job_start` / `job_output` / `job_kill` / `target_bind` / `file_transfer`。

![Nexus MCP 桌面工作台：工作目标归组、主/子代理会话追踪与实时工具调用流](assets/desktop-workbench.png)

提供两种部署形态，覆盖 **Windows (`x64`)**、**macOS (`Apple Silicon / darwin-arm64`)** 与 **Linux (`x64` 无头)**：

1. **统一桌面端（`nexus-mcp`，Tauri 2 + React 19）**：集成桌面**面板**、常驻**托盘宿主**与独立置顶**审批小窗**，支持**双模运行**——既可在「本地一体化模式」下直接托管本机**主控**，也可随时切为「远程纯客户端模式」直连远端**无头服务端**。
2. **独立无头组合（`nexus-server` + `nexus-node`）**：面向云服务器、NAS 或后台常驻场景的纯 Rust **无头服务端**与**工作节点**，无图形界面与外部运行时依赖。

---

## 快速上手（3 步连上云端 AI）

### 第 1 步：下载并启动

目标机器无需安装 Rust 或 Node.js。前往 **[GitHub Releases](https://github.com/eggacheb/nexus-mcp/releases)** 下载对应平台的预编译包（发布页附 `SHA256SUMS*.txt` 供完整性校验）：

| 平台 | 桌面端产物（含面板、托盘宿主与双模运行） | 无头精简包（`nexus-server` + `nexus-node`） |
|---|---|---|
| **Windows (x64)** | `nexus-mcp_<版本>_x64-setup.exe`（推荐，当前用户安装免管理员弹窗） / `nexus-mcp-<版本>-win64.zip` | `nexus-mcp-headless-<版本>-win64.zip` |
| **macOS (Apple Silicon)** | `nexus-mcp-<版本>-darwin-arm64.zip`（或终端执行 `install-macos.sh` 安装至 `~/Applications/Nexus MCP.app`） | `nexus-mcp-headless-<版本>-darwin-arm64.zip` |
| **Linux (x64)** | — | `nexus-mcp-headless-<版本>-linux-x64.tar.gz` |

- **Windows 首次运行**：若遇 SmartScreen 提示，点击 **「更多信息 → 仍要运行」**。覆盖安装新版时，安装程序会自动通知旧版优雅退出并保留原有配置与**隧道**。
- **macOS 首次运行**：推荐终端一键安装（自动校验 SHA-256，免去浏览器下载的隔离拦截）：
  ```sh
  # 安装最新正式版
  curl -fsSL https://raw.githubusercontent.com/eggacheb/nexus-mcp/main/scripts/install-macos.sh | sh

  # 或安装指定预发布版（以 2.0.0-alpha.1 为例）
  curl -fsSL https://raw.githubusercontent.com/eggacheb/nexus-mcp/v2.0.0-alpha.1/scripts/install-macos.sh | NEXUS_VERSION=2.0.0-alpha.1 sh

  open "$HOME/Applications/Nexus MCP.app"
  ```
  若从浏览器手动下载 `.zip` 解压，首次打开前请执行一次 `xattr -dr com.apple.quarantine "$HOME/Applications/Nexus MCP.app"`。

启动桌面端后，程序常驻系统托盘（或 macOS 菜单栏）并打开内置**面板**。首次启动会自动生成随机 **MCP 令牌**与默认 `workspace/` **沙箱根**。

> 文件与搜索工具（`read` / `write` / `edit` / `glob` / `grep`）开箱即用；Windows 上使用 `bash` 与 `job_*` 需安装 [Git for Windows](https://git-scm.com/download/win)（或 PowerShell 7 `pwsh`），macOS 与 Linux 直接使用系统 `/bin/zsh` 或 `/bin/bash`。

### 第 2 步：开启公网隧道（单通道互斥）

在桌面端**面板**的接入页面任选一种公网**隧道**渠道（同一时刻仅启用一种，切换时自动停止旧渠道）：

| 渠道 | 适合场景 | 自有域名 | 特点与配置指南 |
|---|---|---|---|
| **临时隧道** | 首次体验 / 1 分钟跑通 | 不需要 | 免注册、零配置，自动拉取校验版 `cloudflared` 生成 `https://*.trycloudflare.com`；重启后域名会变更 |
| **Tailscale Funnel** | 免域名费长期自用 | 不需要 | 登录 Tailscale 后一键开启，获得永久固定的 `https://<机名>.<tailnet>.ts.net` → **[查看教程](docs/guides/tailscale-funnel.md)** |
| **Cloudflare 命名隧道** | 自有域名主力方案 | 需要 | 绑定自有域名、地址固定、无流量限制，异常退出由**隧道守护**按递增退避自动拉起 → **[查看教程](docs/guides/cloudflare-named-tunnel.md)** |

### 第 3 步：填入 Gemini / ChatGPT 连接器

1. 在桌面端**面板**复制公网 MCP 地址（形如 `https://<公网域名>/mcp`）与 **MCP 令牌**，并临时打开限时配对窗口（解开**配对锁**）。
2. **Gemini 网页版自定义 MCP**：填入 MCP 地址，浏览器跳转至 OAuth **授权页**后粘贴 **MCP 令牌**批准即可。
3. **ChatGPT 连接器等其他云端客户端**：先在**面板**将**入口门禁**（`ingressMode`）设为 `any`，再填入 MCP 地址与 Bearer **MCP 令牌**。

配对完成后**配对锁**可随时锁回，已授权的**连接器**继续正常通信。远程纯客户端模式与本地 `--stdio` 模式接入步骤见 **[接入云端 AI 与本地客户端](docs/guides/client-setup.md)**。

---

## 核心特性

### 11 个核心沙箱与跨机工具

**主控**与**执行层**均以原生 Rust 编写，支持进程内 0ms 直调；所有路径严格按当前**沙箱根**校验，越界直接拒绝：

| 工具 | 作用 |
|---|---|
| `read` | 读取文本（带行号、分页与负 `offset` 末尾倒读）、列出目录直属子项、读取常见位图（原生提取 `<width>x<height>` 像素宽高）与 PDF（经一次性**临时媒体链** `/media/<token>` 下载，180 秒有效、单次拉取即焚） |
| `write` | 整文件写入或覆盖，自动创建沙箱内缺失父目录，保留原换行风格与 UTF-8 BOM |
| `edit` | 支持单段替换与 `edits` 多段原子批量替换，内置三级匹配回退（精确 → Unicode 排版归一化 → 行尾空白容错），保真 CRLF/LF 行尾 |
| `glob` | 并行遍历文件路径（遵循 `.gitignore` 并剪枝越界软链），按修改时间倒序返回 |
| `grep` | 基于 `ripgrep` 的正则或字面量检索（缺失时自动下载 SHA-256 校验版），支持 `content` / `files_with_matches` / `count` 输出模式 |
| `bash` | 执行 Shell 命令，默认 120 秒超时自动转入**后台任务**并返回 `job_id`，超长输出自动写入本地缓存供分段回查 |
| `job_start` | 在后台启动长耗时构建、测试或监听进程，纳入系统原生进程树/进程组托管 |
| `job_output` | 按字节偏移增量读取或以 `tail_only` 截取末尾 8 KiB **后台任务**输出，支持最长 75 秒 `wait_ms` 与 `wait_for_exit`（终态自动补齐历史库快照），省略 `job_id` 返回任务概览 |
| `job_kill` | 原子**树杀**目标**后台任务**整棵进程树（含派生的后台孙进程） |
| `target_bind` | 查看或切换当前**会话**的**工作目标**，同步网页会话标题、直达链接与子代理层级；配置命名**工作目标**后核心工具显式传 `target_id` 防跨目录误写（传 `"default"` 访问**默认工作区**，后台子代理可传 `"<targetId>#<角色名>"` 免绑定跨连接自动归属） |
| `file_transfer` | 在同机不同**工作目标**或跨设备已配对**工作节点**之间经**主控**零中转流式**跨机传输**（复制或 `delete_source: true` 校验后移动）常规文件，端到端校验 SHA-256 与源文件指纹 |

### 工作区聚合、多节点调度与双模桌面端

- **会话与子代理可视化归组**：桌面端侧边栏按**默认工作区**与命名**工作目标**自动归拢云端网页**会话**，将主会话与派发的后台子代理折叠为清晰树状层级，并实时统计运行中调用数、耗时与完整输入输出摘要。
- **跨机工作节点**：远端 Linux / macOS / Windows 机器运行轻量 `nexus-node`，可通过局域网 UDP 免码发现或 `nxp1_` 一次性配对码反向接入**主控**，无需在被控机器上开放公网入站端口。
- **双模运行与低打扰休眠**：桌面端可在「本地一体化模式」与「远程纯客户端模式」之间热切换；窗口最小化或缩进托盘时自动隐藏 WebView 停止后台渲染。

### 三类令牌隔离与多层公网防护

- **三类密钥物理分离**：
  - **MCP 令牌（`token`）**：仅供云端**连接器**调用 `/mcp` 与 OAuth **授权页**批准，不可调用管理接口。
  - **本地面板令牌**：仅限本机回环管理接口（默认 `http://127.0.0.1:8788/api/*`）使用，供同机桌面端鉴权。
  - **远程管理令牌（`remoteAdminToken`）**：默认关闭；显式配置不少于 16 位的独立强密钥后，远程纯客户端方可经主端口执行运行态运维，且所有扩大文件访问边界的操作始终锁死在本机回环。
- **公网隐身与精细化命令闸门**：**入口门禁**（默认仅放行 `google` 来源与本机回环）配合未鉴权接口极简隐身 `404` 与**配对锁**；**命令闸门**依次执行**内置危险表**、**黑名单**、**内置审批表**与**白名单**校验——沙箱内字面量单文件删除直接放行，递归/批量/越界删除与高危命令自动弹出置顶**审批小窗**（待审上限 20 条）；支持三档工具注解模式适配不同客户端确认策略，全链路**服务日志**与 SQLite `history.db` 自动脱敏。

### HTTP 上游 MCP 聚合

- **统一 `/mcp` 入口**：**主控**可同时挂载多个 Streamable HTTP **上游 MCP**，支持工具名前缀（或空前缀直出）、按名称 `allow` / `deny` 过滤与半开单探针熔断恢复；内置 11 个核心工具始终保持原名优先。
- **独立双池临时媒体链**：活跃公网**隧道**下，本地沙箱文件（`File` 池上限 128 条）与**上游 MCP** 返回的内存图片（`Buffer` 池上限 64 条，单张上限 20 MiB / 总预算 128 MiB）分池独立淘汰，互不挤占。

---

## 详细教程索引

- **[Cloudflare 命名隧道配置教程](docs/guides/cloudflare-named-tunnel.md)** —— 安装 `cloudflared`、创建隧道、DNS 路由、`config.yml` 编写与**面板**状态核验
- **[Tailscale Funnel 配置教程](docs/guides/tailscale-funnel.md)** —— 免买域名获取永久固定公网 HTTPS 地址
- **[接入云端 AI 与本地客户端](docs/guides/client-setup.md)** —— Gemini 网页版自定义 MCP、ChatGPT 连接器、**配对锁**、**双模运行**远程接入与本地 `--stdio` 模式
- **[HTTP 上游 MCP 与外部聚合器指南](docs/guides/upstream-mcp.md)** —— 挂载远程或本机 Streamable HTTP **上游 MCP**、过滤规则、双池**临时媒体链**及 `mcphub` / `mcpproxy-go` 搭配用法
- **[配置参考与命令闸门](docs/guides/configuration.md)** —— 环境变量优先级、`config.json` 字段全表与**命令闸门**通配规则
- **[常见排障手册](docs/guides/troubleshooting.md)** —— **状态灯**信号含义、`1033` 错误、系统代理干扰、隐身 `404`、**远程管理令牌**校验与**服务日志**排查
- **[开发、本地构建与三平台发布指南](docs/guides/development-and-release.md)** —— 源码编译、隔离试跑、本地门禁、本机**热切换**与 Windows / Linux / macOS 三平台打包发布

---

## 从 v0.7 升级与卸载说明

- **零重配平滑升级**：v2 直接兼容 v0.7 的 `config.json` 与 `oauth-store.json`。覆盖安装新版后，原有**连接器**、OAuth 授权与**命名隧道**无需重新配置即可继续使用。主要变化：管理界面全部迁入 Tauri 2 原生桌面**面板**（不再提供浏览器网页端），内置工具扩充至 11 项，**上游 MCP** 统一采用 `"streamable-http"` 传输（旧配置中的 `"sse"` 条目启动时告警跳过，不影响主服务启动）。
- **卸载**：
  - **Windows**：在「设置 → 应用 → nexus-mcp」卸载（默认保留用户数据 `config.json`、`oauth-store.json`、`history.db` 与 `workspace/`）。
  - **macOS**：在菜单栏关闭「开机自启」并退出后，删除 `~/Applications/Nexus MCP.app`（如需连同配置与历史库一并清除，再删除 `~/Library/Application Support/nexus-mcp/`）。

---

## 开发与本地构建

开发与打包环境需安装 Rust（由根目录 `rust-toolchain.toml` 锁定版本）以及 Node.js >= 22.6 与 `pnpm`（仅用于构建 `web/` 前端及运行 `scripts/` 打包测试脚本）；目标运行机器零外部运行时依赖。完整流程见 **[开发、本地构建与三平台发布指南](docs/guides/development-and-release.md)**。

```bash
pnpm --dir web install                 # 首次克隆安装前端依赖
git config core.hooksPath scripts/hooks # 启用本地 pre-commit / pre-push 门禁钩子

npm run dev:isolated                   # 随机端口与独立临时目录隔离试跑，不碰本机在线实例
npm run build                          # 编译全部 Rust Release 二进制与前端资源
npm run check                          # 本地完整门禁：build:web + lint:rs + lint:rs:macos + test:rs + test:scripts
npm run deploy:local                   # 本机一键热切换（保隧道不断，10 秒健康检查失败自动回滚）
npm run package                        # 产出 Windows 安装包、桌面绿色包与无头精简包
npm run package:linux:headless         # 经本机 WSL2 编译打包 Linux x64 无头精简包
npm run package:macos:remote           # 经 GitLab 镜像仓 + Codemagic 手动触发 macOS (darwin-arm64) 打包
```

---

## 致谢

- **Nexus 项目** —— 脱胎于 [ysunyang4/Nexus](https://github.com/ysunyang4/Nexus) 与 [shixian64/Nexus](https://github.com/shixian64/Nexus)，遵循 **AGPL-3.0** 协议发布（见 `LICENSE` 与 `NOTICE`）。
- **[opencode](https://github.com/anomalyco/opencode)**（MIT） —— `edit` 三级匹配、**命令闸门**通配规则、`ripgrep` 自动下载及目录列举与大输出存盘体验参考自该项目。
- **[codex](https://github.com/openai/codex)**（Apache-2.0） —— 有界输出缓冲、UTF-8 边界安全截断、**内置危险表**规则、可执行名归一化与跨平台路径边界设计参考自该项目。
- **[Tauri 2](https://v2.tauri.app/)**（MIT / Apache-2.0）、**[Axum](https://github.com/tokio-rs/axum)**（MIT）与 **[React 19](https://react.dev/)**（MIT） —— 跨平台桌面宿主、纯 Rust 服务内核与桌面**面板**核心框架。
- **[ripgrep](https://github.com/burntsushi/ripgrep)**（MIT / Unlicense）、**[cloudflared](https://github.com/cloudflare/cloudflared)**（Apache-2.0）、**[Tailscale](https://tailscale.com/)**（BSD-3-Clause）与 **[tauri-apps/binary-releases](https://github.com/tauri-apps/binary-releases)** —— 分别提供全文检索、三类公网**隧道**通道及固定校验和的 NSIS 打包工具链支撑。
