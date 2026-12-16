# 0018. 基于 Tauri 2 的跨平台桌面端与独立置顶授权窗架构

日期：2026-12-16

## 背景

ADR-0008 早期采用了「各平台分别手写系统托盘（Windows `Shell_NotifyIconW` / macOS `tao + tray-icon`）+ 外部浏览器打开面板」的过渡形态。随着多节点工作台、四维历史归档中心与高危命令交互审批的成熟，纯浏览器标签页形态暴露出两个突出痛点：

1. **高危审批易被浏览器标签页淹没**：AI 触发需人工确认的命令（如 `rm`）时，面板往往藏在数十个浏览器标签页后方，仅靠托盘气泡提示容易错过审批时效。
2. **分平台手写底层 UI 维护割裂**：按操作系统分别维护 Win32 GDI/消息循环与 macOS 菜单栏底层代码难以扩展到统一桌面窗口与 Linux 桌面环境；而 Electron 捆绑完整 Chromium 与 Node 运行时的百兆体积过重。

## 决策

1. **统一采用标准 Tauri 2 跨平台桌面架构（`src-tauri/`）**：
   - 与同机 `Vgo` 工程对齐，使用 `tauri = "2"` 及官方跨平台插件（`tauri-plugin-single-instance`、`tauri-plugin-opener`、`tauri-plugin-dialog`、`tauri-plugin-notification`）一套代码统管 Windows / macOS / Linux 的窗口生命周期、系统托盘菜单与桌面通知。
   - 彻底移除旧 `crates/tray` 中手写的平台专属 GUI 代码（`win_tray.rs`、`macos_tray.rs`、`tray_backend.rs`），将 `crates/tray` 收敛为纯进程生命周期与热切换监管库（`ManagedServer`、`hotswap`、`status_mapper`、`autostart`）。
   - `src-tauri` 产出同名桌面入口二进制 `nexus-mcp`，无缝兼容既有 NSIS 安装包、macOS `.app` 打包与无头冒烟测试（`NEXUS_TRAY_HEADLESS=1`）。
2. **沉浸式无边框圆角主窗口 + 自绘 `study 3.0` 极简顶栏**：
   - Windows / Linux 采用无系统边框圆角阴影窗口（`decorations: false, shadow: true`），macOS 采用透明叠加标题栏（`TitleBarStyle::Overlay` + 隐藏标题）；顶部融合 `34px` `data-tauri-drag-region` 透明极光顶栏，集成**窗口置顶**、**在默认浏览器中打开**及**最小化 / 最大化 / 隐藏至托盘**操作，并持久化多显示器安全坐标（`desktop-window.json`）。
3. **独立置顶高危授权小窗（`label = "approval"`）**：
   - 当主窗口最小化或隐藏在系统托盘时，检测到待审批高危命令自动弹出 `620×470` 置顶无边框圆角授权小窗（加载 `index.html?desktop_mode=approval`），不强行拉起主窗口打断用户当前前台窗口；待审批队列归零后自动隐藏复用。
4. **最小化/托盘态零 GPU 休眠与受控回环 IPC 代理**：
   - 窗口最小化或关闭隐藏至托盘时同步调用 `webview.hide()` 停止后台帧渲染，唤起时恢复 `webview.show()`。
   - Tauri 前端打包自 `web/dist` 实现 0ms 首屏呈现，并通过 `panel_api_request` 命令由 Rust 侧携带本机同源头转发至 `127.0.0.1:{panelPort}`（在服务冷启动或热切换瞬态内置平滑重试），既保持外部浏览器访问 `:8788` 双模可用，又无需放宽服务端 `guards.rs` 的同源跨站防线。

## 后果

- 新增 `src-tauri/` 标准 Tauri 2 桌面宿主目录并纳入 `crates/Cargo.toml` 工作区统一编译检查；前端 `web/` 引入轻量 `@tauri-apps/api`。
- 浏览器直连本地面板（`127.0.0.1:8788`）、公网无头主控（`nexus-server --mode hub`）、远程子节点（`nexus-node`）与 `.tray-control.json` 免断连热切换链路均完整保留。
