# 配置参考与命令闸门

`nexus-mcp` 的配置优先级固定为：**环境变量 > 数据目录的 `config.json` > 内置默认**。

## 默认数据目录位置

| 平台与运行方式 | `config.json` 位置 | 默认沙箱根（未配 `root` 时） |
|---|---|---|
| Windows 安装版 | `%LOCALAPPDATA%\Programs\nexus-mcp\config.json` | 同目录下的 `workspace/` |
| Windows 绿色便携版 | 解压目录下的 `config.json` | 同目录下的 `workspace/` |
| macOS 打包版 | `~/Library/Application Support/nexus-mcp/config.json` | 同目录下的 `workspace/` |
| 源码开发态 | 仓库根目录 `config.json` | 进程启动目录（`cwd`） |

> 面板里的「根目录」与「快捷设置」保存后会直接写回 `config.json`；如果你手动编辑了 `config.json`（例如修改 `token`、`port` 或 `tunnel` 段），点击面板顶部的 **「重载配置」** 生效（修改 `panelPort` 需彻底退出并重新启动程序；托盘「重启 MCP 服务」不会重载 `config.json`）。

---

## 环境变量

| 环境变量 | 对应 `config.json` 字段 | 说明 |
|---|---|---|
| `NEXUS_MCP_CONFIG` | — | 指定配置文件绝对路径，覆盖默认数据目录的 `config.json` |
| `NEXUS_MCP_TOKEN` | `token` | Bearer 令牌与 OAuth 授权页批准口令 |
| `NEXUS_MCP_ROOT` | `root` | **沙箱根**绝对路径，越界访问一律报错 |
| `NEXUS_MCP_PORT` | `port` | MCP 服务监听端口（仅 `127.0.0.1`），`panelPort` 未配时自动取 `port + 1` |
| `NEXUS_MCP_LOG_LEVEL` | `logLevel` | 覆盖**服务日志**输出等级（`debug` / `info` / `warn` / `error`） |
| `NEXUS_MCP_LOG_DIR` | — | 指定**服务日志**存放目录，默认落在数据目录的 `logs/` |

---

## `config.json` 字段一览

| 字段 | 默认值 | 说明 |
|---|---|---|
| `root` | `<数据目录>/workspace` | **沙箱根**唯一允许访问的目录，所有相对路径按它解析，越界直接拒绝 |
| `transport` | `"http"` | `"http"` 给云端 AI，`"stdio"` 给本机客户端（命令行 `--stdio` 可强制覆盖） |
| `port` | `8787` | MCP HTTP 服务监听端口（仅绑定 `127.0.0.1`） |
| `panelPort` | `port + 1`（`8788`） | 本地**面板**独立端口，停 MCP 服务时面板不掉线 |
| `token` | 首次随机生成 | 鉴权令牌；非空时静态 Bearer 与 OAuth 2.1 并存。设为空串仅限纯本机调试，严禁配合公网隧道 |
| `shell` | `"auto"` | `bash` / `job_*` 使用的 shell：Windows 支持 `"auto"` / `"git-bash"` / `"pwsh"`（不支持 PowerShell 5.1）；macOS 支持 `"auto"` / `"zsh"` / `"bash"` |
| `ingressMode` | `"google"` | **入口门禁**：`"google"`（仅放行 Google 官方来源与本机回环）或 `"any"`（放行全部来源，供 ChatGPT 等使用）；面板支持免重启热切换 |
| `logLevel` | `"info"` | **服务日志**等级：`"debug"` / `"info"` / `"warn"` / `"error"`，按日滚动并自动脱敏；面板支持免重启热切换 |
| `maxOutputBytes` | `65536`（64 KB） | 单次工具返回的最大字节数（`bash` 超大输出会自动落盘并附只读 `job_id` 供 `job_output` 分段回查） |
| `defaultTimeoutMs` | `45000`（45 秒） | `bash` 默认超时，超时自动转入**后台任务**并返回 `job_id` |
| `tunnelMode` | 自动推导 | 激活的公网渠道：`"none"` / `"quick"` / `"tailscale"` / `"named"`（省略时有 `tunnel` 段推导为 `"named"`，否则 `"none"`） |
| `tunnelUrl` | — | Cloudflare **命名隧道**固定公网地址（切换其他渠道时不覆盖） |
| `tailscaleUrl` | — | Tailscale Funnel 固定公网地址（由面板开启时自动写入） |
| `tunnel` | — | Cloudflare 命名隧道托管段，配置该对象后才启用面板启停与守护（详见下节） |
| `commandPolicy` | 空 | **命令闸门**配置（白名单 / 黑名单 / 未命中策略） |
| `upstreams` | 空 | HTTP **上游 MCP** 映射表（键为可读 `upstreamId`，详见下节与 [上游 MCP 指南](./upstream-mcp.md)） |
| `upstreamMedia` | `{ maxImageMb: 20, maxTotalMb: 128, maxTextKb: 64 }` | **上游 MCP** 返回图片转内存型**临时媒体链**的单张与总内存上限（MiB），以及原始文本头尾截断上限（KiB） |

### `tunnel` 段详细字段

```json
{
  "tunnel": {
    "cloudflaredPath": "C:\\Program Files (x86)\\cloudflared\\cloudflared.exe",
    "configPath": "C:\\Users\\<用户名>\\.cloudflared\\config.yml",
    "autoStart": true,
    "autoRestart": true,
    "metricsPort": 20241
  }
}
```

- `cloudflaredPath`：可省略。Windows 默认 `C:\Program Files (x86)\cloudflared\cloudflared.exe`，macOS 自动查找 Homebrew 与 `PATH`。
- `configPath`：可省略。默认 `~/.cloudflared/config.yml`。
- `autoStart`：默认 `true`，服务启动时自动拉起命名隧道。
- `autoRestart`：默认 `true`，开启**隧道守护**（异常退出 10 秒后自动拉回；面板手动点「停止隧道」不会触发重启）。
- `metricsPort`：默认 `20241`，供面板隧道**状态灯**读取 `127.0.0.1:<port>/ready`。

### `upstreams` 与 `upstreamMedia` 详细字段

`upstreams` 是以 `upstreamId` 为键的 JSON 对象映射，每个 `upstreamId` 须匹配 `^[a-zA-Z0-9_-]{1,32}$`：

| 字段 | 必填 | 默认值 | 校验规则与说明 |
|---|---|---|---|
| `upstreams.<id>.url` | 是 | — | 非空合法 URL；仅允许 `https://` 或严格匹配的本机回环 `http://127.0.0.1` / `http://localhost` / `http://[::1]`；禁止 URL 内嵌凭据（`username`/`password`）；运行时固定禁用 HTTP 30x 自动重定向 |
| `upstreams.<id>.enabled` | 否 | `true` | 布尔值；设为 `false` 时不建连、暴露工具数为 `0` 并拦截全部调用 |
| `upstreams.<id>.transport` | 否 | `"streamable-http"` | 仅支持 `"streamable-http"` 或 `"sse"` |
| `upstreams.<id>.headers` | 否 | — | 静态请求头对象（`Record<string, string>`）；头名须为合法 HTTP token 且按小写去重（大小写冲突拒绝）；头值仅允许可打印 ASCII 与 `\t`（禁 `\r`/`\n`/`\0` 及控制字符）；禁止覆盖 9 个协议保留头（`host`、`content-length`、`transfer-encoding`、`connection`、`content-type`、`accept`、`mcp-session-id`、`mcp-protocol-version`、`last-event-id`）；单上游最多 `32` 个头、单头名 ≤ `256` 字节、单头值 ≤ `4096` 字节、头总计 ≤ `16 KiB` |
| `upstreams.<id>.timeoutMs` | 否 | 沿用 `defaultTimeoutMs` | 正整数（毫秒），控制该上游单次工具调用超时 |
| `upstreams.<id>.prefix` | 否 | 沿用 `upstreamId` | 可选字符串；显式 `""` 表示免前缀；非空时上限 `24` 字符，非 `[a-zA-Z0-9_-]` 字符清洗为 `_`（非空输入清洗后为空则拒绝） |
| `upstreams.<id>.descriptionHint` | 否 | — | 可选运行边界提示字符串；`trim` 后长度 ≤ `200` 字符，聚合暴露时与上游来源一并拼接在工具描述末尾（留空或仅空白忽略） |
| `upstreams.<id>.allow` | 否 | 不限制 | 字符串数组；按上游原始工具名匹配的大小写敏感 `*` 通配白名单（省略或空数组 `[]` 均不限制） |
| `upstreams.<id>.deny` | 否 | — | 字符串数组；按上游原始工具名匹配的大小写敏感 `*` 通配黑名单，**优先级高于 `allow`**；与 `allow` 均在 `tools/list` 和 `tools/call` 双向生效 |
| `upstreamMedia.maxImageMb` | 否 | `20` | 整数，允许范围 `1..40`（MiB），单张上游光栅图片转内存型**临时媒体链**的上限 |
| `upstreamMedia.maxTotalMb` | 否 | `128` | 整数，允许范围 `1..512`（MiB），全部内存型**临时媒体链**总预算，须满足 `maxTotalMb >= maxImageMb` |
| `upstreamMedia.maxTextKb` | 否 | `64` | 整数，允许范围 `4..1024`（KiB），单次**上游 MCP** 工具调用原始文本返回的头尾截断上限；全模式生效（含无公网**隧道**与 `--stdio` 模式） |

> **安全边界**：**上游 MCP** 由本机配置显式信任，不受**沙箱根**与**命令闸门**约束。**协议层**绝不将下游 OAuth 访问令牌透传给**上游 MCP**；`headers` 密钥在**面板**中只写不回显，`url` 查询串参数值自动掩码，且在**服务日志**与错误摘要中全程脱敏。

---

## 命令闸门（`commandPolicy`）

`bash` 与 `job_start` 的每条命令在创建进程前都会经过**命令闸门**（`crates/executor/src/command_policy.rs`）。复合命令按子命令逐条拆解，**任一子命令被拒则整条命令拒绝**。

三层判定顺序固定：

1. **内置危险表**（无条件生效，无法关闭）：开箱拦截 `rm -rf`、`format`、`diskpart`、`reg delete`、`cmd /c del /f` / `rd /s /q`、PowerShell `Remove-Item -Force` 等高危破坏命令。
2. **黑名单** `commandPolicy.deny`：通配模式数组，任一子命令命中即拒绝。
3. **白名单** `commandPolicy.allow`：通配模式数组，非空时启用白名单模式；未命中的命令按 `onUnmatched` 处理（默认 `"deny"`）。

### 示例：仅允许常用开发命令，同时禁止强推

```json
{
  "commandPolicy": {
    "allow": ["git *", "npm run *", "cargo *"],
    "deny": ["git push --force*", "git reset --hard*"],
    "onUnmatched": "deny"
  }
}
```

> 也可以直接在面板「快捷设置」里逐行填写白名单与黑名单，保存后对下一次 `bash` / `job_start` 调用立即生效。命令闸门不替代路径沙箱：任何越出**沙箱根**的文件读写都会被执行层直接拒绝。

完整校验规则以源码 [`src/config.ts`](../../src/config.ts) 为准。
