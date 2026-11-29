# 05: 托盘宿主 macOS 菜单栏 UI 后端（`TrayBackend` 抽象与 AppKit 菜单栏）

**What to build:** 在 `crates/tray/` 抽出平台无关的 `TrayBackend` 接口（保持 Windows Win32 托盘行为零回退），实现 macOS 原生菜单栏常驻后端：主线程运行 AppKit 事件循环、在事件循环初始化后创建菜单栏图标、在 Rust 内存合成 RGBA 模板图标（与 `win_tray.rs` 同构，零外部 PNG 资产依赖）适配明暗模式并同步**状态灯**状态、提供与 Windows 一致的全部 6 项快捷菜单（打开**面板**、重启服务、启停**隧道**、打开日志目录、开机自启开关、退出全停），配合 `LSUIElement = true` 隐藏 Dock 图标。

**Blocked by:** 03-macos-panel-tunnel-and-proxy, 04-macos-tray-core-lock-autostart-and-atomic-hotswap

**Status:** ready-for-agent

## Acceptance Criteria

- [ ] `crates/tray/` 将托盘 UI 交互抽象为平台无关的 `TrayBackend`；Windows 侧继续复用现有 Win32 实现且原有测试与行为零回退。
- [ ] macOS 侧引入 `tray-icon` + `muda` + 主线程事件循环（严格限定在 `[target.'cfg(target_os = "macos")'.dependencies]`，不污染 Windows 构建依赖），在事件循环 `Init` 阶段创建图标并通过事件代理唤醒主循环，使用 Rust 内存绘制的 18×18 / 36×36 RGBA 模板图标（构建时启用模板图标属性）适配浅色/深色菜单栏。
- [ ] macOS 菜单栏与**状态灯**轮询打通：菜单项完整对齐 Windows 全部 6 项——「打开控制面板」「重启服务」「启停隧道（随 `tunnel_configured`/`tunnel_running` 动态更新文案与可用态）」「打开日志目录」「开机自启（勾选状态同步）」「退出（触发全停）」，点击事件能正确触发对应动作。
- [ ] 非 headless 模式下 macOS 启动进入菜单栏主循环而不再直接退出；`NEXUS_TRAY_HEADLESS=1` 仍跳过 GUI 初始化直接运行后台监管循环。
- [ ] 扩展 03 票落地的 `.github/workflows/build-macos.yml`（继续严格仅限 `workflow_dispatch`），纳入 `crates/tray` 的 macOS 编译、`cargo clippy --all-targets -- -D warnings` 与 `cargo test` 验证；Windows 本机 `npm run check` 全绿，macOS runner 上 `crates/tray` 编译与 `clippy` 无警告。

## References (只读参考，严禁在 `cankaoproject/` 内修改或构建)

- `docs/research/macos-support.md`
- `docs/adr/0014-macos-support-and-zero-cost-distribution.md`
