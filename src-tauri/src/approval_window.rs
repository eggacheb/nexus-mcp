//! 独立置顶授权小窗：当主工作台窗口最小化、隐藏至托盘或未获焦时，
//! 单独弹出无边框圆角置顶小窗处理待确认的高危命令请求。
//!
//! 授权小窗创建后常驻复用：关闭或处理完毕时隐藏并暂停 WebView 渲染，
//! 下次待授权到达时直接唤醒，无需重复初始化前端资源。

use tauri::window::Color;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

pub const APPROVAL_LABEL: &str = "approval";

const APPROVAL_WIDTH: f64 = 620.0;
const APPROVAL_HEIGHT: f64 = 470.0;
const APPROVAL_MIN_WIDTH: f64 = 500.0;
const APPROVAL_MIN_HEIGHT: f64 = 370.0;

/// 弹出（必要时创建）独立置顶授权小窗并聚焦；通过 Tauri 运行时派发，不阻塞调用线程。
pub fn present(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(win) = app.get_webview_window(APPROVAL_LABEL) {
            let _ = win.unminimize();
            let _ = win.show();
            crate::webview_visibility::set_by_label(&app, APPROVAL_LABEL, true);
            let _ = win.set_always_on_top(true);
            let _ = win.set_focus();
            return;
        }

        let builder = WebviewWindowBuilder::new(
            &app,
            APPROVAL_LABEL,
            WebviewUrl::App("index.html?desktop_mode=approval".into()),
        )
        .title("Nexus MCP 命令授权")
        .inner_size(APPROVAL_WIDTH, APPROVAL_HEIGHT)
        .min_inner_size(APPROVAL_MIN_WIDTH, APPROVAL_MIN_HEIGHT)
        .center()
        .always_on_top(true)
        .focused(true)
        .maximizable(false)
        .minimizable(false)
        .additional_browser_args(crate::state::BROWSER_ARGS)
        .background_color(Color(0xf4, 0xf5, 0xf8, 0xff));

        #[cfg(not(target_os = "macos"))]
        let builder = builder.decorations(false).shadow(true);

        #[cfg(target_os = "macos")]
        let builder = builder
            .decorations(true)
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true)
            .traffic_light_position(tauri::LogicalPosition::new(14.0, 11.0))
            .visible_on_all_workspaces(true)
            .tabbing_identifier("nexus-mcp-approval");

        if let Err(err) = builder.build() {
            eprintln!("[nexus-desktop] 创建独立授权小窗失败: {err}");
        }
    });
}

/// 隐藏独立授权小窗并同步暂停其 WebView 渲染。
pub fn dismiss(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(win) = app.get_webview_window(APPROVAL_LABEL) {
            crate::webview_visibility::set_by_label(&app, APPROVAL_LABEL, false);
            let _ = win.hide();
        }
    });
}
