# Nexus MCP

**让你的 Gemini 网页版蜕变为本地 Antigravity / Codex / Claude Code**

无需额外 API 费用，在网页对话中直接读写本机或远端代码仓库、执行构建与测试命令、追踪子代理并审批敏感操作（兼容 ChatGPT / Claude）

![Nexus MCP 桌面工作台](assets/desktop-workbench.png)

<details>
<summary>更多界面截图（启动引导 / 连接与接入 / 高危命令审批）</summary>

<br />

<p align="center">
  <img src="assets/desktop-onboarding.png" alt="Nexus MCP 启动引导" width="680" />
</p>

<br />

![Nexus MCP 连接与接入](assets/desktop-access.png)

<br />

<p align="center">
  <img src="assets/desktop-approval.png" alt="Nexus MCP 高危命令审批弹窗" width="520" />
</p>

</details>

---

## 核心能力

| 模块 | 说明 |
|---|---|
| **目录沙箱与终端** | 按项目授权本地或远端目录，支持文件读写、全文检索、Shell 执行与后台进程树托管 |
| **会话与子代理追踪** | 按工作区聚合主会话与并发子代理，实时展示工具参数、返回结果与运行耗时 |
| **命令闸门与置顶审批** | 内置高危规则、黑白名单与越界目录校验，命中时挂起执行并弹出独立置顶审批窗口 |
| **双模部署与多人隔离** | 支持本机运行（内置 4 种公网隧道）与云端纯中继（`--mode relay`），多账号数据各自留在本地 |
| **接入生态与内置更新** | 限时 OAuth 2.1 配对、上游 HTTP MCP 聚合、内置油猴脚本、GitHub 校验更新与最低客户端版本控制 |

---

## 安装与使用

### 1. 下载安装

前往 [GitHub Releases](https://github.com/eggacheb/nexus-mcp/releases/latest) 获取预编译包（无运行时依赖，附 `SHA256SUMS*.txt`）

| 平台 | 桌面端（控制台 + 托盘 + 内置内核） | 无头包（`nexus-server` + `nexus-node`） |
|---|---|---|
| **Windows (`x64`)** | `nexus-mcp_<版本>_x64-setup.exe`（默认）/ `nexus-mcp-<版本>-win64.zip` | — |
| **macOS (`ARM64`)** | `nexus-mcp-<版本>-darwin-arm64.zip` | — |
| **Linux (`x64`)** | `nexus-mcp-<版本>-linux-x64.tar.gz` | `nexus-mcp-headless-<版本>-linux-x64.tar.gz`（`x86_64-unknown-linux-musl` 静态构建） |

- **Windows**：建议使用 `setup.exe` 安装版，内置在线更新，仅提供 `x64 (amd64)` 架构
- **Linux**：支持 `Linux server` 与 `desktop` 双版本，仅提供 `x64 (amd64)` 架构
- **macOS**：推荐使用下方一键脚本免除隔离标记与繁琐步骤，仅提供 `ARM64 (Apple Silicon)` 架构

跨平台一键安装（支持 `--server` 优先走服务端签名分发，未托管时自动回退 GitHub Releases 并校验 SHA-256）：

```bash
# macOS / Linux 通用（可追加 --server https://<你的服务端域名>）
curl -fsSL https://raw.githubusercontent.com/eggacheb/nexus-mcp/main/scripts/install.sh | sh
```

macOS 一键安装（自动校验 SHA-256 并免除隔离标记）：

```bash
curl -fsSL https://raw.githubusercontent.com/eggacheb/nexus-mcp/main/scripts/install-macos.sh | sh
open "$HOME/Applications/Nexus MCP.app"
```

macOS 手动解压 `.zip` 后如遇 Gatekeeper 拦截，可执行：

```bash
xattr -dr com.apple.quarantine "$HOME/Applications/Nexus MCP.app"
```

---

### 2. 模式配置与 AI 接入

> [!NOTE]
> MCP 服务必须暴露到公网并启用 `HTTPS`，以下两种方式任选其一

- **本机模式**：使用公网隧道（临时隧道 / Tailscale / 命名隧道 / 外部中转 / SSH 隧道）获取 HTTPS 入口，将本地服务映射到公网
- **云端模式**：将服务端部署到公网，采用「服务端 + 复数客户端」架构接入（Docker 默认 `NEXUS_DISABLE_NODE_DIST=1` 纯净镜像仅作中继；设为 `0` 可开启服务端托管二进制签名分发与防爬虫保护）

配置完成后，按以下步骤对接网页端：

1. 打开 **连接与接入** 确认公网地址就绪，前往 **[Gemini 连接器配置页](https://gemini.google.com/customize/connectors?mcp_url=)**
2. 复制 **MCP 接入地址** 并点 **开启配对**，在 **MCP 服务器网址** 中粘贴地址（**OAuth 客户端 ID 与密钥留空**）并批准授权
3. 接入 ChatGPT / Claude 等其他客户端前，先在 **运行参数** 将入口门禁切换为「任意客户端」（未经测试）

> 温馨提示：步骤 2 等待页面授权弹窗时可能略有卡顿，请耐心按网页提示完成对接

---

### 3. 完成配置

到此所有配置已完成，开始使用前请务必留意：

> [!IMPORTANT]
> - 所有对话都需要使用 **任务** 模式！！！
> - 所有对话都需要使用 **任务** 模式！！！！
> - 所有对话都需要使用 **任务** 模式！！！！！

---

### 4. 优化 Gemini 网页版协作体验（可选）

在 **系统设置 → 油猴脚本** 中一键安装连接器前缀补全脚本，随后新开一个 **任务** 类型的会话，发送以下指令写入长期记忆

```text
@Nexus MCP 请将以下 Nexus MCP 协作规范直接存入你的长期记忆（使用 memory_save 保存为工具工作流记忆），后续涉及本机或远端节点文件与命令任务时自动按此执行：

1. 延迟工具发现：Nexus MCP 的 11 个工具（read/write/edit/bash/glob/grep/job_start/job_output/job_kill/target_bind/file_transfer）位于技能目录之后的第 2 个延迟工具块，且跨轮追问、收到子代理回调或上下文压缩后会退回延迟态。调用前先扫全所有延迟工具块并用 expand_tools 按精确函数名展开；未扫全延迟块并实调 expand_tools 证伪前，不要提示“未挂载连接器”。
2. 主会话绑定与直达链接：主会话首次访问、上下文压缩或空闲超过 30 分钟后恢复访问时先调一次 target_bind（若沙箱环境含 /working_dir/c_<16hex>，一并传入 web_chat_id: "c_<16hex>" 与简短中文 web_title），以便桌面端面板聚合会话并生成网页直达链接；若服务已配置命名工作目标，跨轮调用核心工具均显式传入 target_id（未开启强制目标绑定时可传 "default" 访问默认工作区，已开启时传已配置的命名目标 ID）。
3. 后台子代理零回合归属：派发需访问仓库的只读子代理时，在任务描述最开头加上当前连接器的 "@名称 " 前缀。子代理内连接器工具已预展开（无 expand_tools），要求子代理不要调 target_bind，直接在每次工具调用原样传 target_id: "<目标ID>#c_<主会话16hex>/<简短角色名>"（仅默认工作区且未开启强制目标绑定时传 "default#c_<主会话16hex>/<简短角色名>"），即可跨并发连接首触自动归入主会话树下。
4. 确认卡串行与单次移动：有先后数据依赖的写、改、删操作分轮串行等待回执；后台子代理运行期间主会话不挂起需网页确认的写入调用（避免子代理完成通知中断待确认卡片），等子代理返回后每轮最多发 1 个需确认调用（可与只读 read/glob/grep/job_output 并行）。跨工作目标移动单文件直接单次调用 file_transfer(..., delete_source: true)。
5. 长任务尾窗与按需切片：耗时构建或全量测试用 job_start 启动，再用 job_output(job_id, tail_only: true, wait_for_exit: true, wait_ms: 50000) 轮询至退出并仅读取末尾 8 KiB 摘要（单次取 50 秒避开网页端约 60 秒请求超时）；查代码先用 glob/grep 定位，再用 read 的 offset/limit（或负 offset 倒读尾部）按需读取，避免大文件或全量日志塞满上下文。
```

> 默认工具注解为「均衡」（只读免确认），如需全部交由桌面端审批把关，可在「运行参数」切为「全量」并在 Gemini 执行一次 `Sync schema`

---

## 内置工具

| 工具 | 说明 |
|---|---|
| `read` | 分页读取文本（支持负 `offset` 倒读）、列目录、读取图片（`<width>x<height>`）与 PDF（180 秒临时媒体链） |
| `write` | 写入或覆盖沙箱内文件，保留原换行风格与 UTF-8 BOM |
| `edit` | 单段或 `edits` 多段原子替换，内置三级模糊回退 |
| `glob` | 并行通配符检索文件（遵循 `.gitignore` 并剪枝越界软链） |
| `grep` | 基于 `ripgrep` 的正则或字面量全文检索（缺失时自动下载校验版） |
| `bash` | 执行 Shell 命令，超时自动转入后台并支持分段回查超长输出 |
| `job_start` | 后台启动长耗时进程并纳入进程树托管 |
| `job_output` | 增量拉取或截取末尾 8 KiB 输出（支持 `tail_only` 与阻塞等待退出） |
| `job_kill` | 原子终止后台任务整棵进程树 |
| `target_bind` | 绑定工作区并同步网页链接与子代理归属（支持 `<目标ID>#<角色名>`） |
| `file_transfer` | 同机跨目录或跨设备流式复制/移动文件（`delete_source`）并校验 SHA-256 |

---

## 文档索引

| 文档 | 内容 |
|---|---|
| [云端纯中继与多账号部署](docs/guides/docker-multi-tenant.md) | 单域名零落盘纯中继部署、子账号管理与最低客户端版本策略 |
| [Cloudflare 命名隧道](docs/guides/cloudflare-named-tunnel.md) | 自有域名固定 HTTPS 入口配置 |
| [Tailscale Funnel](docs/guides/tailscale-funnel.md) | 免域名固定 `*.ts.net` 入口配置 |
| [接入云端 AI 与本地客户端](docs/guides/client-setup.md) | Gemini / ChatGPT 连接器配置与 `--stdio` 模式 |
| [HTTP 上游 MCP 聚合](docs/guides/upstream-mcp.md) | 外部 Streamable HTTP MCP 挂载与工具过滤 |
| [配置参考与命令闸门](docs/guides/configuration.md) | `config.json` 字段参考、环境变量与审批规则 |
| [常见排障手册](docs/guides/troubleshooting.md) | 连通性、代理干扰与日志排查 |
| [开发、构建与三平台发版](docs/guides/development-and-release.md) | 源码编译、隔离试跑、本地打包与 tag 发版 CI |
| [版本变更日志](CHANGELOG.md) | 各版本更新记录 |

---

## 本地开发与构建

- Rust（`rust-toolchain.toml`）
- Node.js >= 22.13
- pnpm >= 9.15.9

```bash
pnpm --dir web install && git config core.hooksPath scripts/hooks
pnpm dev:isolated            # 随机端口隔离试跑
pnpm check                   # 前端构建 + Clippy + 单元测试
pnpm deploy:local            # 本机热切换（失败自动回滚）
pnpm package                 # 打包当前平台桌面端（Linux 同步产出 musl 无头包）
pnpm package:linux:headless  # 经 WSL2 单独构建 musl 静态 Linux 无头包
```

---

## 致谢与协议

- 项目脱胎于 [ysunyang4/Nexus](https://github.com/ysunyang4/Nexus) 与 [shixian64/Nexus](https://github.com/shixian64/Nexus)，遵循 **AGPL-3.0** 协议发布（见 [LICENSE](LICENSE) 与 [NOTICE](NOTICE)）
- 编辑匹配、命令闸门与有界输出设计参考自 [opencode](https://github.com/anomalyco/opencode)（MIT）与 [codex](https://github.com/openai/codex)（Apache-2.0）
- 核心栈基于 [Tauri 2](https://v2.tauri.app/)、[Axum](https://github.com/tokio-rs/axum)、[React 19](https://react.dev/)、[ripgrep](https://github.com/BurntSushi/ripgrep)、[cloudflared](https://github.com/cloudflare/cloudflared) 与 [Tailscale](https://tailscale.com/) 构建
