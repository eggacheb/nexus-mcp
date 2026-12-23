# Changelog

本文档记录 `nexus-mcp` 各正式版本的核心架构与功能变更。各平台预编译安装包与 `SHA256SUMS*.txt` 校验和请前往 [GitHub Releases](https://github.com/eggacheb/nexus-mcp/releases) 下载。

## [2.0.0] - 2026-12-23

### 架构与桌面端（ADR-0018 / ADR-0019）
- **100% 纯 Rust 后端与 Tauri 2 桌面工作台**：主控、执行层、工作节点与托盘宿主全部迁移至原生 Rust（本机支持进程内 0ms 直调），搭配 Tauri 2 + React 19 桌面面板与常驻托盘宿主，移除旧版 Node.js 后端与浏览器网页界面。
- **双模运行与独立无头分发**：桌面端 `nexus-mcp` 通过 Cargo feature `local-engine` 支持「本地一体化模式」与「远程纯客户端模式」热切换；同时提供无外部运行时依赖的独立无头服务端 `nexus-server` 与工作节点 `nexus-node`（支持 Windows `x64`、macOS `darwin-arm64` 与 Linux `x64`）。
- **低打扰桌面体验**：窗口最小化或缩进托盘时自动隐藏 WebView 停止后台渲染；高危命令触发时弹出独立置顶审批小窗，队列清空后自动隐藏。

### 多节点调度、会话树与 11 项核心工具（ADR-0021 / ADR-0023 / ADR-0024）
- **11 项内置沙箱与跨机工具**：提供 `read`（支持分页、负偏移末尾倒读、位图像素宽高提取与一次性临时媒体链下载）、`write`、`edit`（支持 `edits` 多段原子批量替换与三级匹配回退）、`glob`、`grep`（最高 50 行上下文）、`bash`、`job_start`、`job_output`（支持 `tail_only` 8 KiB 尾窗与最长 75 秒 `wait_for_exit`）、`job_kill`、`target_bind` 与 `file_transfer`。
- **跨机工作节点与零中转传输**：`nexus-node` 支持局域网 UDP 免码发现与 `nxp1_` 一次性配对码反向 WebSocket 连回主控；`file_transfer` 支持同机跨工作目标或跨设备工作节点流式复制/移动并端到端校验 SHA-256。
- **无状态工作目标路由与子代理自动归属**：配置命名工作目标后核心工具强制显式传入 `target_id` 防跨目录误写（未开启 `requireTargetBinding` 时支持传 `"default"` 访问默认工作区）；支持复合句柄 `<targetId>#c_<16..32hex>/<Role>` 将并发后台子代理首触自动归入主会话树下，并自动过滤零调用空握手探针。
- **SQLite WAL `history.db` Schema v2**：支持工具调用摘要按需压缩存储、主会话簇级置顶保护、每 15 分钟三层自动归档与保留期回收，以及只读诊断脚本 `scripts/inspect-history.mjs`。

### 安全隔离、隧道稳定性与平滑升级（ADR-0020 / ADR-0022）
- **三类令牌物理分离与公网隐身防护**：MCP 令牌（`token`）、本地面板令牌与远程管理令牌（`remoteAdminToken`）严格隔离；入口门禁与配对锁对未授权公网探测统一返回极简隐身 `404`。
- **OAuth 2.1 持久化刷新宽限**：`oauth-store.json` 内置 10 分钟哈希刷新宽限窗口，吸收云端分布式连接池并发刷新抖动与本机热切换。
- **三档工具注解与精细化命令闸门**：新增 `standard` / `balanced`（默认） / `full` 工具注解模式；收窄沙箱内字面量单文件删除审批打扰，保留递归删除、越界路径与高危表达式拦截。
- **命名隧道指标端口隔离**：受管 `cloudflared` 自动分配独立回环 `--metrics` 端口并按 PID 归属探测，消除多 `cloudflared` 实例端口冲突导致的状态灯误判。
- **v0.7 零重配无缝升级**：直接兼容既有 `v0.7` `config.json` 与 `oauth-store.json`，覆盖安装或热切换后既有连接器与命名隧道无需重新配对。

## [0.7.0] - 2026-12

- Node.js 单机版基线：提供基础本地文件与 Shell MCP 工具、OAuth 2.1 配对锁、三渠道公网隧道托管、HTTP 上游 MCP 聚合、Windows NSIS 安装包与 macOS `darwin-arm64` 零成本预编译分发。
