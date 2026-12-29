# Docker 单域名多租户中继部署指南

本文档介绍如何在云服务器使用 Docker 部署 `nexus-server` 作为**纯远端中继主控**，通过**单个域名**支持管理员自用根空间（`/mcp`）并为多位同伴分配完全隔离的专属账号空间（`/t/<slug>/mcp`）。

## 安全边界说明

1. **宿主机零访问（默认强开启）**：镜像内置 `NEXUS_DISABLE_LOCAL_EXECUTOR=1` 并以 `--disable-local-executor` 启动，且使用无 Shell 的 `distroless:nonroot` 镜像、`read_only: true`、`cap_drop: [ALL]` 与 `no-new-privileges:true`，主控与所有租户空间绝对无法读写宿主机文件或执行容器内命令。
2. **服务端零分发（纯服务端默认开启）**：镜像仅包含 `nexus-server` 并默认设置 `NEXUS_DISABLE_NODE_DIST=1` / `--disable-node-dist`，关闭 `/node/install.ps1`、`/node/install.sh` 与 `/node/bin`（均回隐身 404）；客户端统一从 GitHub Releases 官方发行版获取。
3. **统一账号密码认证（PBKDF2-HMAC-SHA256）**：密码在服务端以随机盐加 100,000 轮 PBKDF2-HMAC-SHA256 哈希存储，从不落盘明文；桌面端登录后仅保存可随时撤销的会话令牌，修改或重置密码会立即吊销其余旧设备登录态。
4. **租户完全隔离**：管理员账号拥有根空间（`/mcp`）全功能与「多租户」管理能力；每位同伴独占 `/data/tenants/<slug>/` 目录，拥有独立的密码哈希、会话令牌、OAuth 授权记录、远端节点连接池、工作区、审批流与会话历史；同伴之间无法互相发现，且无法调用 `/api/tenants*` 或关停共享主控。
5. **免密码 OAuth 2.1 配对**：Gemini 授权页受限时配对窗口（锁定即回隐身 404）+ Google 来源门禁 + 单次 PKCE 绑定防重放凭证（`consent_nonce`）保护，点击允许即可完成授权，无需再手动粘贴任何令牌。

---

## 第一步：准备 `/data/config.json` 与管理员账号

在部署目录创建 `data` 目录并设置归属为 `65532:65532`（`distroless:nonroot` 用户）：

```bash
mkdir -p ./data
chown -R 65532:65532 ./data
```

创建 `./data/config.json`（将 `mcp.example.com` 替换为你的实际域名）：

```json
{
  "transport": "http",
  "port": 8787,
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

然后在 `docker-compose.yml`（或 `.env`）中配置管理员账号与密码（至少 8 位）：

```bash
NEXUS_ADMIN_USERNAME=admin
NEXUS_ADMIN_PASSWORD=<替换为你的高强度密码>
```

> 说明：首次启动后服务端会自动计算 PBKDF2-HMAC-SHA256 哈希并生成内部会话密钥，无需手动生成多把令牌。`trustedProxies`（或环境变量 `NEXUS_TRUSTED_PROXIES`）用于采信 Docker 网桥 Nginx 转发的 `X-Forwarded-For` / `X-Real-IP`，确保 `ingressMode: "google"` 准确识别来源 IP；端口映射请保持 `127.0.0.1:8787:8787`，切勿将 8787 直接暴露到公网。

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

在 Nginx 站点配置中将 `https://mcp.example.com` 转发到 `http://127.0.0.1:8787`。注意为 WebSocket（`/node/ws` 及 `/t/<slug>/node/ws`）开启 `Upgrade` 透传，清除不可信代理伪造头，并关闭缓冲以兼容 MCP SSE 流与大文件零落盘流式传输：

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
        proxy_set_header CF-Ray            "";
        proxy_set_header CF-Connecting-IP  "";
        proxy_set_header Upgrade           $http_upgrade;
        proxy_set_header Connection        $connection_upgrade;

        proxy_buffering off;
        proxy_request_buffering off;
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
    }
}
```

> 所有根空间与租户路由（`/api/auth/login`、`/mcp`、`/t/<slug>/mcp`、`/t/<slug>/oauth/*`、`/t/<slug>/node/*`、`/t/<slug>/media/*`、`/t/<slug>/api/*`）以及 RFC 9728 / RFC 8414 路径插入式发现端点均自动由单一 `location /` 转发，无需按租户修改 Nginx 配置。

---

## 第四步：管理员登录自用与开通同伴账号

1. **管理员登录**：在管理员电脑打开 **Nexus MCP 桌面客户端**，进入「系统设置 → **连接与接入**」，切至「云端服务」，填入 `https://mcp.example.com`、管理员账号与密码，保持「本机作为工作节点」开启并点击「**登录并连接**」。
   - 登录后即可直接使用根空间（`https://mcp.example.com/mcp`）绑定 Gemini、选择本机项目目录（自动授权白名单），并拥有「**多租户**」管理页签。
2. **一键新建同伴账号**：切换到「系统设置 → **多租户**」页签，点击「**新建账号**」，填写账号（如 `alice`）与初始密码（留空自动生成 16 位强密码）；点击「**复制全部**」把客户端下载链接、服务器地址、账号与密码发给同伴即可。
3. **同伴零配置上手**：
   - 从 GitHub Releases 下载并安装对应平台的官方桌面客户端；
   - 打开「系统设置 → **连接与接入** → 云端服务」，填入 `https://mcp.example.com`、自己的账号与密码并登录，客户端自动定位到 `/t/alice` 并将本机配对为工作节点；
   - 在左侧工作区点击 `+` 直接选择本机文件夹添加项目（自动授予节点目录权限）；
   - 在「系统设置 → **连接与接入** → Gemini 接入」点击「**开启配对**」，复制 `MCP 地址`（`https://mcp.example.com/t/alice/mcp`）填入 Gemini，在授权页一键确认即可完成 OAuth 授权。
4. **管理员日常管控**：管理员可随时在「多租户」页对任意账号执行**一键启停**（立即断开节点并返回隐身 404）、**开放/锁定 OAuth 配对窗口**、**重置密码**（立即吊销旧会话）或**彻底删除**。
