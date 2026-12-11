# HTTP 上游 MCP 与外部聚合器指南

`nexus-mcp` 在**协议层**提供轻量 HTTP **上游 MCP** 聚合能力：支持将 0 到多个经 HTTP（默认 `streamable-http`，兼容旧版 `sse`）暴露的外部 MCP 服务挂载到同一条 `/mcp` 端点，统一复用现有的公网**隧道**、**入口门禁**、**配对锁**、7 天**会话**持久化与内存型**临时媒体链**。

> **安全边界**：`nexus-mcp` 不在进程内派生或托管第三方本地 `stdio` 子进程（详见 `docs/adr/0017-http-only-upstream-aggregation.md`）。挂载的**上游 MCP** 均由本机配置显式信任，**不受** **沙箱根**与**命令闸门**约束；**协议层**只向各上游发送其自身配置的静态 `headers`，绝不透传下游 OAuth 访问令牌，并禁用 HTTP 30x 自动重定向。

---

## 一、直连远程或本机 HTTP 上游 MCP

### 1. 配置示例

在 `config.json` 中添加 `upstreams` 与可选的 `upstreamMedia` 字段（也可直接在本地**面板**的「上游 MCP」卡片中可视化配置，无需手改 JSON）：

```json
{
  "upstreams": {
    "markitdown": {
      "url": "http://127.0.0.1:3001/mcp",
      "enabled": true,
      "transport": "streamable-http",
      "timeoutMs": 60000
    },
    "remote_docs": {
      "url": "https://mcp.example.com/mcp",
      "enabled": true,
      "transport": "streamable-http",
      "headers": {
        "Authorization": "Bearer <你的上游令牌>"
      },
      "prefix": "docs",
      "descriptionHint": "远程文档检索服务，仅提供只读查询",
      "allow": ["search_*", "get_*"],
      "deny": ["*_admin"]
    }
  },
  "upstreamMedia": {
    "maxImageMb": 20,
    "maxTotalMb": 128,
    "maxTextKb": 64
  }
}
```

例如在本机用 HTTP 模式启动 `markitdown-mcp`：

```bash
markitdown-mcp --http --host 127.0.0.1 --port 3001
```

随后按上方 `markitdown` 条目接入即可。

> **URL 协议限制**：`url` 仅允许 `https://` 或严格匹配的本机回环 `http://127.0.0.1`、`http://localhost`、`http://[::1]`，禁止非回环明文 `http://` 与 URL 内嵌凭据（`user:pass@`）。本机回环请求会自动绕过系统代理环境变量（`NO_PROXY` / `no_proxy` + 直连传输）。

### 2. `upstreamId` 与 `prefix` 命名建议

- **`upstreamId`**：`upstreams` 的对象键，仅允许 `1–32` 位 `[a-zA-Z0-9_-]`，建议直接命名为可读的服务名（如 `markitdown`、`github`、`mcphub`）。
- **默认前缀（省略 `prefix`）**：默认以 `upstreamId` 作为前缀，暴露给模型的工具名为 `<prefix>__<toolName>`（例如 `markitdown__convert_to_markdown`），直连单个 MCP 时便于模型区分工具归属。
- **免前缀（显式 `prefix: ""`）**：接入 `mcphub`、`mcpproxy-go` 这类已自带命名空间或固定元工具名的外部聚合器时，建议设 `"prefix": ""` 避免双重前缀。
- **自动清洗与 48 字符截断**：
  - 非 `[a-zA-Z0-9_-]` 字符会自动替换为 `_`（对齐 Gemini / ChatGPT / Claude 跨平台最大公约数）。
  - 暴露工具名上限为 **48 字符**（为云端**连接器**自身前缀留足 ≤ 64 字符余量）；超长时自动保留前 41 字符并拼接 `_` + 基于 `upstreamId:原工具名` 计算的 **6 位确定性 SHA-256 短哈希**。
- **内置 9 工具优先级最高**：内置 9 个工具（`read` / `write` / `edit` / `bash` / `glob` / `grep` / `job_start` / `job_output` / `job_kill`）始终保持原名且不可被覆盖；任何上游工具在清洗或截断后若与内置工具或先加载的上游工具撞名，该上游工具会被跳过并在**服务日志**中记录 `warn`。
- **工具描述来源拼接与 `descriptionHint`**：聚合暴露的每个上游工具都会在描述末尾自动拼接所属上游标识（如 `原描述（上游: <upstreamId>）`，原描述为空时显示 `[上游: <upstreamId>]`）。若配置了可选字段 `descriptionHint`（`trim` 后 ≤ `200` 字符，亦可在**面板**表单填写），会一并拼接在末尾（`原描述（上游: <upstreamId>｜<descriptionHint>）`），便于模型清晰区分**上游 MCP** 与本机**沙箱根**的运行边界。

### 3. `allow` / `deny` 工具过滤

- 匹配对象为**上游原始工具名**（不含 `prefix`），采用**大小写敏感**的 `*` 通配语法（如 `search_*`、`*_delete`）。
- **`deny` 优先于 `allow`**：任一 `deny` 模式命中即拒绝；`allow` 省略或为空数组 `[]` 时不限制，非空时仅放行命中项。
- 过滤在 `tools/list` 隐藏与 `tools/call` 入口拦截**双向生效**；`enabled: false` 的上游会屏蔽全部调用。

### 4. 上游图片转临时媒体链、文本截断与云端兼容（`upstreamMedia`）

当存在活跃公网**隧道**时，**协议层**会自动拦截**上游 MCP** 返回的合法光栅图片（`image/png`、`image/jpeg`、`image/webp`、`image/gif`，严格按文件魔数嗅探 MIME），将其写入内存型**临时媒体链**（`/media/<token>`，180 秒 TTL、单次拉取即焚），并替换为包含下载链接的文本提示，避免 Gemini 网页版静默丢弃 `ImageContent`。

- **图片内存上限**：默认 `maxImageMb: 20`（允许范围 `1..40` MiB）、`maxTotalMb: 128`（允许范围 `1..512` MiB，且须满足 `maxTotalMb >= maxImageMb`）。内存型条目与内置 `read` 的磁盘型**临时媒体链**配额相互隔离；超出单张上限、Base64 格式非法或魔数不匹配时，仅该张图片降级为可读文本说明，不中断本次工具调用。无活跃公网**隧道**或 `--stdio` 模式下原样透传 `ImageContent`。
- **文本头尾截断保护（`maxTextKb`）**：单次**上游 MCP** 工具调用返回的原始文本总量默认上限 `maxTextKb: 64` KiB（允许范围 `4..1024` KiB）；超限时自动保留头尾关键片段并在中间插入省略提示，防止超大文本撑爆模型上下文。该保护**全模式生效**（含无公网**隧道**与 `--stdio` 模式）。
- **相邻 `TextContent` 合并与 `structuredContent` 兜底**：存在活跃公网**隧道**时，**协议层**会将相邻的 `TextContent` 块以双换行（`\n\n`）合并，规避 Gemini 网页版拆分或丢失多段文本块；若上游返回 `structuredContent` 但缺少文本块，会自动将序列化 JSON 补入 `TextContent`，兼容不支持 `structuredContent` 的云端**连接器**。

### 5. 启动异步预热、面板热管理与增量热加载

HTTP 服务启动并开始监听后，**协议层**会在后台异步预热一次全部已启用的**上游 MCP** 工具目录（不阻塞 `/health` 就绪检查与内置 9 工具响应），冷启动后即可在**面板**直接看到就绪状态与已聚合工具清单。

打开本地**面板**（`http://127.0.0.1:8788`）的 **「上游 MCP」** 卡片即可：

- 查看每条**上游 MCP** 的启用状态、健康状态（`ready` / `degraded` / `open` / `disconnected`）、已暴露工具数、最近同步时间与脱敏后的错误摘要。
- 直接新增、编辑、启停、删除**上游 MCP**，或热调整 `upstreamMedia` 内存上限与点击 **「刷新」** 重拉工具目录。
- 所有 `headers` 密钥在**面板**中只写不回显明文（编辑时留空保持原值、输入新值覆盖、点击「删除」移除该键），`url` 查询串参数值亦自动掩码，且在**服务日志**中全程脱敏。
- 保存后自动执行**增量热加载**：仅对变更的**上游 MCP** 重建或更新，未变更上游、公网**隧道**与活跃**会话**均保持不断，并向活跃内存会话推送 `notifications/tools/list_changed`。
- **云端连接器同步提示**：Gemini 网页版与 ChatGPT 连接器目前不会自动响应 `notifications/tools/list_changed`。增删或修改直出**上游 MCP** 后，请前往云端连接器设置手动点击 **`Sync schema`**（Gemini）或 **`Refresh`**（ChatGPT）。

---

## 二、外部聚合器可选快速部署指南

如果你需要挂载本地 `stdio` MCP、需要上游 OAuth 2.1，或希望同时管理几十个 MCP 服务，推荐在本机运行一款开源外部聚合器，再将它的本机 HTTP 端点作为单条**上游 MCP** 接入 `nexus-mcp`。

### 方案 A（主推）：`mcphub`（零数据库文件模式 + 分组路由）

[`samanhappy/mcphub`](https://github.com/samanhappy/mcphub)（Apache-2.0）具备原生中文 Web 界面、标准 `mcpServers` JSON 直接粘贴与默认 `mcp_settings.json` 零数据库文件模式，最适合日常接入数个到十余个常用 MCP 的场景。

#### 1. 安装与启动

**方式一：npm 全局安装（需 Node.js >= 22）**

```bash
npm install -g @samanhappy/mcphub
mcphub
```

> **Windows 避坑**：`@samanhappy/mcphub` 依赖 `better-sqlite3`、`bcrypt` 等原生模块。若 Windows 本机安装时出现原生依赖编译失败，无需折腾编译环境，直接改用下方官方推荐的单行 Docker 命令。

**方式二：Docker 单行启动（推荐、跨平台最省心）**

```bash
docker run -p 3000:3000 -v ./data:/app/data samanhappy/mcphub
```

也可通过 `-e ADMIN_PASSWORD=<你的密码>` 在首次启动前预置管理员密码：

```bash
docker run -p 3000:3000 -v ./data:/app/data -e ADMIN_PASSWORD=your-secure-password samanhappy/mcphub
```

#### 2. 首次登录与分组配置

1. 浏览器打开 `http://localhost:3000`，使用用户名 **`admin`** 登录。
   - **首次密码说明**：Docker、npm 包与生产启动**没有**固定默认密码（`admin123` 仅限源码 `pnpm dev` 本地开发态）。若未设置 `ADMIN_PASSWORD`，首次启动会自动生成随机初始密码并打印在服务端启动日志中，请从终端/容器日志复制并尽快修改。
2. 在中文 Web 界面添加 MCP 服务（支持直接粘贴 Claude / Cursor 风格的 `mcpServers` JSON），配置默认持久化在 `./data/mcp_settings.json` 中，无需安装数据库。
3. 进入分组（Group）管理，按使用场景创建分组，并将**单个分组暴露的工具总数控制在 10–15 个以内**（贴合 Gemini 推荐的活跃工具数上限，避免过多工具定义挤占上下文）。

#### 3. 鉴权配置（关键避坑）

`mcphub` 的 MCP 端点默认开启 Bearer 鉴权，以防误暴露：

- **推荐做法**：在 `mcphub` 的 **Keys** 页面创建一个 Bearer Key，填入下方 `nexus-mcp` 的 `headers.Authorization`。
- **仅限可信本机回环免鉴权**：若确认 `mcphub` 仅在本机使用且希望免鉴权接入，必须在 **Keys** 页面关闭 **Enable Bearer Authentication**。注意：**Skip Authentication** 开关仅影响 Web 管理界面登录，**不影响** `/mcp` 端点鉴权。

#### 4. 接入 `nexus-mcp`

在 `nexus-mcp` 的 `config.json`（或本地**面板**）中添加：

```json
{
  "upstreams": {
    "mcphub": {
      "url": "http://localhost:3000/mcp/<你的分组名>",
      "enabled": true,
      "transport": "streamable-http",
      "prefix": "",
      "headers": {
        "Authorization": "Bearer <你在 mcphub Keys 页生成的 Key>"
      }
    }
  }
}
```

- **分隔符与撞名提示**：`mcphub` 默认使用单连字符 `-` 拼接服务名与工具名（`systemConfig.nameSeparator`，形如 `<server>-<tool>`），因此在 `nexus-mcp` 中设 `"prefix": ""` 可避免双重前缀；若接入的是单服路由（`http://localhost:3000/mcp/<server>`）且设了 `"prefix": ""`，请确保该上游工具名不与 `nexus-mcp` 的内置 9 工具重名——内置工具优先级最高，撞名的上游工具会被跳过并记录 `warn`。

#### 5. 进阶选配：开启 `/mcp/$smart` 智能路由

当挂载的 MCP 工具数量远超 15–20 个时，可在 `mcphub` 中开启 Smart Routing，由语义向量检索按需发现工具：

1. 准备带 `pgvector` 扩展的 PostgreSQL 数据库（如官方示例镜像 `pgvector/pgvector:pg17`）以及 OpenAI 兼容的 Embedding API Key（支持 `text-embedding-3-large`、`gemini-embedding-001` 等）。
2. 在 `mcphub` 中配置 `DB_URL`、嵌入服务参数并启用 Smart Routing。
3. 将 `nexus-mcp` 的上游地址改为 `http://localhost:3000/mcp/$smart`（或限定分组 `http://localhost:3000/mcp/$smart/<group>`），保持 `"prefix": ""`。

---

### 方案 B（次选）：`mcpproxy-go`（零数据库单二进制 + 本地 BM25 固定元工具）

[`smart-mcp-proxy/mcpproxy-go`](https://github.com/smart-mcp-proxy/mcpproxy-go)（MIT）是 Go 单二进制程序，**零 Docker、零数据库、零 Embedding API Key**，内嵌 Web UI 与系统托盘，默认在 `/mcp` 暴露固定的本地 BM25 元工具集（`retrieve_tools`、`describe_tool`、`call_tool_read` / `call_tool_write` / `call_tool_destructive`）。挂再多上游，对外暴露给云端**连接器**的工具表也保持固定，无需频繁去云端手动重同步。

#### 1. 安装与启动

- **Windows**：前往 [GitHub Releases](https://github.com/smart-mcp-proxy/mcpproxy-go/releases/latest) 下载安装程序 `mcpproxy-setup-*-amd64.exe`（ARM64 选 `mcpproxy-setup-*-arm64.exe`），安装包含 `mcpproxy.exe` 与托盘程序 `mcpproxy-tray.exe`。
- **macOS**：前往 [GitHub Releases](https://github.com/smart-mcp-proxy/mcpproxy-go/releases/latest) 下载签名公证 DMG（Apple Silicon 选 `mcpproxy-*-darwin-arm64.dmg`，Intel 选 `mcpproxy-*-darwin-amd64.dmg`），或使用 Homebrew：
  ```bash
  # 带菜单栏托盘应用（推荐）
  brew install --cask smart-mcp-proxy/mcpproxy/mcpproxy

  # 仅命令行核心二进制
  brew install smart-mcp-proxy/mcpproxy/mcpproxy
  ```

启动服务：

```bash
mcpproxy serve
```

默认监听 `127.0.0.1:8080`：
- MCP Streamable HTTP 端点：`http://127.0.0.1:8080/mcp`
- 内嵌 Web UI：`http://127.0.0.1:8080/ui/`（首次打开可按启动日志或 `mcpproxy status` 输出的带 `?apikey=...` 链接访问）

#### 2. 导入上游与 Quarantine 安全审批（关键避坑）

1. **配置格式差异**：`~/.mcpproxy/mcp_config.json` 中的 `mcpServers` 是**数组格式**，不能直接粘贴 Claude / Cursor 的对象映射 JSON。导入现有配置建议走 Web UI，或使用内置导入命令：
   ```bash
   mcpproxy upstream import <现有 mcp 配置文件路径>
   ```
2. **Quarantine 隔离审批**：新添加的上游默认处于 Quarantine 隔离态，工具不会暴露给模型，需在 Web UI 或命令行审批放行：
   ```bash
   # 默认仅放行通过扫描的只读工具
   mcpproxy review approve <server-name> --yes

   # 若需要同时放行写操作与破坏性工具，必须显式加上 --all（或用 --tools 指定）
   mcpproxy review approve <server-name> --all --yes
   ```

#### 3. 接入 `nexus-mcp` 与可选鉴权

`mcpproxy-go` 默认 `"require_mcp_auth": false`（本机回环免鉴权），可直接接入：

```json
{
  "upstreams": {
    "mcpproxy": {
      "url": "http://127.0.0.1:8080/mcp",
      "enabled": true,
      "transport": "streamable-http",
      "prefix": ""
    }
  }
}
```

若在 `mcp_config.json` 中开启了 `"require_mcp_auth": true`，可签发长期有效的 Agent Token（前缀 `mcp_agt_`）：

```bash
mcpproxy token create --name nexus-mcp --servers "*" --permissions read,write,destructive --expires never
```

> 也可使用 `--profile <你的profile名>` 替代 `--servers`/`--permissions`，并可按最小权限原则裁剪 `--permissions`（如仅 `read`）。

`/mcp` 同时支持 `Authorization: Bearer <mcp_agt_...>` 与 `X-API-Key: <mcp_agt_...>` 两种请求头，任选其一填入 `nexus-mcp` 的 `headers` 即可：

```json
{
  "upstreams": {
    "mcpproxy": {
      "url": "http://127.0.0.1:8080/mcp",
      "enabled": true,
      "transport": "streamable-http",
      "prefix": "",
      "headers": {
        "Authorization": "Bearer mcp_agt_<你的令牌>"
      }
    }
  }
}
```
