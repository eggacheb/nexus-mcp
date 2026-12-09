# Cloudflare 命名隧道配置教程

如果你拥有一个自己的域名，并希望获得**永久固定地址、无流量/请求上限、支持异常 10 秒自动拉回（隧道守护）**的公网接入方案，推荐使用 Cloudflare **命名隧道**（Cloudflare 官方称 Locally-managed Cloudflare Tunnel）。

> **重要说明**：当前版本的 `nexus-mcp` 仅托管 **CLI 本地配置型**命名隧道（启动命令为 `cloudflared --config <configPath> tunnel run`），**不支持**在 Cloudflare Zero Trust 网页后台直接复制 `--token` 的远程托管隧道。请按本文的 CLI 步骤完成一次性配置。

---

## 前置条件

1. 一个已注册的域名（例如 `example.com`），并且其 DNS 已经托管在免费的 [Cloudflare](https://dash.cloudflare.com/) 账号下（域名注册商的 NS 已指向 Cloudflare）。
2. 本机已安装并至少启动过一次 `nexus-mcp`（默认监听 `http://127.0.0.1:8787`，面板位于 `http://127.0.0.1:8788`）。

---

## 第一步：安装 `cloudflared`

### Windows

推荐使用 `winget` 安装（默认安装路径正好与 `nexus-mcp` 内置默认路径一致）：

```powershell
winget install --id Cloudflare.cloudflared -e
```

安装完成后**重新打开一个终端**，运行以下命令确认可用：

```powershell
cloudflared --version
```

> 默认路径检查：`nexus-mcp` 在 Windows 上默认查找 `C:\Program Files (x86)\cloudflared\cloudflared.exe`。如果你是用 Scoop、Chocolatey 或手动下载安装到其他目录（例如 `C:\Program Files\cloudflared\cloudflared.exe`），记住实际路径，第五步填进 `config.json` 的 `tunnel.cloudflaredPath` 即可。

### macOS (Apple Silicon)

推荐使用 Homebrew 安装：

```sh
brew install cloudflared
cloudflared --version
```

> `nexus-mcp` 在 macOS 上会自动依次查找 `/opt/homebrew/bin/cloudflared`、`/usr/local/bin/cloudflared`、`PATH` 中的 `cloudflared` 以及内置临时隧道缓存目录，通常无需手动填写路径。

---

## 第二步：登录 Cloudflare 授权本机

在终端执行：

```sh
cloudflared tunnel login
```

1. 终端会打印一个登录链接并尝试自动打开浏览器。
2. 在浏览器登录 Cloudflare 账号，**选择你要用来绑定隧道的域名**（例如 `example.com`），点击 **Authorize**。
3. 授权成功后，本机用户目录下会生成证书文件：
   - Windows：`%USERPROFILE%\.cloudflared\cert.pem`
   - macOS：`~/.cloudflared/cert.pem`

---

## 第三步：创建命名隧道并绑定子域名

下面假设你要给本机分配的子域名是 `nexus.example.com`，隧道名称叫 `nexus-mcp`（可自行替换）：

### 1. 创建隧道

```sh
cloudflared tunnel create nexus-mcp
```

命令执行后会输出类似内容：

```text
Tunnel credentials written to ...\.cloudflared\<TUNNEL_ID>.json
Created tunnel nexus-mcp with id <TUNNEL_ID>
```

请记下这个 **`<TUNNEL_ID>`**（形如 `11111111-2222-3333-4444-555555555555`）以及对应的 `.json` 凭据文件路径。

### 2. 绑定 DNS 路由

```sh
cloudflared tunnel route dns nexus-mcp nexus.example.com
```

这会在 Cloudflare DNS 中自动为 `nexus.example.com` 添加一条指向 `<TUNNEL_ID>.cfargotunnel.com` 的 CNAME 记录（带橙色云朵代理）。

---

## 第四步：编写 `~/.cloudflared/config.yml`

在 `.cloudflared` 目录下新建 `config.yml`：

- Windows：`%USERPROFILE%\.cloudflared\config.yml`
- macOS：`~/.cloudflared/config.yml`

写入以下内容（将 `<TUNNEL_ID>`、`<用户名>` 和 `nexus.example.com` 替换为你自己的值）：

### Windows 示例

```yaml
tunnel: <TUNNEL_ID>
credentials-file: C:\Users\<用户名>\.cloudflared\<TUNNEL_ID>.json

ingress:
  - hostname: nexus.example.com
    service: http://127.0.0.1:8787
  - service: http_status:404
```

### macOS 示例

```yaml
tunnel: <TUNNEL_ID>
credentials-file: /Users/<用户名>/.cloudflared/<TUNNEL_ID>.json

ingress:
  - hostname: nexus.example.com
    service: http://127.0.0.1:8787
  - service: http_status:404
```

> **检查要点**：
> - `service: http://127.0.0.1:8787` 中的端口必须与 `nexus-mcp` 的 `port` 一致（默认 `8787`）。
> - 最后一行 `- service: http_status:404` 是 Cloudflare 要求的必填兜底规则，不能省略。
> - `cloudflared` 默认在 `127.0.0.1:20241` 暴露本地 metrics 端口，面板的隧道**状态灯**依靠它读取就绪连接数，无需额外配置；如果你手动改过 `metrics` 地址，同步修改 `config.json` 中的 `tunnel.metricsPort` 即可。
> - 若所在网络（如运营商宽带、校园网、手机热点 / USB 共享网络）限制或丢弃 UDP `7844`（QUIC），可在 `config.yml` 顶层加一行 `protocol: http2` 强制改走 TCP `7844`，避免日志反复出现 QUIC 超时。

### 可选：先在终端试跑验证

正式交给 `nexus-mcp` 托管前，可以先手动验证一次配置有没有拼写错误：

```sh
cloudflared --config ~/.cloudflared/config.yml tunnel run
```

看到 `Registered tunnel connection` 日志后，按 `Ctrl+C` 停止它即可（**务必先停掉手动试跑的窗口**，再交给面板托管）。

---

## 第五步：在 `nexus-mcp` 中启用命名隧道

### 1. 找到 `config.json`

- **Windows 安装版**：`%LOCALAPPDATA%\Programs\nexus-mcp\config.json`
- **Windows 绿色便携版**：解压目录下的 `config.json`
- **macOS**：`~/Library/Application Support/nexus-mcp/config.json`
- 若设置了环境变量 `NEXUS_MCP_CONFIG`，以该路径为准

### 2. 添加 `tunnel`、`tunnelUrl` 与 `tunnelMode`

用文本编辑器打开 `config.json`，在保留原有 `root`、`token` 等字段的前提下，补上以下字段：

```json
{
  "tunnelMode": "named",
  "tunnelUrl": "https://nexus.example.com",
  "tunnel": {}
}
```

> **为什么必须显式写 `"tunnel": {}`？**  
> 新生成的默认 `config.json` 不含 `tunnel` 段；如果只在面板里填了 `tunnelUrl` 而没有 `"tunnel": {}`，点击启动会提示「未启用隧道管理（config.json 里没有 tunnel 段）」。写上空对象 `{}` 就会启用默认路径与自动守护。

如果 `cloudflared` 或 `config.yml` 不在默认位置，可以展开填写完整路径（Windows 路径中的反斜杠需双写 `\\`）：

```json
{
  "tunnelMode": "named",
  "tunnelUrl": "https://nexus.example.com",
  "tunnel": {
    "cloudflaredPath": "C:\\Program Files\\cloudflared\\cloudflared.exe",
    "configPath": "C:\\Users\\<用户名>\\.cloudflared\\config.yml",
    "autoStart": true,
    "autoRestart": true,
    "metricsPort": 20241
  }
}
```

保存后，在面板 `http://127.0.0.1:8788` 顶部点击 **「重载配置」**（或从托盘右键点击 **「退出（同时停止服务与隧道）」** 后重新启动程序；注：托盘「重启 MCP 服务」不会重载 `config.json`）。

---

## 第六步：在面板启动并验证

1. 打开面板 `http://127.0.0.1:8788`。
2. 在 **「隧道」** 卡确认公网接入渠道已选中 **「Cloudflare 命名隧道（自有固定域名）」**，首次重载配置后点击一次 **「启动隧道」**（之后每次冷启动程序时，若 `autoStart` 为默认 `true`，会自动拉起隧道）。
3. 观察顶部三盏**状态灯**：
   - **执行器**：绿灯
   - **MCP 服务**：绿灯
   - **隧道**：几秒内由黄转绿（代表 `127.0.0.1:20241/ready` 已有就绪边缘连接）
4. 点击 **「检测可达性」**，看到返回 HTTP `200` 及往返耗时即表示公网链路完全打通。

> **关于开机自启与守护**：不需要额外执行 `cloudflared service install` 或写 Windows 计划任务 / VBS 脚本。只要在**托盘宿主**右键菜单勾选 **「开机自启」**，并保持 `tunnel.autoStart` 和 `tunnel.autoRestart` 为默认开启，开机后 `nexus-mcp` 会静默拉起命名隧道，异常退出后 10 秒自动拉回，且在面板点击「停止隧道」或托盘点击 **「退出（同时停止服务与隧道）」** 时能干净停住。

---

## 下一步

公网地址就绪后，前往 **[接入云端 AI（Gemini / ChatGPT）](./client-setup.md)** 完成连接器授权。如遇到 `error code: 1033`、状态灯异常或代理干扰，请查阅 **[常见排障手册](./troubleshooting.md)**。
