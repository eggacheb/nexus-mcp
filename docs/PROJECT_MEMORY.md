# Nexus MCP 核心架构与长期拍板记忆（本地持久化档案）

> 本文件用于在本机仓库永久固化已拍板的架构路线、视觉铁律与工程约束，防止超长 AI 会话上下文压缩或跨新会话丢失。任何 AI 代理进入本仓库开发前均应先阅读本文件与 `AGENTS.md`。

## 1. 核心技术栈与进程拓扑

- **后端内核（100% 纯 Rust）**：
  - `crates/executor`：文件沙箱、ripgrep 检索、后台进程树与三级嵌套 Shell 命令闸门库（既支持主控进程内 0ms 直调，也保留独立 `nexus-executor` 二进制兼容旧测试与隔离调用）。
  - `crates/hub`：基于 Axum + Tokio + SQLite WAL（`history.db`）的 MCP 主控、多节点反向 WebSocket 调度中心、零落盘跨机流式传输、OAuth 2.1 鉴权与内嵌单文件本地面板服务。
  - `crates/node`：零配置跨平台远程工作节点（支持局域网免码敲门与 `nxp1_` 一次性配对码）。
  - `crates/server`：统一无头服务端入口（支持单机默认模式、`--mode hub` 公网 VPS 模式、`--mode node` 节点模式、`--stdio` 直连模式）。
- **跨平台桌面端（Tauri 2，与本机 `Vaultora / Vgo` 技术栈对齐）**：
  - **框架铁律**：桌面端固定采用标准 **Tauri 2** 跨平台架构（`src-tauri/` + `@tauri-apps/api` + `tauri-plugin-single-instance` / `opener` / `dialog` / `notification`），一套代码跨 Windows / macOS / Linux，**禁止手写各操作系统的底层原生窗口或系统托盘胶水代码**。
  - **窗口与顶栏形态**：采用 **沉浸式无边框圆角窗口 + 自绘 `study 3.0` 极简顶栏**（与下方极光画布融为一体，不加多余套盒边框；支持 `data-tauri-drag-region` 拖拽、**窗口置顶**、**在默认浏览器中打开当前视图**、以及 **最小化 / 最大化还原 / 关闭缩进托盘**）。
  - **独立置顶高危授权小窗（`approval`）**：当主窗口最小化或收进系统托盘时，AI 触发高危命令（如 `rm` / `git reset --hard`）自动弹出紧凑置顶授权小窗，队列清空后立即自动隐藏，不强行拉起主窗口打断用户当前焦点。
  - **零 GPU 后台休眠与无感热切换**：窗口最小化或缩进托盘时同步调用 `webview.hide()` 彻底停止 Chromium/WebKit 后台出帧；桌面宿主通过 `crates/tray` 进程监管层托管 `nexus-server` 子进程与 `.tray-control.json`，日常更新前后端代码执行热切换时无需关闭窗口、不中断隧道与活跃 MCP 会话。
  - **前端通信双模兼容**：前端（`web/`，React 19 + Vite）在 Tauri 桌面窗口内经 `invoke("panel_api_request")` 回环直连本地面板 API（启动/热切换瞬态自动重试），在普通浏览器访问 `:8788` / `:5173` 时自动走标准 `fetch`，且不放宽服务端 `guards.rs` 的同源防跨站门禁。

## 2. UI 视觉与「方案 A」去套娃铁律（`study feat/3.0` 设计体系）

- **色彩与字体基准**：
  - 全局主色调固定为克制的**皇家蓝 / 钴蓝色系**（严禁引入紫罗兰/偏紫色调），终端代码块采用深色高亮主题（`<ShellCode>`）。
  - 全局正文字号基准 **`14px`**（拒绝拥挤的 `12px` 密集排版），圆角线性无填充图标，Tab 视图切换保持流畅过渡。
- **方案 A 单层聚合表面（零盒中盒）**：
  - 同一视觉区域**最多只允许 1 层圆角卡片边框**（`.st-group-card` / `.st-table-card` / `.ws-terminal` / `<Modal>`）。
  - 卡片内部条目一律使用 `1px` 细横线（或桌面宽屏左右 `1px` 竖线 `.st-flush-split`）分隔；展开详情区一律采用无框通栏 `.st-flush-band` + `<ShellCode frameless />`，**严禁在卡片内再嵌套描边子卡片、深灰表头框或左侧竖向连接线/色条**。

## 3. 历史归档中心（`/history`）与三层全自动生命周期治理

- **SQLite `history.db` Schema v2**：Zlib 按需压缩存储工具调用参数与输出摘要；归档（`archived_at`）与物理删除彻底解耦；置顶（`pinned`）由服务端持久化并支持簇级保护；主控总代理与子代理蜂巢严格按 `parent_session_id` / `web_chat_id` 聚类隔离。
- **四维归档视图**：`/history`（历史会话分桶）、`/history/agents`（总代理与子代理谱系树）、`/history/tools`（全局压缩工具调用游标检索）、`/history/jobs`（历史后台任务与自动清理策略）。
- **每 15 分钟后台三层自动巡检**：
  1. `autoArchiveIdleHours = 24`：空闲非置顶会话自动转入归档库（不删数据）。
  2. `logRetentionDays = 7`：清理超期服务日志，并对超过 `10 MiB` 的活跃 `.log` 执行 UTF-8 行边界原地截断（保留最新 `2 MiB`），同时经 `LIVE_SPILL_PATHS` 保护活跃任务输出文件。
  3. `historyRetentionDays = 7`：清理超期历史记录（置顶主会话整簇豁免）并执行 `incremental_vacuum`。

## 4. 本地协作与版本控制红线

- **Git 提交策略**：默认只做干净的分层本地 `git commit`，**未经用户明确指令绝不执行 `git push`**。
- **本机架构记忆同步**：凡用户新拍板的架构变更或视觉规范，必须同步更新本文件或 `docs/adr/*.md` 落盘保存。
- **安全与自举红线**：严禁添加 `.github/workflows/*`（见 ADR-0003）；严禁读取仓库根 `config.json`；严禁手动强停本机 `8787` / `8788` 服务进程（部署统一走 `scripts/deploy-local.mjs` 或 `scripts/deploy-fast.mjs`）。
