# 常见排障手册

先从面板 `http://127.0.0.1:8788` 顶部的三盏**状态灯**定位问题在哪一层，再对照下方症状处理。

---

## 一、先看面板三盏状态灯

面板独立监听 `8788`（停 MCP 服务时面板不掉线），顶部三盏灯分别代表：

1. **执行器**：Rust 执行层是否就绪。
2. **MCP 服务**：本地 `127.0.0.1:8787` 协议层是否在运行。
3. **隧道**：公网通道健康状态。

### 命名隧道状态灯语义

命名隧道状态灯**只读本机信号**（`GET http://127.0.0.1:20241/ready` 返回的 `readyConnections`），**不依赖公网往返**，避免代理抖动导致状态灯反复闪红：

| 状态灯 | 含义 | 排查动作 |
|---|---|---|
| 绿「在线」 | `cloudflared` 正常运行且 `readyConnections > 0`（`/ready` 返回 `200`） | 隧道已连上 Cloudflare 边缘；若云端仍连不上，点「检测可达性」排查 DNS 或门禁 |
| 黄「连接中」 | 进程在跑，但 `readyConnections` 为 `0`（`/ready` 返回 `503`） | 正在建连，或本机网络/防火墙阻断了 Cloudflare 边缘连接（优先检查 UDP `7844` / QUIC 是否受限） |
| 黄「运行中」 | 进程在跑，但本地 `20241` metrics 端口探不到 | 多为外部手动拉起或修改了 `metricsPort`；探不到不等于不通，可点「检测可达性」实测 |
| 黄「不可用」 | `cloudflaredPath` 或 `configPath` 文件不存在 | 核对 `config.json` 中 `tunnel` 段的路径配置 |
| 黄「未启用管理」 | `config.json` 没有 `tunnel` 段（只填了 `tunnelUrl`） | 在 `config.json` 补上 `"tunnel": {}` 后点「重载配置」 |
| 红「离线」 | `cloudflared` 进程未运行（卡片下方附退出码与日志尾行） | 查看卡片下方 `tunnel.log` 尾行报错 |

> 手动点击 **「检测可达性」** 会向 `https://<你的公网域名>/health` 发起一次真实 HTTP 请求（8 秒超时），只显示结果与耗时，**不改变状态灯颜色**。

---

## 二、按症状快速排查

### 1. 命名隧道报错「未启用隧道管理（config.json 里没有 tunnel 段）」

- **原因**：默认生成的 `config.json` 不包含 `tunnel` 字段，仅在面板填 `tunnelUrl` 不会自动创建该段。
- **解决**：打开 `config.json`，补上 `"tunnel": {}`（或填写自定义路径），保存后在面板点 **「重载配置」**。详见 [Cloudflare 命名隧道配置教程](./cloudflare-named-tunnel.md)。

### 2. 访问公网地址报 Cloudflare `HTTP 530` / `error code: 1033`

- **原因**：DNS 已指向 Cloudflare，但本机 `cloudflared` 没跑，或没成功连上 Cloudflare 边缘。如果 `tunnel.log` 反复出现 `failed to dial to edge with quic: timeout: no recent network activity`，通常是当前网络（运营商宽带、校园网、手机热点或 USB 共享网络等）丢弃或阻断了默认的 UDP `7844`（QUIC）流量，且 `cloudflared` 默认不走 `HTTP_PROXY` / `HTTPS_PROXY` 环境变量。
- **解决**：
  1. 看面板隧道状态灯：红灯查看 `tunnel.log` 尾行；黄灯「连接中」且日志报 QUIC 超时，优先在 `~/.cloudflared/config.yml` 顶层加上 `protocol: http2`（与 `tunnel:`、`ingress:` 同级），保存后在面板重启隧道，改走 TCP `7844`。
  2. 检查 `~/.cloudflared/config.yml` 中的 `tunnel:` UUID 和 `credentials-file:` 路径是否完全正确。
  3. 检查本机防火墙或代理规则是否拦截了 `cloudflared` 出网。

### 3. 本机开了系统代理，点「检测可达性」超时但云端其实能连

- **原因**：`nexus-mcp` 开启了 `NODE_USE_ENV_PROXY=1`，面板「检测可达性」会跟随系统代理（`HTTPS_PROXY` / `ALL_PROXY`）发公网请求。如果系统代理软件异常或断连，面板侧探测会失败，但 `cloudflared` 隧道本身可能仍然在线。
- **解决**：先看面板隧道状态灯（绿灯代表隧道连着 Cloudflare 边缘），再检查系统代理状态，或直接用已配对的云端**连接器**实测工具调用；若当前 `ingressMode` 为 `any`，也可以用手机流量在浏览器打开 `https://<你的公网域名>/health` 确认返回 `{"ok":true}`（注意：默认 `ingressMode: "google"` 下，手机浏览器直访公网 `/health` 会被入口门禁拦截并返回 404，属正常防护行为）。

### 4. 访问 `/oauth/authorize` 或连接器报 `404`

最常见有两个原因（均为主动安全防护的隐身 404）：

- **配对锁已上锁**：首个连接器授权完成后，**配对锁**会自动开启。需要添加新连接器或重新授权时，先在面板「连接信息」卡点击 **「开放配对 5 分钟」**，再重试授权。
- **入口门禁拦住了非 Google 连接器**：默认 `ingressMode` 为 `google`，只放行 Google 官方来源与本机回环。如果你接入的是 **ChatGPT 连接器**或其他非 Google 云端连接器，先在面板「快捷设置」将 `ingressMode` 切到 **`any`** 并保存。

### 5. MCP 服务起不来（端口 `8787` 被占用）

- **原因**：本机已有旧版服务、残留实例或其他程序占用了 `8787` 端口。
- **解决**：
  - 确认没有同时运行两个 `nexus-mcp` 实例（检查右下角系统托盘 / macOS 菜单栏）。
  - Windows 可用 `netstat -ano | findstr :8787`、macOS 可用 `lsof -i :8787` 查出占用进程；或在 `config.json` 中改用其他 `port`（注意同步更新 `~/.cloudflared/config.yml` 中的端口）。

### 6. Windows SmartScreen 或 macOS Gatekeeper 拦截安装/启动

- **Windows**：当前安装包未购买商业代码签名证书，SmartScreen 首次弹窗时点击 **「更多信息 → 仍要运行」** 即可。可对照 Release 页面的 `SHA256SUMS.txt` 核验文件完整性。
- **macOS**：若通过浏览器手动下载 `.zip` 触发隔离提示，在终端执行一次：
  ```sh
  xattr -dr com.apple.quarantine "$HOME/Applications/Nexus MCP.app"
  ```
  或改用 README 中的一键终端安装脚本（不触发浏览器隔离属性）。

### 7. Windows 上 `bash` / `job_start` 提示找不到 shell

- **原因**：Windows 侧 `bash` 与后台任务需要 [Git for Windows](https://git-scm.com/download/win)（默认使用 Git Bash）或 PowerShell 7（`pwsh`），不支持系统自带的 Windows PowerShell 5.1。
- **解决**：安装 Git for Windows 后重启 `nexus-mcp`；若只装了 PowerShell 7，在面板「快捷设置」将 `shell` 改为 `pwsh` 并保存。

### 8. 上游 MCP 离线、超时、进入熔断（`open` / `degraded`）或工具返回错误前缀

- **现象**：面板「上游 MCP」卡片显示某条上游为 `degraded` 或 `open`，该上游工具暂时不可用，但内置 9 工具与其他健康上游仍正常；或云端模型调用上游工具时收到分类错误前缀。
- **三类上游错误语义**：
  1. **MCP `-32602` 参数错误（无代理前缀）**：原样保留脱敏后的上游参数校验错误，**不触发熔断**，模型修正参数后可直接重调。
  2. **`[上游不可用｜请勿重复重试]`**：对应服务已停止、上游已禁用、被 `allow` / `deny` 规则拒绝、上游已进入 `open` 熔断态或返回 `401` / `403` 鉴权失败等不可自愈故障，模型应直接告知用户检查上游配置或服务，而非盲目重试。
  3. **`[上游瞬时故障｜可重试一次]`**：对应超时、临时断连或上游瞬时异常，模型最多可重试一次；连续失败 3 次后将进入 `open` 熔断态（冷却 30 秒后放行单个试探请求）。
- **常见诱因与解决**：确认上游进程存活、鉴权请求头有效且端点地址无 30x 跳转（上游传输固定禁用 30x 自动重定向），必要时调大该上游的 `timeoutMs`，待修复后在面板「上游 MCP」卡片点击 **「刷新」**（冷却结束后也会自动试探恢复）。

### 9. 上游工具名被截断、带 6 位哈希或未出现在工具列表中

- **原因**：
  1. **48 字符截断**：为兼容云端**连接器**的 64 字符工具名上限，**协议层**会将超过 48 字符的暴露名截断并追加 `_` + 6 位确定性短哈希，同时将非 `[a-zA-Z0-9_-]` 字符清洗为 `_`。
  2. **撞名跳过**：内置 9 工具优先级最高；若上游工具在清洗或截断后与内置 9 工具或先加载的上游工具重名，该工具会被跳过并在**服务日志**记录 `warn`。
  3. **过滤规则命中**：检查该上游的 `allow` / `deny` 配置（`deny` 优先于 `allow`，按上游原始工具名大小写敏感匹配）。
  4. **云端未重新同步**：Gemini 网页版与 ChatGPT 不会自动响应 `notifications/tools/list_changed`。
- **解决**：为直连上游设置简短的 `prefix`；接入 `mcphub` 单服路由且设 `prefix: ""` 时避免与内置 9 工具同名；在面板查看**服务日志**中的 `warn` 提示，并在云端连接器手动点击 **`Sync schema`**（Gemini）或 **`Refresh`**（ChatGPT）。

### 10. 上游图片未生成临时媒体链或提示超过上限

- **原因**：
  1. 仅在存在活跃公网**隧道**且返回内容为合法光栅图片（PNG / JPEG / WebP / GIF，经字节魔数校验）时才生成内存型**临时媒体链**；无隧道、`--stdio` 模式或非光栅格式（如 `image/svg+xml`）会原样透传。
  2. 单张图片超过 `upstreamMedia.maxImageMb`（默认 `20 MiB`，最高 `40 MiB`）或超过 `upstreamMedia.maxTotalMb`（默认 `128 MiB`，最高 `512 MiB`）时，仅该张图片降级为文本提示。
- **解决**：确认公网**隧道**在线；若上游截图较大，可在面板「上游 MCP」卡片中适当调高单张与总内存上限并保存（免重启即时生效）。

### 11. 接入 `mcphub` 时报 `401` 或鉴权失败

- **原因**：`mcphub` 的 `/mcp` 端点默认开启 Bearer 鉴权；若只打开了 **Skip Authentication**，该开关仅免除 Web 管理界面登录，**不会**关闭 MCP 端点鉴权。
- **解决**：推荐在 `mcphub` 的 **Keys** 页面生成 Key，并在 `nexus-mcp` 该上游的 `headers` 中配置 `Authorization: Bearer <Key>`；若仅在可信本机回环免鉴权，须在 `mcphub` 的 **Keys** 页面关闭 **Enable Bearer Authentication**。

---

## 三、查看服务日志与诊断接口

需要进一步定位问题时，可在面板底部查看实时**服务日志**（支持按等级着色与筛选），或通过本机接口排查：

- `GET http://127.0.0.1:8787/health` — 服务存活与运行指纹（`{ version, buildId, startedAt, pid }`）
- `GET http://127.0.0.1:8788/api/status` — 执行器、MCP 服务与隧道完整状态
- `GET http://127.0.0.1:8788/api/logs?level=&limit=&q=` — 查询最近 1000 行脱敏服务日志（默认末尾 200 行）；排查**上游 MCP** 工具调用时，可按 `tool.start`（需 `logLevel: "debug"`）、`tool.ok`、`tool.err` 或 `upstream=<上游ID>` 关键字检索
- `GET http://127.0.0.1:8788/api/hotswap` — 查看最近一次本机热切换结果

日志文件位于数据目录下的 `logs/` 目录，也可从**托盘宿主**右键菜单直接点击 **「打开日志目录」**。
