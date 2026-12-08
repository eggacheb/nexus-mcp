# Tailscale Funnel 配置教程

如果你不想购买域名，又希望拥有一个**长期固定的 HTTPS 地址**（重启进程不会换域名，且无拦截页、无请求数硬上限），推荐使用 **Tailscale Funnel**。

---

## 前置条件

1. 已安装并启动 `nexus-mcp`，能正常打开本地面板 `http://127.0.0.1:8788`。
2. 一个免费的 [Tailscale](https://tailscale.com/) 账号（支持用 Google / GitHub / Apple 账号直接登录）。

---

## 第一步：安装并登录 Tailscale

### Windows

1. 前往 [Tailscale 下载页](https://tailscale.com/download) 下载 Windows 安装包并安装（或使用 `winget install Tailscale.Tailscale`）。
2. 启动 Tailscale，点击系统托盘图标完成账号登录，确保状态为已连接。

### macOS

1. 从 [Tailscale 下载页](https://tailscale.com/download)（App Store 或独立版）安装 Tailscale 并登录。
2. 若使用 Homebrew 安装 CLI 版本，同样确保已执行 `tailscale up` 完成登录。

> `nexus-mcp` 会自动探测 Windows 默认安装路径（`C:\Program Files\Tailscale\tailscale.exe`）、macOS 应用内置路径（`/Applications/Tailscale.app/Contents/MacOS/Tailscale`）、Homebrew 路径以及系统 `PATH`。

---

## 第二步：在面板一键切换为 Tailscale Funnel

1. 打开面板 `http://127.0.0.1:8788`。
2. 在 **「隧道」** 卡的「公网接入渠道」下拉框中选择 **「Tailscale Funnel（免买域名固定地址）」**。
3. 点击 **「切换渠道」**（切换时会自动尝试启动 Tailscale Funnel；若需手动拉起或重试，再点 **「启动隧道」**）。

---

## 第三步：首次使用在 Tailscale 后台启用 Funnel

如果你的 Tailscale 账号是**第一次**使用 Funnel 功能，Tailscale 不会直接放行，而是要求你在网页后台点一次启用：

1. 此时面板「隧道」卡下方会出现提示链接 **「去 Tailscale 后台点一下启用 Funnel（完成后再点「启动隧道」）」**。
2. 点击该链接，在打开的 Tailscale 管理页点击 **Enable Funnel**（如页面同时提示开启 HTTPS Certificates / MagicDNS，按页面引导一并点启用即可）。
3. 启用后回到面板，再次点击 **「启动隧道」**。

---

## 第四步：验证固定域名

开启成功后：

1. 面板会自动获取并把你的固定公网地址（形如 `https://<机名>.<你的tailnet>.ts.net`）写入 `config.json` 的 `tailscaleUrl` 字段，且**连接信息**卡里的 MCP 地址会自动更新为 `https://<机名>.<你的tailnet>.ts.net/mcp`。
2. 点击 **「检测可达性」**，返回 HTTP `200` 即表示公网链路就绪。

> **关于临时隧道（零账号试用）**：如果只想先 1 分钟体验，直接在面板「隧道」卡选择 **「临时隧道（零账号，重启换域名）」** 并点击 **「切换渠道」**，程序会按需自动下载固定校验版 `cloudflared` 并生成 `https://*.trycloudflare.com` 临时地址；体验完随时可以切回 Tailscale Funnel 或 Cloudflare 命名隧道（单通道互斥，切换时自动停掉旧渠道）。

---

## 下一步

前往 **[接入云端 AI（Gemini / ChatGPT）](./client-setup.md)** 把生成的 MCP 地址填进云端连接器。
