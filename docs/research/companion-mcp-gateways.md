# 伴生 MCP 网关选型调研（面向 nexus-mcp 1B 架构）

> 调研日期：2026-12-10
> 选型目标：作为 `nexus-mcp` 背后的「外部用户可选快速部署」伴生 MCP 网关，满足 **Windows + macOS 轻量本机运行、对外暴露 Streamable HTTP、尽量零 Docker/零数据库、支持固定元工具表（绕过 Gemini Web 不支持 `list_changed` 与 10–20 工具数上限）**，且在 2026 年底保持活跃维护。
> 资料原则：仅采信 GitHub 仓库主页、Releases、安全公告与官方文档；未查证项标注「未确认」。

---

## 1. 选型结论

- **指南主推（高星生态 + 中文面板 + 零 DB 分组方案）**：[`samanhappy/mcphub`](https://github.com/samanhappy/mcphub)（Apache-2.0，2.9k ★，`v1.3.8` 2026-12-09）。具备原生中文界面与文档、标准 `mcpServers` JSON 直接粘贴与默认 `mcp_settings.json` 零数据库文件模式，最贴合常规接入数个常用 MCP 的用户（在中文面板建 Group 控单组 10–15 工具，将 `http://localhost:3000/mcp/<group>` 以 `prefix: ""` 接入 `nexus-mcp`）；未来挂载大量 MCP 时可进阶选配 PostgreSQL + `pgvector` + Embedding API Key 开启 `/mcp/$smart`。
- **次选推荐（零 DB / 零 Docker 固定元工具）**：[`smart-mcp-proxy/mcpproxy-go`](https://github.com/smart-mcp-proxy/mcpproxy-go)（MIT，447 ★，`v0.77.0` 2026-12-08）。适合需要零数据库、零 Embedding API Key 即可开箱使用本地 BM25 固定元工具端点（`http://127.0.0.1:8080/mcp`）、原生 Win/macOS 安装包与托盘、以及上游 OAuth 2.1 的用户。
- **高星纯静态备选（不要元工具、只要极致轻量静态合并）**：[`agentgateway/agentgateway`](https://github.com/agentgateway/agentgateway)（6.7k ★，Rust 单二进制，但 Tool Search 仅限商业版）或 [`supercorp-ai/supergateway`](https://github.com/supercorp-ai/supergateway)（3.0k ★，Node 单可执行文件，静态合并）。
- **明确淘汰（已归档停更）**：[`metatool-ai/metamcp`](https://github.com/metatool-ai/metamcp)（2.8k ★，2026-11-12 归档只读，且含 CVE-2026-79538）与 [`mcp-router/mcp-router`](https://github.com/mcp-router/mcp-router)（2.1k ★，2026-09-18 停止维护并归档）。

---

## 2. 12 个高星/代表性开源 MCP 网关横向对比

| 项目 | Stars / 活跃度 / 协议 | 安装与依赖门槛 | Streamable HTTP 端点与鉴权 | 固定元工具（避开 Gemini 限制） | 综合适配度 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| [smart-mcp-proxy/mcpproxy-go](https://github.com/smart-mcp-proxy/mcpproxy-go) | 447 ★；`v0.77.0`（2026-12-08）；MIT | Go 单二进制 + 内嵌 UI/托盘；Win `.exe` 安装包，macOS 公证 DMG / `brew`；**零 Docker/DB** | `http://127.0.0.1:8080/mcp`；本地默认免鉴权，可选 `X-API-Key` / `Bearer`（支持 `--expires never` Agent Token） | **原生内置（零外部依赖）**：本地 BM25 `retrieve_tools` + `describe_tool` + `call_tool_read/write/destructive` | **首选** |
| [samanhappy/mcphub](https://github.com/samanhappy/mcphub) | 2.9k ★；`v1.3.8`（2026-12-09）；Apache-2.0 | 首推 Docker；支持 `npm i -g @samanhappy/mcphub`（Node≥22）；普通模式用 JSON 文件 | `http://localhost:3000/mcp` 及分组/`/mcp/$smart`；默认 Bearer，可关闭 | **可选但偏重**：`/mcp/$smart` 强依赖 PostgreSQL + `pgvector` + Embedding API Key | **高星次选** |
| [1mcp-app/agent](https://github.com/1mcp-app/agent) | 544 ★；`v0.40.4`（2026-12-09 更新）；Apache-2.0 | TS / Node SEA 单二进制或 `npm i -g @1mcp/agent`；**零 Docker/DB** | `http://127.0.0.1:3050/mcp`；可选 `--enable-auth` OAuth/Token | 支持 Opt-in Lazy Loading（`tool_list`/`tool_schema`/`tool_invoke`），但直连 HTTP 主打 Preset/标签裁剪，Web UI 偏弱 | **轻量备选** |
| [agentgateway/agentgateway](https://github.com/agentgateway/agentgateway) | 6.7k ★；`v1.8.1`（2026-12 初）；Apache-2.0 | Rust 单二进制 + 内嵌 UI，YAML 配置；**零 Docker/DB** | Streamable HTTP / SSE；企业级鉴权策略 | **开源版不支持**（Tool Search / Code Mode 属 Solo 商业版特性） | 仅适合静态联邦 |
| [supercorp-ai/supergateway](https://github.com/supercorp-ai/supergateway) | 3.0k ★；`4.5.0-rc.1`（2026-12-08）；MIT | Node.js / 独立可执行包；**零 Docker/DB** | Streamable HTTP；v4.2+ 支持多上游合并单 URL | **不支持**（仅静态工具白名单与重命名） | 仅适合静态合并 |
| [IBM/mcp-context-forge](https://github.com/IBM/mcp-context-forge) | 5.0k ★；`v1.1.2`（2026-11-25）；Apache-2.0 | Python FastAPI；生产依赖 Postgres + Redis + Docker/Helm | Streamable HTTP；企业 RBAC | **未确认开箱支持**（主打静态 Virtual Servers） | 偏企业重型 |
| [sparfenyuk/mcp-proxy](https://github.com/sparfenyuk/mcp-proxy) | 2.9k ★；`v0.15.2`（2026-12 初）；MIT | Python `uv tool` / `pipx`；零 DB | Streamable HTTP / SSE；多服按路径拆分 | **不支持**（纯传输桥接器） | 不做统一聚合 |
| [stacklok/toolhive](https://github.com/stacklok/toolhive) | 2.4k ★；`v0.77.0`（2026-12-06）；Apache-2.0 | Go CLI + 桌面 UI；**强依赖 Docker/Podman** | vMCP Streamable HTTP | 支持（`find_tool` + `call_tool`），但需容器与 EmbeddingServer | 依赖重 |
| [docker/mcp-gateway](https://github.com/docker/mcp-gateway) | 1.7k ★；持续维护；MIT | **强依赖 Docker Desktop / daemon** | `http://localhost:8080/mcp`；Bearer Token | 支持 Dynamic MCP（`mcp-find`/`mcp-add`/`mcp-exec`），但 `mcp-add` 依赖 `list_changed` 且有 macOS 断连 Issue | 依赖重 |
| [mcpjungle/MCPJungle](https://github.com/mcpjungle/MCPJungle) | 1.6k ★；`0.4.7`（2026-10，近期持续提交）；MPL-2.0 | Go 单二进制 + SQLite；官方 Quickstart 默认 Docker Compose | `http://localhost:8080/mcp` 及分组端点；Token ACL | **不支持**（静态 Tool Groups 裁剪） | 无元工具 |
| [TBXark/mcp-proxy](https://github.com/tbxark/mcp-proxy) | 752 ★；持续维护；MIT | Go 单二进制 / Docker；零 DB | 按上游拆路径（`/<server>/mcp`）；Bearer Token | **不支持**（仅静态 `toolFilter`） | 无单端点聚合 |
| [metatool-ai/metamcp](https://github.com/metatool-ai/metamcp) | 2.8k ★；**2026-11-12 已归档只读**；MIT | Docker Compose + PostgreSQL | Streamable HTTP | **不支持** | **淘汰**（含 CVE-2026-79538） |

---

## 3. TOP 2 接入 `nexus-mcp` 的实操要点与避坑

### 方案 A（指南主推）：`samanhappy/mcphub`（零 DB 分组方案，进阶 `/mcp/$smart`）
- **安装与启动**：`npm install -g @samanhappy/mcphub && mcphub`（需 Node >= 22；Windows 上因含 `better-sqlite3`/`bcrypt` 原生依赖，若编译失败可改用官方推荐的单行 `docker run -p 3000:3000 -v ./data:/app/data samanhappy/mcphub`）。首次启动打开 `http://localhost:3000` 用 `admin` 登录，若未设 `ADMIN_PASSWORD`，随机初始密码打印在启动日志中（`admin123` 仅限源码 `pnpm dev`）。
- **接入 `nexus-mcp`**：
  - 零 DB 模式下，在中文 Web 面板直接粘贴标准 `mcpServers` JSON，按场景建 Group 将单组工具控在 10–15 个内，把 `http://localhost:3000/mcp/<group>` 填进 `nexus-mcp` 的 `upstreams` 并设 `prefix: ""`（`mcphub` 默认自带 `${serverName}-${toolName}` 单连字符前缀；若对单服路由关闭前缀则需留意避免与内置 9 工具撞名）；
  - 进阶选配：部署 PostgreSQL (`pgvector`) + Embedding API Key 后，将 `http://localhost:3000/mcp/$smart` 填进 `upstreams` 并设 `prefix: ""`（[README](https://github.com/samanhappy/mcphub)、[Issue #1301](https://github.com/samanhappy/mcphub/issues/1301)）。
- **鉴权注意**：MCP 端点默认开启 Bearer 鉴权，需在 Keys 页面生成 Key 填入 `nexus-mcp` 的 `headers.Authorization`；仅限本机回环免鉴权时须在 Keys 页面关闭 **Enable Bearer Authentication**（**Skip Authentication** 仅影响面板登录，不影响 MCP 端点）。

### 方案 B（次选推荐）：`smart-mcp-proxy/mcpproxy-go`（零 DB 固定 BM25 元工具）
- **安装与启动**：macOS 用签名公证 DMG 或 `brew install smart-mcp-proxy/mcpproxy/mcpproxy`；Windows 下载 [Releases](https://github.com/smart-mcp-proxy/mcpproxy-go/releases) 中的 `mcpproxy-setup-*.exe`（含托盘，是否上架 `winget` 未确认）。
- **接入 `nexus-mcp`**：
  - 在 `nexus-mcp` 的 `upstreams` 中指向 `http://127.0.0.1:8080/mcp` 并设 `prefix: ""`，默认本地免鉴权；若开启 `"require_mcp_auth": true`，`/mcp` 同时支持 `Authorization: Bearer <mcp_agt_...>`（用 `mcpproxy token create --expires never` 生成静态 Agent Token）与 `X-API-Key`（[agent-tokens.md](https://github.com/smart-mcp-proxy/mcpproxy-go/blob/main/docs/features/agent-tokens.md)、[reverse-proxy.md](https://github.com/smart-mcp-proxy/mcpproxy-go/blob/main/docs/operations/reverse-proxy.md)）。
- **指南必写注意事项**：
  1. `mcp_config.json` 的 `mcpServers` 是数组格式，导入 Claude/Cursor JSON 建议走 Web UI（`http://localhost:8080/ui/`）或 `mcpproxy upstream import`（[configuration.md](https://github.com/smart-mcp-proxy/mcpproxy-go/blob/main/docs/configuration.md)）。
  2. 默认开启新上游 Quarantine 安全审查，新增上游后需在 Web UI 批准或执行 `mcpproxy review approve <name> --yes`（注意：不加 `--all` 时默认仅放行只读工具，需要写/破坏性工具须显式加 `--all` 或指定 `--tools`）（[README](https://github.com/smart-mcp-proxy/mcpproxy-go)）。
