# 04: 外部聚合器快速部署指南、README 与配套文档更新

**What to build:** 为自用与外部用户补齐完整的 HTTP **上游 MCP** 使用文档与外部聚合器可选快速部署指南（主推零数据库文件模式的 `mcphub` 分组方案，进阶附 `/mcp/$smart`，次选 `mcpproxy-go`），并同步更新 `README.md`、配置参考、客户端接入、常见排障与 `AGENTS.md`，使新用户按文档即可零坑跑通。

**Blocked by:** `03-panel-upstream-management-and-hot-reload`

**Status:** done

## 参考上下文

- 规格文档：`.scratch/upstream-mcp/spec.md`
- 调研参考：`docs/research/mcp-aggregation-and-proxy.md`、`docs/research/companion-mcp-gateways.md`
- 本地只读参考仓（严格只读、禁止在其中修改或执行构建）：`../cankaoproject/mcphub`、`../cankaoproject/mcpproxy-go` —— 编写指南中的命令、端口、端点路径、鉴权配置与注意事项时，直接对照两份本地源码与官方文档核实，确保一字不差、无猜测

## 验收清单

- [x] 新增 `docs/guides/upstream-mcp.md`：
  - 说明直连远程/本机 HTTP **上游 MCP** 的配置示例（含 `markitdown-mcp --http` 等常用示例）、`upstreamId` / `prefix` / `prefix: ""` 命名建议、`allow`/`deny` 过滤与 `upstreamMedia` 内存型**临时媒体链**上限配置
  - 提供外部聚合器可选快速部署指南：**主推 `mcphub` 零数据库文件模式**（`npm i -g @samanhappy/mcphub && mcphub`，需 Node ≥ 22；注明 Windows 遇 `better-sqlite3`/`bcrypt` 原生依赖编译失败时改用官方推荐单行 `docker run`；注明首次登录 `admin` 密码为启动日志随机值而非 `admin123`；在 `mcphub` 中文 Web 界面粘贴标准 `mcpServers` JSON、创建 Group 将单组工具控制在 10–15 个内；注明关 MCP 鉴权须在 Keys 页关 **Enable Bearer Authentication** 而非仅影响 Web 界面的 **Skip Authentication**；将 `http://localhost:3000/mcp/<group>` 以 `prefix: ""` 接入 `nexus-mcp`，并提醒 `mcphub` 默认使用单连字符 `-` 分隔符，单服路由设 `prefix: ""` 时需避免与内置 9 工具重名——内置工具优先级最高，撞名的上游工具将被屏蔽）；**进阶选配**说明接入 PostgreSQL + `pgvector` + Embedding API Key 开启 `/mcp/$smart`；**次选 `mcpproxy-go`**（单二进制零数据库 + 本地 BM25 固定元工具 `/mcp`，注明 Quarantine 的 `review approve <name> --yes` 默认仅放行只读工具、放行写操作须加 `--all`，以及 `/mcp` 同时支持 `Authorization: Bearer <mcp_agt_...>` 与 `X-API-Key`）
  - 所有外部聚合器命令、端口、配置键名均对照 `../cankaoproject/mcphub` 与 `../cankaoproject/mcpproxy-go` 核实无误
- [x] 更新 `README.md`：在「核心能力一览」与「详细教程索引」中补充 HTTP **上游 MCP** 聚合能力与 `docs/guides/upstream-mcp.md` 入口链接（措辞严格对齐 `GLOSSARY.md`，禁用已排除词）
- [x] 更新 `docs/guides/configuration.md`：补充 `upstreams` 与 `upstreamMedia` 的完整字段表、默认值、校验范围与安全边界说明
- [x] 更新 `docs/guides/client-setup.md` 与 `docs/guides/troubleshooting.md`：补充增删直出上游后 Gemini 网页版手动 `Sync schema` / ChatGPT 手动 `Refresh` 提示，以及上游离线降级、48 字符截断/撞名、图片超单张上限与 `mcphub` Bearer 鉴权常见排障条目
- [x] 更新 `AGENTS.md`：同步 `src/` 目录下新增上游聚合模块的职责简述
- [x] 全文核对零泄露本机私人域名、令牌或本地私有路径，且运行 `npm run check` 全绿

## Comments

- **新建/更新的 6 份文档**：
  1. 新增 `docs/guides/upstream-mcp.md`
  2. 更新 `README.md`
  3. 更新 `docs/guides/configuration.md`
  4. 更新 `docs/guides/client-setup.md`
  5. 更新 `docs/guides/troubleshooting.md`
  6. 更新 `AGENTS.md`
- **双轴审查修复记录**（均位于 `docs/guides/upstream-mcp.md`）：
  - **Major**：`mcpproxy token create` 命令补齐必填作用域参数 `--servers "*" --permissions read,write,destructive`，并补充 `--profile <你的profile名>` 替代写法及按最小权限裁剪 `--permissions` 的提示。
  - **Minor 1**：修正 48 字符截断说明，明确为保留前 41 字符并拼接 `_` + 基于 `upstreamId:原工具名` 计算的 6 位确定性 SHA-256 短哈希。
  - **Minor 2**：修正面板 `headers` 移除操作表述为「点击「删除」移除该键」。
- **验证结果**：在 `nexus-mcp/` 运行 `npm run check` 全绿（`exit_code: 0`；`build`、`typecheck`、`lint:rs`、`test:vitest` 29 files / 323 tests、`test:rs` 187 tests、`smoke` 全部通过）。
