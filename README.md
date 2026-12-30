# Nexus MCP

将本机代码目录与终端安全接入网页 AI（Gemini 网页版自定义 MCP、ChatGPT / Claude 连接器等）的**纯 Rust 跨平台桌面工作台与多节点沙箱 MCP 服务**。

它把授权给 AI 的本地或远端目录封装为 11 个低噪声核心工具：`read` / `write` / `edit` / `bash` / `glob` / `grep` / `job_start` / `job_output` / `job_kill` / `target_bind` / `file_transfer`，同时提供实时会话追踪、高危命令置顶审批、多通道公网隧道、上游 MCP 聚合与多人隔离账号管理。

![Nexus MCP 桌面工作台：多工作区归组、主/子代理会话追踪与实时工具调用流](assets/desktop-workbench.png)

---

## 基本功能一览

### 1. 双模运行：单机即开即用，或云端多人共享

支持 **Windows (`x64`)**、**macOS (`Apple Silicon / darwin-arm64`)** 桌面端与 **Linux (`x64`)** 无头服务端，启动后可在两种模式间自由切换：

- **本机运行**：在当前电脑直接启动本地引擎，免部署云主机、零云端成本，数据与操作记录全部留在本地；需要给网页 AI 访问时，在设置里开启一种公网隧道即可。
- **云端服务**：在自己的云服务器部署纯服务端（`nexus-server --mode hub`），桌面端通过**服务器地址 + 账号密码**登录并自动接入当前电脑，免配公网隧道。管理员账号还可在「账号管理」里为朋友或同事创建完全隔离的子账号，各账号的设备、目录、对话与 OAuth 授权互不可见。

<p align="center">
  <img src="assets/desktop-onboarding.png" alt="Nexus MCP 双模启动引导页：云端服务与本机运行一键切换" width="680" />
</p>

### 2. 工作区聚合与主 / 子代理追踪

- **多目录沙箱授权**：按项目添加多个命名工作区（也可跨设备绑定局域网或公网已配对机器），所有文件读写均受目录沙箱边界约束。
- **主/子代理会话树**：自动把网页 AI 发起的主会话与并发子代理归拢到同一会话树下，实时展示每条工具调用的参数、耗时、高亮返回结果，以及后台长任务的实时输出与一键树杀。

### 3. 一键配对、公网隧道与上游 MCP 聚合

- **零口令 OAuth 2.1 配对**：在「连接与接入」复制公网 MCP 地址，点击 **「开启配对」** 开放 5 分钟窗口，浏览器跳转授权页后直接点击批准即可完成绑定；窗口关闭或超时后自动恢复锁死，未授权探测统一返回隐身 `404`。
- **5 渠道公网隧道（单通道互斥）**：本机模式内置 `关闭` / `外部中转` / `临时隧道` / `Tailscale` / `命名隧道` 五种选项，点击即时切换、后台异步启停不卡界面。
- **外部 HTTP 上游 MCP 聚合**：在「上游 MCP」中挂载 GitHub、Context7、Notion 等外部 Streamable HTTP MCP 服务，自动按前缀防重名合并进同一个 `/mcp` 入口，支持工具白/黑名单与自定义鉴权请求头。
- **Gemini 油猴辅助脚本**：内置「油猴脚本」面板，支持在桌面端（无论本机还是云端模式）一键拉起 Tampermonkey 安装，发消息自动前置 `@Nexus MCP` 连接器名称。

![Nexus MCP 连接与接入：一键复制 MCP 地址、开启配对、公网隧道切换与已授权客户端管理](assets/desktop-access.png)

### 4. 命令闸门与置顶安全审批

- **多层命令审查**：AI 发起的 Shell 命令会依次经过内置危险规则、黑白名单、自定义审批规则与静态语法拆解（兼容 Git Bash 与 PowerShell 7）。
- **独立置顶审批小窗**：遇到递归强制删除（如 `rm -rf`）、强制重置工作树（如 `git reset --hard`）或跨目录越界访问时，系统自动挂起执行并弹出置顶审批卡片，支持单次拒绝/允许或「30 分钟内允许同类」。
- **全链路脱敏与本地历史库**：服务端日志与本地 SQLite 历史库全程自动脱敏，并支持按天数自动清理与空闲会话自动归档。

<p align="center">
  <img src="assets/desktop-approval.png" alt="Nexus MCP 置顶高危命令审批弹窗：命令拆解高亮、目录来源与倒计时决策" width="520" />
</p>

---

## 快速上手

### 第 1 步：下载并启动

目标机器无需安装 Rust 或 Node.js。前往 **[GitHub Releases](https://github.com/eggacheb/nexus-mcp/releases)** 下载对应平台预编译包（附 `SHA256SUMS*.txt` 校验和）：

| 平台 | 桌面端产物（含控制台、系统托盘与双模运行） | 无头精简包（`nexus-server` + `nexus-node`） |
|---|---|---|
| **Windows (x64)** | `nexus-mcp_<版本>_x64-setup.exe`（推荐，免管理员权限） / `nexus-mcp-<版本>-win64.zip` | `nexus-mcp-headless-<版本>-win64.zip` |
| **macOS (Apple Silicon)** | `nexus-mcp-<版本>-darwin-arm64.zip`（或使用下方一键脚本） | `nexus-mcp-headless-<版本>-darwin-arm64.zip` |
| **Linux (x64)** | — | `nexus-mcp-headless-<版本>-linux-x64.tar.gz`（适合云主机与 NAS 常驻） |

- **Windows**：首次运行如遇 SmartScreen 提示，点击 **「更多信息 → 仍要运行」**。覆盖升级会自动替换旧版本并保留既有配置。
- **macOS**：推荐终端一键安装（自动校验 SHA-256 并免除隔离标记）：
  ```sh
  # 安装最新正式版
  curl -fsSL https://raw.githubusercontent.com/eggacheb/nexus-mcp/main/scripts/install-macos.sh | sh

  # 或指定固定版本号安装（以 2.1.0 为例）
  curl -fsSL https://raw.githubusercontent.com/eggacheb/nexus-mcp/v2.1.0/scripts/install-macos.sh | NEXUS_VERSION=2.1.0 sh

  open "$HOME/Applications/Nexus MCP.app"
  ```
  手动解压 `.zip` 首次打开前可执行一次 `xattr -dr com.apple.quarantine "$HOME/Applications/Nexus MCP.app"`。

> 文件读写与搜索工具开箱即用；Windows 上执行 `bash` 与后台任务建议安装 [Git for Windows](https://git-scm.com/download/win) 或 PowerShell 7（`pwsh`），macOS 与 Linux 直接使用系统 `/bin/zsh` 或 `/bin/bash`。

### 第 2 步：选择运行模式

首次启动桌面端后，在引导页任选一种方式进入：

- **本机运行**：直接点击「进入本机模式」，再到「系统设置 → 连接与接入」选一种公网隧道渠道：

| 渠道 | 适合场景 | 自有域名 | 特点与配置指南 |
|---|---|---|---|
| **临时隧道** | 首次体验 / 1 分钟跑通 | 不需要 | 零配置自动拉取校验版 `cloudflared` 生成临时 HTTPS 地址，重启后域名会变更 |
| **Tailscale** | 免域名费长期自用 | 不需要 | 登录 Tailscale 后一键开启 Funnel，获得固定 `*.ts.net` 地址 → **[查看教程](docs/guides/tailscale-funnel.md)** |
| **命名隧道** | 自有域名主力方案 | 需要 | 绑定自有域名、地址固定、异常退出自动退避拉回 → **[查看教程](docs/guides/cloudflare-named-tunnel.md)** |
| **外部中转** | 已有反代 / SSH 隧道 | 需要 | 填入自有公网 URL 后直接复用外部入口，并支持一键探测连通性 |

- **云端服务**：如果你已按 **[云主机多账号纯服务端指南](docs/guides/docker-multi-tenant.md)** 部署了服务端（或拿到了管理员分配的账号），直接填入服务器地址、账号与密码登录即可，无需额外配置隧道。

### 第 3 步：连接 Gemini / ChatGPT

1. 打开「系统设置 → 连接与接入」，复制 **AI 接入** 栏里的 MCP 地址（如 `https://your-domain.example/mcp`），点击 **「开启配对」**（开放 5 分钟授权窗口）。
2. **Gemini 网页版**：添加自定义 MCP 连接器并粘贴地址，浏览器跳到 Nexus 授权页后直接点击 **「批准」** 即可。
3. **ChatGPT / Claude 等其他客户端**：先在「系统设置 → 运行参数」将 **入口门禁** 切为「任意客户端」，再按同样步骤配对。

配对完成后可点击 **「锁定」**（或等待 5 分钟自动锁定），已授权客户端继续正常刷新令牌。更多细节见 **[接入云端 AI 与本地客户端](docs/guides/client-setup.md)**。

### 第 4 步（推荐）：优化 Gemini 网页版协作体验

1. 打开「系统设置 → 油猴脚本」，点击 **「一键安装脚本」** 自动为 Gemini 输入框补全 `@Nexus MCP` 连接器前缀。
2. 连接成功后，新建对话直接发给 Gemini 写入长期记忆（若你的连接器改过名，把开头 `@Nexus MCP` 替换成实际名称）：

```text
@Nexus MCP 请将以下 Nexus MCP 协作规范直接存入你的长期记忆（使用 memory_save 保存为工具工作流记忆），后续涉及本机或远端节点文件与命令任务时自动按此执行：

1. 延迟工具发现：Nexus MCP 的 11 个工具（read/write/edit/bash/glob/grep/job_start/job_output/job_kill/target_bind/file_transfer）位于技能目录之后的第 2 个延迟工具块，且跨轮追问、收到子代理回调或上下文压缩后会退回延迟态。调用前先扫全所有延迟工具块并用 expand_tools 按精确函数名展开；未扫全延迟块并实调 expand_tools 证伪前，不要提示“未挂载连接器”。
2. 主会话绑定与直达链接：主会话首次访问、上下文压缩或空闲超过 30 分钟后恢复访问时先调一次 target_bind（若沙箱环境含 /working_dir/c_<16hex>，一并传入 web_chat_id: "c_<16hex>" 与简短中文 web_title），以便桌面端面板聚合会话并生成网页直达链接；若服务已配置命名工作目标，跨轮调用核心工具均显式传入 target_id（未开启强制目标绑定时可传 "default" 访问默认工作区，已开启时传已配置的命名目标 ID）。
3. 后台子代理零回合归属：派发需访问仓库的只读子代理时，在任务描述最开头加上当前连接器的 "@名称 " 前缀。子代理内连接器工具已预展开（无 expand_tools），要求子代理不要调 target_bind，直接在每次工具调用原样传 target_id: "<目标ID>#c_<主会话16hex>/<简短角色名>"（仅默认工作区且未开启强制目标绑定时传 "default#c_<主会话16hex>/<简短角色名>"），即可跨并发连接首触自动归入主会话树下。
4. 确认卡串行与单次移动：有先后数据依赖的写、改、删操作分轮串行等待回执；后台子代理运行期间主会话不挂起需网页确认的写入调用（避免子代理完成通知中断待确认卡片），等子代理返回后每轮最多发 1 个需确认调用（可与只读 read/glob/grep/job_output 并行）。跨工作目标移动单文件直接单次调用 file_transfer(..., delete_source: true)。
5. 长任务尾窗与按需切片：耗时构建或全量测试用 job_start 启动，再用 job_output(job_id, tail_only: true, wait_for_exit: true, wait_ms: 50000) 轮询至退出并仅读取末尾 8 KiB 摘要（单次取 50 秒避开网页端约 60 秒请求超时）；查代码先用 glob/grep 定位，再用 read 的 offset/limit（或负 offset 倒读尾部）按需读取，避免大文件或全量日志塞满上下文。
```

> **减少网页端重复点确认卡**：默认工具注解模式为「均衡」（只读与检索免点网页确认，文件写入与后台任务保留确认）。如需全部交由桌面端沙箱与置顶审批弹窗统一把关，可在「系统设置 → 运行参数」将工具注解切为「全量」，并在 Gemini 连接器里点一次 `Sync schema`。

---

## 11 个内置核心工具

| 工具 | 作用 |
|---|---|
| `read` | 读取文本（带行号、分页与负 `offset` 倒读尾部）、列目录、读取图片（提取像素宽高）与 PDF（经 180 秒阅后即焚临时媒体链传输） |
| `write` | 写入或覆盖文件，自动创建沙箱内父目录并保留原换行风格与 UTF-8 BOM |
| `edit` | 单段或 `edits` 多段原子替换，内置三级模糊回退（精确 → 排版归一化 → 尾空白容错） |
| `glob` | 并行按通配符查找文件（自动遵循 `.gitignore` 并剪枝越界软链），按修改时间倒序返回 |
| `grep` | 基于 `ripgrep` 的正则或字面量全文检索（缺失时自动下载 SHA-256 校验版） |
| `bash` | 执行 Shell 命令，超时自动转入后台任务并返回 `job_id`，超长输出自动落盘可分段回查 |
| `job_start` | 后台启动长耗时构建、测试或监听进程，纳入系统进程树托管 |
| `job_output` | 按偏移增量拉取或截取末尾 8 KiB 后台任务输出，支持阻塞等待退出 |
| `job_kill` | 原子终止后台任务整棵进程树（含派生的孙进程） |
| `target_bind` | 绑定或切换会话所属工作区，同步网页标题、直达链接与子代理归属 |
| `file_transfer` | 同机跨工作区或跨已配对设备流式复制/移动文件，端到端校验 SHA-256 |

---

## 安全架构速览

- **统一账号密码 + 强认证**：服务端使用 PBKDF2-HMAC-SHA256 口令哈希、弱口令与同名校验、IP + 账号双维度暴力破解限流、以及跨站登录/授权拦截与 HttpOnly 双提交防 CSRF 校验。
- **公网隐身 404**：默认开启「官方白名单」入口门禁与配对锁，未授权访问与路径扫描统一返回极简 `404`。
- **OAuth 2.1 宽限刷新**：持久化刷新令牌哈希并内置 10 分钟并发刷新宽限期，适配云端多实例并发请求与本机热更新。
- **多账号硬隔离**：每个子账号拥有独立路径前缀（`/t/<账号>/mcp`）、独立 OAuth 存储、独立节点池与独立历史库，管理员可随时一键停用、改密或彻底清理。

---

## 详细教程索引

- **[云主机 / Docker 多账号纯服务端部署指南](docs/guides/docker-multi-tenant.md)** —— 部署单域名多用户云端服务端、配置管理员账号与分发子账号
- **[Cloudflare 命名隧道配置教程](docs/guides/cloudflare-named-tunnel.md)** —— 安装 `cloudflared`、绑定自有域名与自动配置 DNS 路由
- **[Tailscale Funnel 配置教程](docs/guides/tailscale-funnel.md)** —— 免域名费获取固定 HTTPS 公网入口
- **[接入云端 AI 与本地客户端](docs/guides/client-setup.md)** —— Gemini / ChatGPT 连接器配置、配对锁与本地 `--stdio` 模式
- **[HTTP 上游 MCP 聚合指南](docs/guides/upstream-mcp.md)** —— 挂载外部 Streamable HTTP MCP 服务、工具过滤与双池临时媒体链
- **[配置参考与命令闸门](docs/guides/configuration.md)** —— `config.json` 全字段说明、环境变量优先级与命令闸门规则
- **[常见排障手册](docs/guides/troubleshooting.md)** —— 状态灯排查、代理干扰、延迟工具提示与日志核查
- **[开发、本地构建与三平台发布指南](docs/guides/development-and-release.md)** —— 源码编译、隔离试跑、本地门禁与三平台打包
- **[版本变更日志](CHANGELOG.md)** —— 各正式版本的核心更新记录

---

## 升级与卸载

- **平滑升级**：覆盖安装自动保留现有 `config.json`、`desktop-profile.json`、`oauth-store.json` 与 `history.db`，既有连接与隧道无需重配。
- **卸载方式**：
  - **Windows**：在「系统设置 → 应用 → Nexus MCP」卸载（默认保留用户数据目录）。
  - **macOS**：先在菜单栏关闭开机自启并退出，再删除 `~/Applications/Nexus MCP.app`（如需清空数据，再删除 `~/Library/Application Support/nexus-mcp/`）。

---

## 开发与本地构建

开发与打包环境需安装 Rust（见 `rust-toolchain.toml`）、Node.js >= 22.13 与 `pnpm`；最终目标机器无外部运行时依赖。完整流程见 **[开发与发布指南](docs/guides/development-and-release.md)**。

```bash
pnpm --dir web install                  # 安装前端依赖
git config core.hooksPath scripts/hooks # 启用本地提交/推送门禁钩子

npm run dev:isolated                    # 随机端口隔离试跑，不影响本机在线实例
npm run build                           # 编译全量 Rust Release 与前端单文件产物
npm run check                           # 本地门禁：前端构建 + Rust Clippy + 全量单测
npm run deploy:local                    # 本机一键热切换（失败自动回滚）
npm run package                         # 打包 Windows 安装包与精简包
npm run package:linux:headless          # 经 WSL2 编译打包 Linux x64 无头服务端
```

---

## 致谢

- **Nexus 项目** —— 脱胎于 [ysunyang4/Nexus](https://github.com/ysunyang4/Nexus) 与 [shixian64/Nexus](https://github.com/shixian64/Nexus)，遵循 **AGPL-3.0** 协议发布（见 `LICENSE` 与 `NOTICE`）。
- **[opencode](https://github.com/anomalyco/opencode)**（MIT） —— `edit` 三级匹配、命令闸门通配规则与 `ripgrep` 集成参考自该项目。
- **[codex](https://github.com/openai/codex)**（Apache-2.0） —— 有界输出缓冲、UTF-8 安全截断与内置危险命令审计设计参考自该项目。
- **[Tauri 2](https://v2.tauri.app/)**、**[Axum](https://github.com/tokio-rs/axum)**、**[React 19](https://react.dev/)**、**[ripgrep](https://github.com/burntsushi/ripgrep)**、**[cloudflared](https://github.com/cloudflare/cloudflared)** 与 **[Tailscale](https://tailscale.com/)** —— 提供跨平台桌面宿主、纯 Rust 服务内核、全文检索与公网隧道基础设施。
