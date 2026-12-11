# 接入云端 AI 与本地客户端

在完成任意一种公网**隧道**配置（临时隧道、Tailscale Funnel 或 Cloudflare 命名隧道）并确认面板三盏**状态灯**全绿后，就可以把 `nexus-mcp` 接入云端 AI **连接器**，或以 `stdio` 模式接入本地 MCP 客户端。

---

## 一、接入 Gemini 网页版自定义 MCP（推荐）

`nexus-mcp` 默认的**入口门禁**（`ingressMode: "google"`）专为 Gemini 优化，开箱即放行 Google 官方来源并屏蔽其他公网扫描。

### 首次配对

1. 打开本地面板 `http://127.0.0.1:8788`。
2. 在 **「连接信息」** 卡中点击 **「复制地址+令牌」**（或分别复制「云端要填的 MCP 地址」与「令牌」）。
   - 地址格式为 `https://<你的公网域名>/mcp`。
3. 打开 Gemini 网页版 → 进入 **设置 → 应用连接器 / 自定义 MCP** → 添加新的自定义 MCP 连接器，填入上述 MCP 地址并保存。
4. 浏览器会自动跳转到本服务的 OAuth **授权页**：
   - 粘贴刚才复制的本地**令牌**并点击批准。
5. 跳回 Gemini 后，确认连接器列表出现 9 个内置工具（`read`、`write`、`edit`、`bash`、`glob`、`grep`、`job_start`、`job_output`、`job_kill`）以及你已启用的**上游 MCP** 工具，即接入成功。

> **增删直出上游 MCP 后的刷新提示**：Gemini 网页版会快照锁定连接器的工具列表，不会自动响应服务端推送的 `notifications/tools/list_changed`。在**面板**或 `config.json` 中增删、启停或修改直出**上游 MCP** 工具后，请前往 Gemini 连接器设置手动点击 **`Sync schema`** 同步最新工具表。

### 首次授权后的「配对锁」机制

首个连接器授权完成后，系统会自动开启**配对锁**（公网访问 `/oauth/register` 与 `/oauth/authorize` 会返回 404 隐身拒绝，已配对连接器的正常使用和刷新令牌不受影响）。

如果你以后需要**重新配对或添加第二个连接器**：
1. 在面板「连接信息」卡点击 **「开放配对 5 分钟」**。
2. 在 5 分钟窗口期内完成新连接器的 OAuth 授权。
3. 完成后可点击 **「立即锁定」**（或等待 5 分钟自动上锁）。
4. 如怀疑凭证泄露，点击 **「吊销全部授权」** 可立刻作废所有已签发令牌，并在需要时同步修改 `config.json` 中的 `token`。

---

## 二、接入 ChatGPT 连接器或其他支持自定义请求头的云端连接器

ChatGPT 连接器或其他非 Google 云端连接器支持直接携带静态 `Authorization: Bearer <令牌>` 请求头，但**必须先调整入口门禁**：

1. 打开本地面板 `http://127.0.0.1:8788`。
2. 向下滚动到 **「快捷设置」** 卡，找到 **「入口门禁 ingressMode」**，从 `google` 改为 **`any`**，点击 **「保存快捷设置」**（免重启即时生效）。
3. 回到 **「连接信息」** 卡，复制 MCP 地址（`https://<你的公网域名>/mcp`）和**令牌**。
4. 在目标连接器的自定义 MCP 配置中：
   - **Server URL**：填写 `https://<你的公网域名>/mcp`
   - **鉴权方式**：选择 Bearer Token（或自定义请求头 `Authorization: Bearer <你的令牌>`）；如果该连接器走 OAuth 流程，同样按「开放配对 5 分钟 → 授权页输入令牌」完成。

> **安全提醒**：切到 `any` 模式后，请务必确保 `config.json` 中的 `token` 是强随机字符串（默认首次启动已自动生成），绝不要把 `token` 设为空字符串配合公网隧道使用。
>
> **增删直出上游 MCP 后的刷新提示**：ChatGPT 连接器同样不会自动刷新服务端变更的工具列表；在**面板**或 `config.json` 增删、修改直出**上游 MCP** 后，请前往 ChatGPT 连接器设置手动点击 **`Refresh`**。

---

## 三、接入本地 MCP 客户端（`stdio` 模式）

如果你要在本机的桌面客户端（例如本地 IDE 或命令行 MCP 宿主）直接调用 `nexus-mcp`，无需开启任何公网隧道，直接以 `stdio` 模式启动即可：

- **Windows**：`nexus-server.exe --stdio`
- **macOS**：`"/Users/<用户名>/Applications/Nexus MCP.app/Contents/MacOS/nexus-server" --stdio`

说明：
- 传入 `--stdio` 参数会无视 `config.json` 中的 `transport: "http"` 强制走 `stdio`。
- 如需为某个本地客户端单独指定**沙箱根**，可在客户端的 MCP 启动环境变量中传入 `NEXUS_MCP_ROOT=/path/to/dir` 或 `NEXUS_MCP_CONFIG=/path/to/config.json`。
- `stdio` 模式同样会聚合已启用的 HTTP **上游 MCP**；因没有活跃公网**隧道**，内置 `read` 读取位图/PDF 时不会生成**临时媒体链**（会返回可读提示），**上游 MCP** 返回的 `ImageContent` 则直接原样透传。
