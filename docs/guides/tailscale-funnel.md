# Tailscale Funnel 配置教程

如果你不想购买域名，又希望拥有一个**长期固定的 HTTPS 地址**（重启进程不会换域名，且无拦截页、无请求数硬上限），推荐使用 **Tailscale Funnel**。

---

## 前置条件

1. 已安装并启动 `nexus-mcp` 桌面端，能正常打开内置**面板**。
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

## 第二步：在桌面端面板一键切换为 Tailscale

1. 打开 `nexus-mcp` 桌面端**面板** → **「接入」** 页面。
2. 在「内置公网隧道」分段按钮中直接点击 **「Tailscale」**，**主控**会自动执行 `tailscale funnel --bg <端口>` 并流式监听输出。

---

## 第三步：首次使用在 Tailscale 后台启用 Funnel

如果你的 Tailscale 账号是**第一次**使用 Funnel 功能，Tailscale 会返回一条一次性授权链接：

1. **主控**捕获到 `https://login.tailscale.com/...` 后会立即回收子进程（不卡死），接入页将显示黄灯「待授权」以及 **「启用 Funnel 授权」** 与 **「重新启用」** 按钮。
2. 点击 **「启用 Funnel 授权」**（通过系统默认浏览器打开 Tailscale 管理页），点击 **Enable Funnel**（如同时提示开启 HTTPS Certificates / MagicDNS，一并点启用即可）。
3. 回到桌面端**面板**，点击 **「重新启用」**（或等待 15 秒自动刷新），状态灯转为绿灯即完成启用。

---

## 第四步：验证固定域名

开启成功后：

1. **主控**会自动获取并把你的固定公网地址（形如 `https://<机名>.<你的tailnet>.ts.net`）写入 `config.json` 的 `tailscaleUrl` 字段，且当前 MCP 地址会自动更新为 `https://<机名>.<你的tailnet>.ts.net/mcp`。
2. 点击 **「探测」**，返回可达与往返耗时即表示公网链路就绪。

> **关于临时隧道（零账号试用）**：如果只想临时体验，在接入页点击 **「临时隧道」** 即可按需下载固定校验版 `cloudflared` 并申请 `https://*.trycloudflare.com` 临时地址；体验完可随时切回 Tailscale 或 Cloudflare **命名隧道**（单通道互斥，切换时自动停掉旧渠道）。注意 Cloudflare 近期对 `trycloudflare.com` 存在高峰期 `429` 限流且不支持 SSE，长期使用建议优先选择 Tailscale Funnel 或 Cloudflare **命名隧道**。

---

## 下一步

前往 **[接入云端 AI 与本地客户端](./client-setup.md)** 把生成的 MCP 地址填进云端**连接器**。
