# 常见排障手册

先从 `nexus-mcp` 桌面端**面板**的**状态灯**定位问题在哪一层，再对照下方症状处理。

---

## 一、先看状态灯与端口分工

- **MCP 端口（默认 `127.0.0.1:8787`）**：对外（经**隧道**）提供 `/mcp`、`/health`、`/oauth/*`、`/media/*` 与 `/node/*`。
- **本地管理端口（默认 `127.0.0.1:8788`）**：纯 JSON 管理 API（供同机桌面端携带**本地面板令牌**调用，v2 起不再提供浏览器网页，浏览器直访返回 `404` 属正常行为）。

### 命名隧道状态灯语义

**命名隧道**状态灯**只读归属当前隧道进程的本机信号**（默认 `GET http://127.0.0.1:20241/ready` 返回的 `readyConnections`；若 `20241` 已被同机其他进程占用，受管拉起时会自动顺延空闲 `--metrics` 端口，外部进程则按 PID 核验实际监听端口），**不依赖公网往返**，也不会串读同机其他 `cloudflared` 实例：

| 状态灯 | 含义 | 排查动作 |
|---|---|---|
| 绿「在线」 | `cloudflared` 正常运行且 `readyConnections > 0`（`/ready` 返回 `200`） | 隧道已连上 Cloudflare 边缘；若云端仍连不上，点「探测」排查 DNS 或门禁 |
| 黄「连接中」 | 进程在跑，但 `readyConnections` 为 `0`（`/ready` 返回 `503`） | 正在建连，或本机网络/防火墙阻断了 Cloudflare 边缘连接（优先检查 UDP `7844` / QUIC 是否受限） |
| 黄「运行中」 | 进程在跑，但尚未探到归属该进程的本地 metrics 端口 | 多为外部手动拉起且关闭了 metrics 或尚在绑定端口；探不到不等于不通，可点「探测」实测 |
| 黄「不可用」 | `cloudflaredPath` 或 `configPath` 文件不存在 | 核对 `config.json` 中 `tunnel` 段的路径配置 |
| 黄「未启用管理」 | `config.json` 没有 `tunnel` 段（只填了 `tunnelUrl`） | 在 `config.json` 补上 `"tunnel": {}` 后点「重载配置」 |
| 红「离线」 | `cloudflared` 进程未运行（附退出码与日志尾行） | 查看 `tunnel.log` 尾行报错 |

> 手动点击 **「探测」** 会向 `https://<你的公网域名>/health` 发起一次真实 HTTP 请求（8 秒超时），只显示结果与耗时，**不改变状态灯颜色**。

---

## 二、按症状快速排查

### 1. 命名隧道提示未找到 `config.yml` 或探测提示域名/端口未配置

- **原因**：点击 **「命名隧道」** 时若本机已存在 `~/.cloudflared/config.yml`，程序会自动初始化 `tunnel` 配置；若提示找不到 `config.yml`，说明尚未创建 Cloudflare 命名隧道。若隧道已绿灯在线但点击 **「探测」** 报 DNS 未解析、TLS 握手失败或 `config.yml` 未配置对应域名/端口，说明当前公网域名尚未写入 `config.yml` 或 DNS CNAME 尚未创建。
- **解决**：在接入页填好 **「自定义公网 URL」**（支持裸域名自动补 `https://`）后，直接点击页面提示旁的 **「一键写入配置并配 DNS」**，确认后会自动备份修改 `config.yml`、尝试执行 `cloudflared tunnel route dns` 并重启隧道。详见 [Cloudflare 命名隧道配置教程](./cloudflare-named-tunnel.md)。

### 1.5 临时隧道报错 `quick tunnel provisioning failed with status 429`

- **原因**：Cloudflare 对免账号的 `api.trycloudflare.com` 签发接口按出口 IP 与全局高峰期做严格限流（使用公共代理节点或短时间反复重启更容易触发 `429`），且临时隧道不支持 SSE、单条上限 200 并发在途请求。
- **解决**：可稍后重试或切换干净出口 IP；长期稳定使用建议直接切换至 **Tailscale** 或 **命名隧道**。

### 2. 访问公网地址报 Cloudflare `HTTP 530` / `error code: 1033`

- **原因**：DNS 已指向 Cloudflare，但本机 `cloudflared` 没跑，或没成功连上 Cloudflare 边缘。如果 `tunnel.log` 反复出现 `failed to dial to edge with quic: timeout`，通常是当前网络丢弃或阻断了默认的 UDP `7844`（QUIC）流量，且 `cloudflared` 默认不走 `HTTP_PROXY` / `HTTPS_PROXY`。
- **解决**：
  1. 若日志报 QUIC 超时，优先在 `~/.cloudflared/config.yml` 顶层加上 `protocol: http2`（与 `tunnel:`、`ingress:` 同级），保存后在**面板**重启隧道，改走 TCP `7844`；若本机运营商 IPv6 连 `[2606:4700:*]:7844` 偶发 `i/o timeout`，可再加一行 `edge-ip-version: "4"` 固定走 IPv4 边缘节点。
  2. 检查 `~/.cloudflared/config.yml` 中的 `tunnel:` UUID 和 `credentials-file:` 路径是否完全正确。
  3. 检查本机防火墙或代理规则是否拦截了 `cloudflared` 出网。

### 3. 本机开了系统代理，点「探测」超时但云端其实能连

- **原因**：**主控**出网遵循系统代理环境变量（`HTTP_PROXY` / `HTTPS_PROXY` / `NO_PROXY`），回环地址自动免代理。如果系统代理软件异常或断连，本机侧公网探测会失败，但 `cloudflared` 隧道本身可能仍然在线。
- **解决**：先看**面板**隧道状态灯（绿灯代表隧道连着 Cloudflare 边缘），再检查系统代理状态，或直接用已配对的云端**连接器**实测工具调用；注意默认 `ingressMode: "google"` 下，手机浏览器直访公网 `/health` 会被**入口门禁**拦截并返回 `404`（属正常隐身防护）。

### 4. 访问 `/oauth/authorize`、`/node/knock` 或连接器报 `404`（`Not Found`）

v2 统一通过 `stealth_404_response()` 返回极简 `text/plain` `"Not Found"` 并附带安全响应头，常见触发原因：

- **配对锁已上锁**：首个**连接器**授权完成后，或用户显式点击 **「锁定配对」** / **「吊销全部」** 时（即使当前为 0 个连接器，也会持久化 `pairingLocked: true` 并在重启后保持锁定），**配对锁**会拦截新注册。需要添加新**连接器**或重新授权时，先在桌面端**面板**点击 **「开启配对」**（开放 5 分钟窗口）。
- **入口门禁拦住了非 Google 连接器**：默认 `ingressMode` 为 `google`，只放行 Google 官方来源与本机回环。接入 **ChatGPT 连接器**或其他非 Google 云端连接器前，先将 `ingressMode` 切到 **`any`** 并保存。
- **公网访问局域网免码敲门接口**：`/node/knock` 与 `/node/knock/poll` 仅允许局域网直连，公网来源直接隐身 404 拒绝；跨公网接入**工作节点**请使用一次性 `nxp1_` 配对码。
- **损坏的 `oauth-store.json` 自动降级保锁**：若启动时发现 `oauth-store.json` 损坏，**主控**会自动将其备份为 `oauth-store.json.corrupt.<时间戳>`、保持**配对锁**开启并在**面板**给出恢复告警，避免静默清空或覆盖原始凭据文件。

### 4.5 Gemini 网页版误报「未挂载连接器」、闲置后并发单条 `401` 或写入报 `tool call denied by user`

- **误报未挂载或报 `unknown_tool`**：Gemini Task 模式下第三方连接器工具位于第 2 个延迟工具块，跨轮追问或子代理回调后会退回延迟态。将 [README 第 4 步](../../README.md#第-4-步推荐一键写入-gemini-网页版长期记忆) 的协作记忆提示词发给 Gemini 存入长期记忆，让其先扫全延迟块并调用 `expand_tools` 即可消除误报。
- **闲置超 1 小时后首轮多工具并发偶发单条 `401`**：访问令牌到期瞬间，多个云端工作节点同时请求会触发并发刷新；**主控**已在 `oauth-store.json` 内置 10 分钟持久化哈希刷新宽限期，新令牌生效后直接重试失败的那条调用即可恢复，无需重新配对。
- **写入调用报 `tool call denied by user`**：默认 `balanced` 模式下文件写入需点击网页确认卡片；若后台子代理在此时完成并插入回传通知，网页前端会自动中断挂起的确认卡片。等子代理全部返回后再按单轮单卡串行执行，或在桌面端**面板**将「工具注解模式」切为 `full` 并到 Gemini 连接器设置点击 **`Sync schema`** 免除网页确认卡。

### 5. 远程纯客户端连接报 `401` / `403` 或提示「未开启远程管理」

- **原因**：v2 实施三类令牌物理隔离。
  1. `config.json` 未配置 `remoteAdminToken`，或配置值与 `token`（**MCP 令牌**）相同、或长度不足 16 字符，**主控**会记录错误级**服务日志**并强制关闭远程管理接口。
  2. 远程客户端尝试调用仅限本机的扩权接口（如修改 `root`、`allowedPaths`、`targets`、`token`、`remoteAdminToken` 或打开系统目录选择弹窗），被服务端直接返回 `403`。
- **解决**：在远端 `config.json` 配置至少 16 字符且独立于 `token` 的 `remoteAdminToken` 并重载配置；涉及文件边界与密钥的修改请在远端宿主机本地操作。

### 6. MCP 服务起不来（端口 `8787` 被占用）

- **原因**：本机已有旧版服务、残留实例或其他程序占用了 `8787` 端口。
- **解决**：
  - 确认没有同时运行两个 `nexus-mcp` 或 `nexus-server` 实例（检查系统托盘 / macOS 菜单栏）。
  - Windows 可用 `netstat -ano | findstr :8787`、macOS / Linux 可用 `lsof -i :8787` 查出占用进程；或在 `config.json` 中改用其他 `port`（同步更新 `~/.cloudflared/config.yml`）。

### 7. Windows SmartScreen 或 macOS Gatekeeper 拦截安装/启动

- **Windows**：当前安装包未购买商业代码签名证书，SmartScreen 首次弹窗时点击 **「更多信息 → 仍要运行」** 即可。可对照 Release 页面的 `SHA256SUMS.txt` 核验文件完整性。
- **macOS**：若通过浏览器手动下载 `.zip` 触发隔离提示，在终端执行一次：
  ```sh
  xattr -dr com.apple.quarantine "$HOME/Applications/Nexus MCP.app"
  ```
  或改用 README 中的一键终端安装脚本。

### 8. Windows 上 `bash` / `job_start` 提示找不到 shell，或审批队列提示已满

- **找不到 shell**：Windows 侧 `bash` 与**后台任务**需要 [Git for Windows](https://git-scm.com/download/win)（默认 Git Bash）或 PowerShell 7（`pwsh`），不支持 Windows PowerShell 5.1。安装后重启程序即可。
- **审批队列已满**：高危命令待审队列上限为 **20 条**；若连续积压未处理，第 21 条会直接拒绝。请先在桌面端**面板**或**审批小窗**处理待审项后重试。
- **本机热切换提示已阻断本地回退**：从 MCP 子进程（`nexus-executor` Windows Job Object）执行 `npm run deploy:local` 时，若委托**托盘宿主**失败或返回 `409`/已建连传输异常，脚本会保旧实例原样在线并中止；先核对 `deploy-hotswap.log`，确认未切换时在本机终端执行 `npm run deploy:local -- --reuse-stage` 即可。

### 9. 上游 MCP 离线、进入熔断、工具名截断或旧版 `sse` 被跳过

- **旧版 `sse` 跳过/拒绝**：v2 起不再支持 `transport: "sse"`；启动时遇旧 `sse` 条目会记录告警并跳过，请将上游切换为 Streamable HTTP（`"streamable-http"`）。
- **三类上游错误语义**：
  1. **MCP `-32602` 参数错误**：原样保留脱敏后的上游参数错误，**不触发熔断**。
  2. **`[上游不可用｜请勿重复重试]`**：上游已禁用、被 `allow` / `deny` 拒绝、进入 `open` 熔断或返回 `401` / `403` 鉴权失败，请检查上游存活与静态 `headers`。
  3. **`[上游瞬时故障｜可重试一次]`**：超时或瞬时断连，连续失败进入 `open` 熔断后冷却期满仅放行单个半开探针。
- **48 字符截断与撞名**：超 48 字符工具名保留前 41 字符并拼接 `_` + 6 位短哈希；内置 11 工具优先级最高，撞名上游工具会被跳过并记录 `warn`。修改直出上游后请到云端**连接器**手动点击 **`Sync schema`**（Gemini）或 **`Refresh`**（ChatGPT）。
- **`mcphub` 报 `401`**：`mcphub` 的 `/mcp` 默认开启 Bearer 鉴权，在 **Keys** 页生成 Key 填入 `headers.Authorization`（或本机回环关闭 **Enable Bearer Authentication**）。

### 10. 上游图片未生成临时媒体链或历史库体积较大

- **临时媒体链**：仅在存在活跃公网**隧道**且为合法光栅图片（PNG / JPEG / WebP / GIF）时写入 `Buffer` 池（上限 64 条，默认单张 20 MiB / 总预算 128 MiB，与磁盘 `File` 池 128 条相互隔离）；超限或无隧道时降级提示或原样透传。
- **旧版 `history.db` 磁盘空间回收**：新建库默认开启 `auto_vacuum=INCREMENTAL` 并随 15 分钟巡检自动回收；若从早期版本升级而来且历史库体积较大，可在停止服务后手动用 `sqlite3 history.db "VACUUM;"` 一次性整理空间。

---

## 三、查看服务日志与只读诊断接口

可在桌面端**面板**直接查看实时**服务日志**，或通过本机接口排查：

- `GET http://127.0.0.1:8787/health` — 服务存活与运行指纹（`{ version, buildId, startedAt, pid }`）
- `GET http://127.0.0.1:8788/api/status` — 完整状态（需在请求头携带本机数据目录 `.panel-token` 中的**本地面板令牌**）
- `GET http://127.0.0.1:8788/api/logs?level=&limit=&q=&afterSeq=&sids=` — 查询脱敏**服务日志**（存储于 SQLite `history.db` 的 `service_logs` 表，支持 `afterSeq` 增量游标与 `sids` 会话筛选；需携带**本地面板令牌**）
- `GET http://127.0.0.1:8788/api/hotswap` — 查看最近一次本机**热切换**结果（同上）
- `node scripts/inspect-history.mjs [--chat c_<16hex>] [--job job-N] [--limit N]` — 源码仓库下免令牌只读核查本机 `history.db`（自动按整型 `seq` 倒序、剔除二进制列并脱敏 `session_id`）

运维日志（如 `tunnel.log`、`deploy-hotswap.log`、`last-hotswap.json`）位于数据目录下的 `logs/` 目录，也可从**托盘宿主**右键菜单直接点击 **「打开日志目录」**。
