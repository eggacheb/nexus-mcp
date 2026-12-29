# Docker 单域名多租户中继部署指南

本文档介绍如何在云服务器使用 Docker 部署 `nexus-server` 作为**纯远端中继主控**，通过**单个域名**为多位同伴分配完全隔离的专属空间（`/t/<slug>/mcp`）。

## 安全边界说明

1. **宿主机零访问（默认强开启）**：镜像内置 `NEXUS_DISABLE_LOCAL_EXECUTOR=1` 并以 `--disable-local-executor` 启动，且使用无 Shell 的 `distroless:nonroot` 镜像、`read_only: true`、`cap_drop: [ALL]` 与 `no-new-privileges:true`，主控与所有租户空间绝对无法读写宿主机文件或执行容器内命令。
2. **服务端零分发（纯服务端默认开启）**：镜像仅包含 `nexus-server` 并默认设置 `NEXUS_DISABLE_NODE_DIST=1` / `--disable-node-dist`，关闭 `/node/install.ps1`、`/node/install.sh` 与 `/node/bin`（均回隐身 404）；客户端统一从 GitHub Releases 官方发行版获取。
3. **租户完全隔离**：每位同伴独占 `/data/tenants/<slug>/` 目录，拥有独立的 MCP 令牌、独立的远程管理令牌（`remoteAdminToken`）、独立的 OAuth 授权记录、独立的远端节点连接池、工作目标、审批流与会话历史；同伴之间无法互相发现，且租户空间无法调用 `/api/tenants*` 或关停共享主控。
4. **执行与目录权限归属同伴本机**：同伴从 GitHub Releases 下载官方桌面客户端，切入远程模式并勾选「本机作为工作节点接入」后即自动完成配对上线；高危命令审批弹窗、命令策略与工作目录管理均在同伴自己的桌面客户端完成。

---

## 第一步：准备 `/data/config.json`

在部署目录创建 `data` 目录并设置归属为 `65532:65532`（`distroless:nonroot` 用户）：

```bash
mkdir -p ./data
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
  "disableNodeDist": true,
  "trustedProxies": ["172.16.0.0/12", "10.0.0.0/8", "192.168.0.0/16"],
  "requireTargetBinding": true,
  "lanDiscovery": false,
  "commandPolicy": {
    "allow": [],
    "deny": [],
    "onUnmatched": "deny"
  }
}
```

> 说明：`trustedProxies`（或环境变量 `NEXUS_TRUSTED_PROXIES`）用于允许容器采信来自 Docker 网桥宿主机 Nginx 转发的 `X-Forwarded-For` / `X-Real-IP`，确保 `ingressMode: "google"` 准确识别 Google 来源 IP 并按真实客户端 IP 独立限流。请确保端口映射保持 `127.0.0.1:8787:8787`，切勿将 8787 直接暴露到公网。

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

## 第四步：管理员开通空间与同伴接入

1. **管理员连接根主控**：在管理员自己的电脑打开 **Nexus MCP 桌面客户端**，进入「系统设置 → 运行参数 → 桌面运行模式」，选择「远程纯客户端」，填入 `https://mcp.example.com` 与根 `remoteAdminToken`。
2. **一键新建同伴空间**：切换到「系统设置 → **多租户**」页签，点击「**新建空间**」，填写路径标识（如 `alice`）与名称；弹窗会一次性展示 GitHub Releases 客户端下载链接、空间地址与接入令牌，点「**复制全部**」发给同伴即可。
3. **同伴免命令行接入自己电脑与 Gemini**：
   - 从 GitHub Releases 下载并安装对应平台的官方桌面客户端；
   - 打开「系统设置 → 运行参数 → 桌面运行模式」，切至「远程纯客户端」，粘贴空间地址（`https://mcp.example.com/t/alice`，直接粘贴含 `/mcp` 尾缀的地址也会自动兼容）与接入令牌，打开「**本机作为工作节点接入**」并保存，桌面端将自动完成本机节点配对并常驻在线；
   - 在桌面端侧边栏添加自己电脑的工作目录作为工作目标；
   - 在桌面端「系统设置 → 接入」页点击「**开启配对**」，复制自己的 `MCP 地址`（`https://mcp.example.com/t/alice/mcp`）与 `MCP 令牌`，填入自己的 Gemini 自定义 MCP 完成 OAuth 授权。
4. **管理员日常管控**：管理员可随时在「多租户」页对任意空间执行**一键启停**（立即断开节点并返回隐身 404）、**开放/锁定 OAuth 配对窗口**、**轮换密钥**或**彻底删除**；如需单独部署无头命令行节点，也可随时点「配对码」签发 10 分钟一次性配对码。
