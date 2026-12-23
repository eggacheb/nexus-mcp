# 配置参考与命令闸门

`nexus-mcp` 的配置优先级固定为：**环境变量 > 数据目录的 `config.json` > 内置默认**。

v2 完全向后兼容 v0.7 的 `config.json` 与 `oauth-store.json`：未知字段在保存时自动保留，既有**连接器**与**命名隧道**升级后无需重配。

## 默认数据目录位置

| 平台与运行方式 | `config.json` 位置 | 默认沙箱根（未配 `root` 时） |
|---|---|---|
| Windows 安装版 | `%LOCALAPPDATA%\Programs\nexus-mcp\config.json` | 同目录下的 `workspace/` |
| Windows 绿色便携版 / 无头包 | 解压目录下的 `config.json`（或由 `--config` / `NEXUS_MCP_CONFIG` 指定） | 同目录下的 `workspace/` |
| macOS 打包版（`.app`） | `~/Library/Application Support/nexus-mcp/config.json` | 同目录下的 `workspace/` |
| Linux 无头包 | 解压目录下的 `config.json`（或由 `--config` / `NEXUS_MCP_CONFIG` 指定） | 同目录下的 `workspace/` |
| 源码隔离试跑 | 由 `npm run dev:isolated` 生成的临时目录 | 同临时目录下的 `workspace/` |

> 桌面端**面板**中的设置保存后会原子写回 `config.json`；如果你手动编辑了 `config.json`（例如修改 `token`、`remoteAdminToken`、`port` 或 `tunnel` 段），点击桌面端**面板**的 **「重载配置」** 生效（修改 `panelPort` 需彻底退出并重新启动程序）。

---

## 环境变量

| 环境变量 | 对应 `config.json` 字段 | 说明 |
|---|---|---|
| `NEXUS_MCP_CONFIG` | — | 指定配置文件绝对路径，覆盖默认数据目录的 `config.json` |
| `NEXUS_MCP_TOKEN` | `token` | **MCP 令牌**（云端**连接器** Bearer 鉴权与 OAuth **授权页**批准口令） |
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
| `panelPort` | `port + 1`（`8788`） | 本机回环纯 JSON 管理 API 端口（供同机桌面端使用，不提供浏览器网页；`--mode hub` 下关闭） |
| `token` | 首次随机生成 | **MCP 令牌**；非空时静态 Bearer 与 OAuth 2.1 并存。严禁复用于远程管理接口，设为空串仅限纯本机调试 |
| `remoteAdminToken` | 未设置（关闭） | 独立**远程管理令牌**；缺省或留空即关闭非本机经主端口访问 `/api/*`。必须为至少 16 字符且与 `token` 不同的强密钥，否则记错日志并强制按关闭处理 |
| `shell` | `"auto"` | `bash` / `job_*` 使用的 shell：Windows 支持 `"auto"` / `"git-bash"` / `"pwsh"`（不支持 PowerShell 5.1）；macOS / Linux 支持 `"auto"` / `"zsh"` / `"bash"` |
| `ingressMode` | `"google"` | **入口门禁**：`"google"`（仅放行 Google 官方来源与本机回环）或 `"any"`（放行全部来源，供 ChatGPT 等使用）；**面板**支持免重启切换 |
| `toolAnnotationMode` | `"balanced"` | 工具注解模式：`"balanced"`（默认，读查与 `bash` / `target_bind` 免前端确认卡）、`"full"`（全部 11 项内置工具免前端确认卡，交本机沙箱与**审批小窗**把关）或 `"standard"`（仅纯只读工具免确认）；切换后需在云端**连接器**点击 `Sync schema` / `Refresh` |
| `logLevel` | `"info"` | **服务日志**等级：`"debug"` / `"info"` / `"warn"` / `"error"`，按日滚动并自动脱敏 |
| `maxOutputBytes` | `65536`（64 KB） | 单次工具返回的最大字节数（`bash` 超大输出自动落盘并附只读 `job_id` 供 `job_output` 分段回查） |
| `defaultTimeoutMs` | `120000`（120 秒） | `bash` 默认超时，超时自动转入**后台任务**并返回 `job_id` |
| `lanDiscovery` | `true` | 是否开启局域网 UDP 节点发现响应；设为 `false` 可显式关闭（`nexus-server --mode hub` 模式下自动关闭） |
| `historyRetentionDays` | `7` | SQLite `history.db` 历史记录保留天数（`0–3650`，置顶主会话整簇豁免） |
| `logRetentionDays` | `7` | 磁盘服务日志保留天数（`1–365`，活跃日志超 10 MiB 按 UTF-8 行边界原地截断留 2 MiB） |
| `autoArchiveIdleHours` | `24` | 空闲非置顶**会话**自动转入归档的小时数（`0–8760`） |
| `allowedPaths` | `[]` | 本机额外授权的只读/读写目录列表（仅限本机桌面端或手动编辑 `config.json` 修改，远程管理接口严禁写入） |
| `targets` | `{}` | 命名**工作目标**映射表（供 `target_bind` 绑定或工具参数 `target_id` 显式路由，子代理可附 `#<角色名>` 自动归属；远程管理接口严禁修改） |
| `requireTargetBinding` | `false` | 设为 `true` 时禁用 `"default"` 与未绑定回退（禁止访问**默认工作区**），要求通过 `target_bind` 绑定或在 `target_id` 中显式传入已配置的命名**工作目标** |
| `nodes` | `{}` | 已配对远端**工作节点**持久化表（仅保存 `tokenHash` SHA-256 摘要，绝不明文落盘） |
| `publicUrl` | — | 无头部署自定义公网基址（优先于自动推导的隧道地址） |
| `tunnelMode` | 自动推导 | 激活的公网渠道：`"none"` / `"quick"` / `"tailscale"` / `"named"`（省略时有 `tunnel` 段推导为 `"named"`，否则 `"none"`） |
| `tunnelUrl` | — | Cloudflare **命名隧道**固定公网地址（切换其他渠道时不覆盖） |
| `tailscaleUrl` | — | Tailscale Funnel 固定公网地址（由**面板**开启时自动写入） |
| `tunnel` | — | Cloudflare **命名隧道**托管段，配置该对象后才启用启停与**隧道守护** |
| `commandPolicy` | 空 | **命令闸门**配置（**白名单** / **黑名单** / 自定义 `ask` / 未命中策略与内置审批开关） |
| `upstreams` | `{}` | Streamable HTTP **上游 MCP** 映射表（键为可读 `upstreamId`，详见 [上游 MCP 指南](./upstream-mcp.md)） |
| `upstreamMedia` | `{ maxImageMb: 20, maxTotalMb: 128, maxTextKb: 64 }` | **上游 MCP** 返回图片转内存型**临时媒体链**（`Buffer` 池 64 条上限，与 `File` 池 128 条独立隔离）的单张与总内存上限（MiB），以及原始文本截断上限（KiB） |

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

- `cloudflaredPath`：可省略。Windows 默认 `C:\Program Files (x86)\cloudflared\cloudflared.exe`，macOS / Linux 自动查找 Homebrew 与 `PATH`。
- `configPath`：可省略。默认 `~/.cloudflared/config.yml`。
- `autoStart`：默认 `true`，服务启动时自动拉起**命名隧道**。
- `autoRestart`：默认 `true`，开启**隧道守护**（异常退出按 10 秒起步、上限 60 秒递增退避自动拉回；手动停止不触发守护）。
- `metricsPort`：默认 `20241`，供**面板**隧道**状态灯**读取 `127.0.0.1:<port>/ready`（受管拉起时若默认端口已被同机其他进程占用会自动顺延分配空闲端口并写入 `--metrics`，外部进程则按 PID 核验实际监听端口，防止串读无关实例状态）。

### `upstreams` 与 `upstreamMedia` 详细字段

`upstreams` 是以 `upstreamId` 为键的 JSON 对象映射，每个 `upstreamId` 须匹配 `^[a-zA-Z0-9_-]{1,32}$`：

| 字段 | 必填 | 默认值 | 校验规则与说明 |
|---|---|---|---|
| `upstreams.<id>.url` | 是 | — | 非空合法 URL；仅允许 `https://` 或严格匹配的本机回环 `http://127.0.0.1` / `http://localhost` / `http://[::1]`；禁止 URL 内嵌凭据（`username`/`password`）；运行时固定禁用 HTTP 30x 自动重定向 |
| `upstreams.<id>.enabled` | 否 | `true` | 布尔值；设为 `false` 时不建连、暴露工具数为 `0` 并拦截全部调用 |
| `upstreams.<id>.transport` | 否 | `"streamable-http"` | v2 仅支持 `"streamable-http"`；旧配置若残留 `"sse"` 在启动时告警跳过，**面板**新增/修改时返回 `400` 拒绝 |
| `upstreams.<id>.headers` | 否 | — | 静态请求头对象；头名须为合法 HTTP token 且按小写去重；头值仅允许可打印 ASCII 与 `\t`（禁控制字符）；禁止覆盖协议保留头（`host`、`content-length`、`transfer-encoding`、`connection`、`content-type`、`accept`、`mcp-session-id`、`mcp-protocol-version`、`last-event-id`）；单上游最多 `32` 个头、单头名 ≤ `256` 字节、单头值 ≤ `4096` 字节、头总计 ≤ `16 KiB` |
| `upstreams.<id>.timeoutMs` | 否 | 沿用 `defaultTimeoutMs` | 正整数（毫秒），控制该上游单次工具调用超时 |
| `upstreams.<id>.prefix` | 否 | 沿用 `upstreamId` | 可选字符串；显式 `""` 表示免前缀；非空时上限 `24` 字符，非 `[a-zA-Z0-9_-]` 字符清洗为 `_` |
| `upstreams.<id>.descriptionHint` | 否 | — | 可选运行边界提示字符串；`trim` 后长度 ≤ `200` 字符，聚合暴露时拼接在工具描述末尾 |
| `upstreams.<id>.allow` | 否 | 不限制 | 字符串数组；按上游原始工具名匹配的大小写敏感 `*` 通配白名单（省略或空数组 `[]` 均不限制） |
| `upstreams.<id>.deny` | 否 | — | 字符串数组；按上游原始工具名匹配的大小写敏感 `*` 通配黑名单，**优先级高于 `allow`**；在 `tools/list` 和 `tools/call` 双向生效 |
| `upstreamMedia.maxImageMb` | 否 | `20` | 整数，允许范围 `1..40`（MiB） |
| `upstreamMedia.maxTotalMb` | 否 | `128` | 整数，允许范围 `1..512`（MiB），须满足 `maxTotalMb >= maxImageMb` |
| `upstreamMedia.maxTextKb` | 否 | `64` | 整数，允许范围 `4..1024`（KiB），单次**上游 MCP** 原始文本返回头尾截断上限（全模式生效） |

---

## 命令闸门（`commandPolicy`）与审批小窗

`bash` 与 `job_start` 的每条命令在创建进程前都会经过**命令闸门**（`crates/executor/src/command_policy/`）。复合命令、嵌套 Shell 包装（`sh -c`、`bash -lc`、`cmd /c`、`pwsh -Command`）、PowerShell 7 常规标量变量赋值（`$dir = ...`、`${dir} = ...`）、`@(...)` 数组子表达式及无调用运算符的插值回显会递归静态拆解，POSIX heredoc（`<< 'EOF'` / `<<EOF` / `<<-EOF`）会区分字面量与未引用展开内容分别检查；**任一子命令被拒则整条命令拒绝**，动态命令名或不可解析的复杂嵌套默认拒绝（fail-closed）。

判定顺序固定为六层（全命令段扫描，遵循 `Deny > Ask > Allow`，不会在首条审批项处短路漏检后续拒绝项）：

1. **内置危险表**（无条件生效，无法关闭）：直接拦截 `format`、`diskpart`、`reg delete`、混淆动态调用（如 `& $cmd`、`` i`e`x ``）等高破坏性操作。
2. **黑名单** `commandPolicy.deny`：通配模式数组，任一子命令命中即硬拒绝。
3. **白名单** `commandPolicy.allow`：通配模式数组；非空且 `onUnmatched` 为 `"deny"`（默认）时，未命中的子命令在进入任何审批前直接硬拒绝（PowerShell 纯字面量与已过审内嵌子表达式的变量回显直接兼容放行）。
4. **自定义审批规则** `commandPolicy.ask`：通配模式数组，命中的子命令挂起并触发置顶**审批小窗**确认。
5. **不可静态审计强制审批项与内置审批表**：嵌套动态 Shell、PowerShell 未加引号 `.NET` 静态成员访问（`[Type]::Member`）以及可执行搜索路径环境变量改写（`$env:PATH` / `PATHEXT` / `PSModulePath`）始终强制触发置顶**审批小窗**（不受 `builtinAskEnabled` 开关关闭影响）；**内置审批表**（`builtinAskEnabled` 默认 `true`）对递归或通配批量删除（如 `rm -rf`、`Remove-Item -Recurse`）、越界删除、`git reset --hard`、`git push --force` 等触发**审批小窗**（**沙箱根**内精确字面量单常规文件删除直接放行；待审队列上限 **20 条**，满队时第 21 条直接拒绝并返回提示）。
6. **其余放行**。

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

> 也可以直接在桌面端**面板**里逐行填写**白名单**与**黑名单**，保存后对下一次 `bash` / `job_start` 调用立即生效。**命令闸门**不替代路径沙箱：任何越出**沙箱根**与授权目录的文件读写都会被**执行层**直接拒绝。

完整配置解析与校验规则以源码 [`crates/hub/src/config/normalize.rs`](../../crates/hub/src/config/normalize.rs) 为准。
