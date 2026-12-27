# Docker 单域名多租户中继部署指南

本文档介绍如何在云服务器使用 Docker 部署 `nexus-server` 作为**纯远端中继主控**，通过**单个域名**为多位同伴分配完全隔离的专属空间（`/t/<slug>/mcp`）。

## 安全边界说明

1. **宿主机零访问（默认强开启）**：镜像内置 `NEXUS_DISABLE_LOCAL_EXECUTOR=1` 并以 `--disable-local-executor` 启动，且使用无 Shell 的 `distroless:nonroot` 镜像、`read_only: true`、`cap_drop: [ALL]` 与 `no-new-privileges:true`，主控与所有租户空间绝对无法读写宿主机文件或执行容器内命令。
2. **租户完全隔离**：每位同伴独占 `/data/tenants/<slug>/` 目录，拥有独立的 MCP 令牌、独立的远程管理令牌（`remoteAdminToken`）、独立的 OAuth 授权记录、独立的远端节点连接池、工作目标、审批流与会话历史；同伴之间无法互相发现，且租户空间无法调用 `/api/tenants*` 或关停共享主控。
3. **执行与目录权限归属同伴本机**：每位同伴只在自己电脑运行 `nexus-node`（可按需附加 `--allow-dir` / `--allow-ro-dir` 目录白名单），并通过反向 WebSocket 连回自己的 `/t/<slug>/node/ws` 路由；高危命令审批弹窗仅推送到同伴自己的桌面客户端。

---

## 第一步：准备 `/data/config.json`

在部署目录创建 `data` 目录并设置归属为 `65532:65532`（`distroless:nonroot` 用户）：

```bash
mkdir -p ./data/node-dist
chown -R 65532:65532 ./data
```

生成两组互不相同的 32 字节随机密钥（分别用于根主控的 `token` 与 `remoteAdminToken`）：

```bash
openssl rand -hex 32
openssl rand -hex 32
```

创建 `./data/config.json`（将 `mcp.example.com` 替换为你的实际域名）：

```json
{
  "transport": "http",
  "port": 8787,
  "token": "<替换为第一组随机密钥>",
  "remoteAdminToken": "<替换为第二组不同的随机密钥>",
  "publicUrl": "https://mcp.example.com",
  "tunnelMode": "external",
  "ingressMode": "google",
  "disableLocalExecutor": true,
  "requireTargetBinding": true,
  "lanDiscovery": false,
  "commandPolicy": {
    "allow": [],
    "deny": [],
    "onUnmatched": "deny"
  }
}
```

> 可选：如需让 Windows / macOS 同伴直接通过一行命令自动下载对应平台的 `nexus-node` 客户端，可将对应平台的 `nexus-node-windows-x86_64.exe`、`nexus-node-macos-aarch64` 等包放入 `./data/node-dist/` 目录。

---

## 第二步：启动 Docker 容器

```bash
docker compose up -d --build
```

验证容器本机健康检查（应返回 `"ok": true` 且 `"localExecutorDisabled": true`）：

```bash
curl -s http://127.0.0.1:8787/health
```

---

## 第三步：配置单域名 Nginx 反向代理

在 Nginx 站点配置中将 `https://mcp.example.com` 转发到 `http://127.0.0.1:8787`。注意为 WebSocket（`/node/ws` 及 `/t/<slug>/node/ws`）开启 `Upgrade` 透传，并关闭缓冲以兼容 MCP SSE 流与大文件零落盘流式传输：

```nginx
map $http_upgrade $connection_upgrade {
    default upgrade;
    ''      close;
}

server {
    listen 443 ssl http2;
    server_name mcp.example.com;

    ssl_certificate     /path/to/fullchain.pem;
    ssl_certificate_key /path/to/privkey.pem;

    client_max_body_size 64m;

    location / {
        proxy_pass http://127.0.0.1:8787;
        proxy_http_version 1.1;

        proxy_set_header Host              $host;
        proxy_set_header X-Real-IP         $remote_addr;
        proxy_set_header X-Forwarded-For   $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header Upgrade           $http_upgrade;
        proxy_set_header Connection        $connection_upgrade;

        proxy_buffering off;
        proxy_request_buffering off;
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
    }
}
```

> 所有租户路由（`/t/<slug>/mcp`、`/t/<slug>/oauth/*`、`/t/<slug>/node/*`、`/t/<slug>/media/*`、`/t/<slug>/api/*`）以及 RFC 9728 / RFC 8414 路径插入式发现端点（`/.well-known/oauth-protected-resource/t/<slug>/mcp`、`/.well-known/oauth-authorization-server/t/<slug>`）均自动由单一 `location /` 转发，无需按租户修改 Nginx 配置。

---

## 第四步：管理员一键为同伴开通空间

1. 在管理员自己的电脑打开 **Nexus MCP 桌面客户端**，进入「系统设置 → 运行参数 → 桌面运行模式」，选择「远程纯客户端模式」，填入 `https://mcp.example.com` 与根 `remoteAdminToken`。
2. 切换到「系统设置 → **多租户**」页签，点击「**新建同伴空间**」，填写路径标识（如 `alice`）与名称。
3. 弹窗会一次性生成并展示该同伴的完整接入包，点「**复制完整接入说明**」发给同伴即可：
   - **Gemini 自定义 MCP 地址**：`https://mcp.example.com/t/alice/mcp` 与该空间的 `MCP 令牌`（在浏览器 OAuth 批准页填写）；
   - **同伴桌面客户端远程连接**：`https://mcp.example.com/t/alice` 与该空间的 `远程管理令牌`（用于审批自己电脑的高危命令与管理自己的工作目标）；
   - **同伴电脑工作节点接入**：10 分钟有效的一键安装命令与 `nxp1_` 一次性配对码。
4. 管理员可随时在「多租户」页对任意空间执行**一键停用**（立即断开节点并返回隐身 404）、**开放/锁定 OAuth 配对窗口**、**签发新节点配对码**、**轮换密钥**或**彻底删除**。
