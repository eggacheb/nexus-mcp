# HTTP 上游 MCP 与外部聚合器指南

`nexus-mcp` 在**主控**提供轻量 HTTP **上游 MCP** 聚合能力：支持将 0 到多个经 Streamable HTTP 暴露的外部 MCP 服务挂载到同一条 `/mcp` 端点，统一复用现有的公网**隧道**、**入口门禁**、**配对锁**、7 天**会话**持久化与双池**临时媒体链**。

> **v2 传输协议收口与安全边界**：
> - v2 起**仅支持 Streamable HTTP（`transport: "streamable-http"`）**，不再支持已退场的旧版 SSE（`transport: "sse"`）。旧版 `config.json` 若残留 `sse` 条目，启动时仅记录告警并跳过该条（不阻断服务启动）；桌面端**面板**新增或修改时将明确拒绝 `sse`。
> - `nexus-mcp` 不在进程内派生或托管第三方本地 `stdio` 子进程（详见 `docs/adr/0017-http-only-upstream-aggregation.md`）。挂载的**上游 MCP** 均由本机配置显式信任，**不受** **沙箱根**与**命令闸门**约束；**主控**只向各上游发送其自身配置的静态 `headers`，绝不透传下游 OAuth 访问令牌，并禁用 HTTP 30x 自动重定向。

---

## 一、直连远程或本机 HTTP 上游 MCP

### 1. 配置示例

在 `config.json` 中添加 `upstreams` 与可选的 `upstreamMedia` 字段（也可直接在桌面端**面板**的「上游 MCP」页面可视化配置，无需手改 JSON）：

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
- **免前缀（显式 `prefix: ""`）**：接入 `mcphub`、`mcpproxy-go` 这类已自带命名空间或固定元工具名的外部聚合器时，可在 `config.json` 设 `"prefix": ""` 或在桌面端**面板**勾选「免前缀」开关，避免双重前缀。
- **自动清洗与 48 字符截断**：
  - 非 `[a-zA-Z0-9_-]` 字符会自动替换为 `_`（对齐 Gemini / ChatGPT / Claude 跨平台最大公约数）。
  - 暴露工具名上限为 **48 字符**（为云端**连接器**自身前缀留足 ≤ 64 字符余量）；超长时自动保留前 41 字符并拼接 `_` + 基于 `upstreamId:原工具名` 计算的 **6 位确定性 SHA-256 短哈希**。
- **内置 11 工具优先级最高**：内置 11 个工具（`read` / `write` / `edit` / `bash` / `glob` / `grep` / `job_start` / `job_output` / `job_kill` / `target_bind` / `file_transfer`）始终保持原名且不可被覆盖；任何上游工具在清洗或截断后若与内置工具或先加载的上游工具撞名，该上游工具会被跳过并在**服务日志**中记录 `warn`。
- **工具描述来源拼接与 `descriptionHint`**：聚合暴露的每个上游工具都会在描述末尾自动拼接所属上游标识（如 `原描述（上游: <upstreamId>）`，原描述为空时显示 `[上游: <upstreamId>]`）。若配置了可选字段 `descriptionHint`（`trim` 后 ≤ `200` 字符，亦可在**面板**表单填写），会一并拼接在末尾（`原描述（上游: <upstreamId>｜<descriptionHint>）`），便于模型清晰区分**上游 MCP** 与本机**沙箱根**的运行边界。

### 3. `allow` / `deny` 工具过滤

- 匹配对象为**上游原始工具名**（不含 `prefix`），采用**大小写敏感**的 `*` 通配语法（如 `search_*`、`*_delete`）。
- **`deny` 优先于 `allow`**：任一 `deny` 模式命中即拒绝；`allow` 省略或为空数组 `[]` 时不限制，非空时仅放行命中项。
- 过滤在 `tools/list` 隐藏与 `tools/call` 入口拦截**双向生效**；`enabled: false` 的上游会屏蔽全部调用。

### 4. 双池临时媒体链、文本截断与云端兼容（`upstreamMedia`）

当存在活跃公网**隧道**时，**主控**会自动拦截**上游 MCP** 返回的合法光栅图片（`image/png`、`image/jpeg`、`image/webp`、`image/gif`，严格按文件魔数嗅探 MIME），将其写入内存型**临时媒体链**（`/media/<token>`，180 秒 TTL、单次拉取即焚），并替换为包含下载链接的文本提示，避免 Gemini 网页版静默丢弃 `ImageContent`。

- **独立双池容量隔离**：`MediaLinkStore` 采用双池架构——内置 `read` 的磁盘文件池（`File` 池上限 **128 条**）与上游内存图片池（`Buffer` 池上限 **64 条**）各自独立淘汰，互不挤占；内存预算默认 `maxImageMb: 20`（允许范围 `1..40` MiB）、`maxTotalMb: 128`（允许范围 `1..512` MiB，且须满足 `maxTotalMb >= maxImageMb`）。超出单张上限、Base64 格式非法或魔数不匹配时，仅该张图片降级为可读文本说明，不中断本次工具调用。无活跃公网**隧道**或 `--stdio` 模式下原样透传 `ImageContent`。
- **文本头尾截断保护（`maxTextKb`）**：单次**上游 MCP** 工具调用返回的原始文本总量默认上限 `maxTextKb: 64` KiB（允许范围 `4..1024` KiB）；超限时自动保留头尾关键片段并在中间插入省略提示，全模式生效（含无公网**隧道**与 `--stdio` 模式）。
- **相邻 `TextContent` 合并与 `structuredContent` 兜底**：存在活跃公网**隧道**时，**主控**会将相邻的 `TextContent` 块以双换行（`\n\n`）合并，规避 Gemini 网页版拆分或丢失多段文本块；若上游返回 `structuredContent` 但缺少文本块，会自动将序列化 JSON 双写进 `TextContent`，兼容不支持 `structuredContent` 的云端**连接器**。

### 5. 启动异步预热、面板热管理与熔断保护

- HTTP 服务启动后，**主控**会在后台异步预热一次全部已启用的**上游 MCP** 工具目录（不阻塞 `/health` 就绪检查与内置 11 工具响应）；每上游复用单一连接池 HTTP 客户端，半开（`HalfOpen`）状态仅放行单个探测请求避免并发雪崩。
- 打开桌面端**面板**的 **「上游 MCP」** 页面即可查看健康状态（`ready` / `degraded` / `open` / `disconnected`）、新增/编辑/启停/删除上游、切换免前缀、热调整 `upstreamMedia` 上限或手动刷新；所有 `headers` 密钥在**面板**中只写不回显明文，`url` 查询串参数值自动掩码，保存后增量热加载且不断**隧道**与活跃**会话**。
- **云端连接器同步提示**：Gemini 网页版与 ChatGPT 连接器目前不会自动响应 `notifications/tools/list_changed`。增删或修改直出**上游 MCP** 后，请前往云端**连接器**设置手动点击 **`Sync schema`**（Gemini）或 **`Refresh`**（ChatGPT）。

---

## 二、外部聚合器可选快速部署指南

如果你需要挂载本地 `stdio` MCP、需要上游 OAuth 2.1，或希望同时管理几十个 MCP 服务，推荐在本机运行一款开源外部聚合器，再将它的本机 Streamable HTTP 端点作为单条**上游 MCP** 接入 `nexus-mcp`。

### 方案 A（主推）：`mcphub`（零数据库文件模式 + 分组路由）

[`samanhappy/mcphub`](https://github.com/samanhappy/mcphub)（Apache-2.0）具备原生中文 Web 界面、标准 `mcpServers` JSON 直接粘贴与默认 `mcp_settings.json` 零数据库文件模式，最适合日常接入数个到十余个常用 MCP 的场景。

#### 1. 安装与启动

**方式一：npm 全局安装（需 Node.js >= 22）**

```bash
npm install -g @samanhappy/mcphub
mcphub
```

> **Windows 避坑**：`@samanhappy/mcphub` 依赖 `better-sqlite3`、`bcrypt` 等原生模块。若 Windows 本机安装时出现原生依赖编译失败，直接改用下方官方推荐的单行 Docker 命令。

**方式二：Docker 单行启动（推荐、跨平台最省心）**

```bash
docker run -p 3000:3000 -v ./data:/app/data samanhappy/mcphub
```

也可通过 `-e ADMIN_PASSWORD=<你的密码>` 在首次启动前预置管理员密码：

```bash
docker run -p 3000:3000 -v ./data:/app/data -e ADMIN_PASSWORD=your-secure-password samanhappy/mcphub
```

#### 2. 首次登录、分组与鉴权配置

1. 浏览器打开 `http://localhost:3000`，使用用户名 **`admin`** 登录（未设置 `ADMIN_PASSWORD` 时首次启动会在日志打印随机初始密码）。
2. 在界面添加 MCP 服务并按场景创建分组（Group），将**单个分组暴露的工具总数控制在 10–15 个以内**。
3. **鉴权避坑**：`mcphub` 的 `/mcp` 端点默认开启 Bearer 鉴权。推荐在 **Keys** 页面创建 Key 并填入下方 `headers.Authorization`；若仅在可信本机回环免鉴权，须在 **Keys** 页面关闭 **Enable Bearer Authentication**（注意 **Skip Authentication** 仅免除 Web 界面登录，不影响 `/mcp`）。

#### 3. 接入 `nexus-mcp`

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

- **进阶选配 `/mcp/$smart`**：工具数远超 20 个时，可在 `mcphub` 配置 `pgvector` + Embedding API Key 开启 Smart Routing，再将上游地址改为 `http://localhost:3000/mcp/$smart`（或 `/mcp/$smart/<group>`）并保持 `"prefix": ""`。

---

### 方案 B（次选）：`mcpproxy-go`（零数据库单二进制 + 本地 BM25 固定元工具）

[`smart-mcp-proxy/mcpproxy-go`](https://github.com/smart-mcp-proxy/mcpproxy-go)（MIT）是 Go 单二进制程序，**零 Docker、零数据库、零 Embedding API Key**，默认在 `/mcp` 暴露固定的本地 BM25 元工具集。挂再多上游，对外暴露给云端**连接器**的工具表也保持固定。

1. 前往 [GitHub Releases](https://github.com/smart-mcp-proxy/mcpproxy-go/releases/latest) 安装并运行 `mcpproxy serve`（默认监听 `127.0.0.1:8080`，Streamable HTTP 端点为 `http://127.0.0.1:8080/mcp`）。
2. 使用 `mcpproxy upstream import <配置文件>` 导入上游，并通过 `mcpproxy review approve <server-name> --yes`（需写权限加 `--all`）解除新上游的 Quarantine 隔离。
3. 在 `nexus-mcp` 中接入：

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

若开启了 `"require_mcp_auth": true`，通过 `mcpproxy token create --name nexus-mcp --servers "*" --permissions read,write,destructive --expires never` 签发令牌后填入 `headers.Authorization`（`Bearer mcp_agt_...`）即可。
