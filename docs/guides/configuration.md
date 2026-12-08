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
