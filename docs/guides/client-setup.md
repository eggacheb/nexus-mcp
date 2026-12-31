# 接入云端 AI 与本地客户端

在完成任意一种公网**隧道**配置（**临时隧道**、Tailscale Funnel 或 Cloudflare **命名隧道**）并在桌面端**面板**确认三盏**状态灯**全绿后，就可以把 `nexus-mcp` 接入云端 AI **连接器**，或以 `stdio` 模式接入本地 MCP 客户端，亦可通过**双模运行**从另一台电脑远程纳管无头服务端。

---

## 一、接入 Gemini 网页版自定义 MCP（推荐）

`nexus-mcp` 默认的**入口门禁**（`ingressMode: "google"`）专为 Gemini 优化，开箱即放行 Google 官方来源与本机回环，其余来源一律以极简隐身 404 拒绝。

### 首次配对

1. 打开 `nexus-mcp` 桌面端**面板**（点击系统托盘 / macOS 菜单栏图标唤起主窗口）。
2. 在连接信息区域复制公网 MCP 地址（形如 `https://<你的公网域名>/mcp`），点击 **「开启配对」** 获取 **6 位一次性配对验证码**（5 分钟有效）。
3. 点击面板上的 **「打开 Gemini 连接器」**（或直接访问 `https://gemini.google.com/customize/connectors?mcp_url=`），打开页面后在弹窗手动粘贴 MCP 网址（OAuth 客户端 ID 与密钥留空）并保存。
4. 浏览器会自动跳转到本服务的 OAuth **授权页**：
   - 输入刚才获取的 **6 位一次性配对验证码**并点击批准（批准后系统自动重新上锁；对话时请切换为 **任务** 模式）。
5. 跳回 Gemini 后，确认连接器列表出现 11 个内置工具（`read`、`write`、`edit`、`bash`、`glob`、`grep`、`job_start`、`job_output`、`job_kill`、`target_bind`、`file_transfer`）以及你已启用的**上游 MCP** 工具，即接入成功。

> **工具表与注解变更后的刷新提示**：Gemini 网页版会快照缓存连接器的工具定义，不会自动响应服务端推送的 `notifications/tools/list_changed`。在**面板**或 `config.json` 中切换「工具注解模式」（`toolAnnotationMode`）、首次增删命名**工作目标**、切换 `requireTargetBinding` 或修改直出**上游 MCP** 后，请前往 Gemini 连接器设置手动点击 **`Sync schema`** 同步最新定义。

### Gemini 网页版深度调优与确认卡策略

- **一键注入协作记忆（推荐）**：配对完成后，直接复制仓库首页 **[README 第 4 步](../../README.md#第-4-步推荐一键写入-gemini-网页版长期记忆)** 的提示词发给 Gemini，让其调用 `memory_save` 一次性记住延迟工具展开、主会话 `target_bind` 网页直达链接、后台子代理 `target_id: "<目标ID>#c_<16hex>/<角色名>"` 零回合跨连接归属、`file_transfer(delete_source: true)` 单次校验移动以及 `job_output(tail_only: true)` 尾窗读取习惯。
- **三档工具注解模式（`toolAnnotationMode`）**：云端 AI 平台依据工具的 `readOnlyHint` 决定是否在网页前端弹出每次点击的确认卡片。可在桌面端**面板**或 `config.json` 按需切换（切换后点击 **`Sync schema`** 生效）：

| 模式 | 免点网页确认卡的内置工具 | 适用场景 |
|---|---|---|
| `balanced`（默认） | `read`、`glob`、`grep`、`job_output`、`bash`、`target_bind` | 日常主力推荐：高频读查与受本机**命令闸门**保护的 `bash` 直接执行，文件写入、跨机传输与后台任务启停保留网页确认 |
| `full` | 全部 11 项内置工具 | 多子代理长流程自动化：网页端全程免点卡，高危操作统一交由本机**沙箱根**、**命令闸门**与置顶**审批小窗**拦截确认 |
| `standard` | 仅 `read`、`glob`、`grep`、`job_output` | 严格手动审查：除纯只读查询外，每次命令执行与文件改动均在网页端先点确认 |

### 首次授权后的「配对锁」与刷新宽限机制

首个**连接器**授权完成后，系统会自动开启**配对锁**（公网访问 `/oauth/register` 与 `/oauth/authorize` 会返回极简 404 隐身拒绝）。已配对**连接器**不受**配对锁**影响，且 OAuth 2.1 刷新令牌内置 **10 分钟持久化哈希宽限期**（保存于 `oauth-store.json`），自动吸收 Gemini 分布式多工作节点并发刷新与本机**热切换**，长期使用无需重复授权。

如果你以后需要**重新配对或添加第二个连接器**：
1. 在桌面端**面板**点击 **「开放配对 5 分钟」**。
2. 在 5 分钟窗口期内完成新**连接器**的 OAuth 授权。
3. 完成后可点击 **「立即锁定」**（或等待 5 分钟自动上锁）。
4. 如怀疑凭证泄露，点击 **「吊销全部授权」** 可立刻作废所有已签发令牌，并在需要时同步修改 `config.json` 中的 `token`。

---

## 二、接入 ChatGPT 连接器或其他云端连接器

ChatGPT 连接器或其他非 Google 云端连接器支持直接携带静态 `Authorization: Bearer <MCP 令牌>` 请求头，但**必须先调整入口门禁**：

1. 打开 `nexus-mcp` 桌面端**面板**。
2. 在设置页将 **入口门禁（`ingressMode`）** 从 `google` 改为 **`any`** 并保存（免重启即时生效）。
3. 复制公网 MCP 地址（`https://<你的公网域名>/mcp`）和 **MCP 令牌**。
4. 在目标连接器的自定义 MCP 配置中：
   - **Server URL**：填写 `https://<你的公网域名>/mcp`
   - **鉴权方式**：选择 Bearer Token（或自定义请求头 `Authorization: Bearer <你的 MCP 令牌>`）；如果该连接器走 OAuth 流程，同样按「开启配对 5 分钟 → **授权页**输入 **6 位一次性配对验证码**」完成。

> **安全提醒**：切到 `any` 模式后，请务必确保 `config.json` 中的 `token` 是强随机字符串（默认首次启动已自动生成），绝不要把 `token` 设为空字符串配合公网**隧道**使用。
>
> **增删直出上游 MCP 后的刷新提示**：ChatGPT 连接器同样不会自动刷新服务端变更的工具列表；在**面板**或 `config.json` 增删、修改直出**上游 MCP** 后，请前往 ChatGPT 连接器设置手动点击 **`Refresh`**。

---

## 三、桌面端双模运行：远程纯客户端连接无头服务端

如果**主控**以**无头服务端**（`nexus-server`）部署在服务器、NAS 或另一台电脑上，你可以在主力电脑打开同一份 `nexus-mcp` 桌面端，切换至「远程纯客户端模式」直接管理：

1. 在远端 `nexus-server` 的 `config.json` 中显式配置独立的 **远程管理令牌**（`remoteAdminToken`，至少 16 字符且**严禁**与 `token` 相同；留空则默认关闭远程管理接口，详见 [配置参考与命令闸门](./configuration.md)）。
2. 在本机打开 `nexus-mcp` 桌面端，切换为「远程纯客户端模式」，填入远端 `nexus-server` 地址（如 `https://<远端域名>` 或局域网地址）与 `remoteAdminToken`。
3. 连接成功后，即可在本地**面板**查看远端**会话**、**工作节点**、**服务日志**，并在触发高危命令时自动弹出置顶**审批小窗**（可选同时挂载本机**工作节点** `nexus-node`）。
4. 出于权限隔离原则，远程模式仅允许运行态运维操作，**不允许**通过远程接口修改远端 `root`、`allowedPaths`、`targets`、`token` 或 `remoteAdminToken`。

---

## 四、接入本地 MCP 客户端（`stdio` 模式）

如果你要在本机的桌面 IDE 或命令行 MCP 宿主中直接调用 `nexus-mcp`，无需开启任何公网**隧道**，直接以 `stdio` 模式启动 `nexus-server` 即可：

- **Windows**：`nexus-server.exe --stdio`
- **macOS**：`"/Users/<用户名>/Applications/Nexus MCP.app/Contents/MacOS/nexus-server" --stdio`
- **Linux（无头包）**：`./nexus-server --stdio`

说明：
- 传入 `--stdio` 参数会无视 `config.json` 中的 `transport: "http"` 强制走 `stdio`。
- 如需为某个本地客户端单独指定**沙箱根**，可在客户端的 MCP 启动环境变量中传入 `NEXUS_MCP_ROOT=/path/to/dir` 或 `NEXUS_MCP_CONFIG=/path/to/config.json`。
- `stdio` 模式同样会聚合已启用的 Streamable HTTP **上游 MCP**；因没有活跃公网**隧道**，内置 `read` 读取位图/PDF 时不会生成**临时媒体链**（会返回可读提示），**上游 MCP** 返回的 `ImageContent` 则直接原样透传。
