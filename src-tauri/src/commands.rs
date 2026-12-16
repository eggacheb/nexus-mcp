//! Tauri 2 命令层：提供本地面板 API 回环转发、窗口置顶与显隐、外部浏览器打开及待授权弹窗收起能力。

use std::io::ErrorKind;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use tauri::{AppHandle, Manager, State};
use tauri_plugin_opener::OpenerExt;

use crate::approval_window::APPROVAL_LABEL;
use crate::state::{DesktopInfoPayload, DesktopSharedState, PanelApiResponse};
use crate::window_state::MAIN_LABEL;

#[tauri::command]
pub async fn panel_api_request(
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
    method: String,
    path: String,
    body: Option<String>,
) -> Result<PanelApiResponse, String> {
    let trimmed = path.trim();
    if !trimmed.starts_with("/api/") {
        return Err("仅允许代理 /api/ 本地路径".to_string());
    }

    let port = state.spec.panel_port;
    let is_shutdown = method.trim().eq_ignore_ascii_case("POST") && trimmed == "/api/shutdown";
    let req_path = trimmed.to_string();

    let resp = tauri::async_runtime::spawn_blocking(move || {
        const MAX_RETRIES: usize = 20;
        let mut retries = 0usize;
        loop {
            match nexus_tray::http_client::request(
                port,
                &method,
                &req_path,
                body.as_deref(),
                Duration::from_secs(12),
            ) {
                Ok(res) => return Ok(res),
                Err(e)
                    if retries < MAX_RETRIES
                        && matches!(
                            e.kind(),
                            ErrorKind::ConnectionRefused
                                | ErrorKind::ConnectionReset
                                | ErrorKind::TimedOut
                        ) =>
                {
                    retries += 1;
                    thread::sleep(Duration::from_millis(100));
                }
                Err(e) => return Err(e.to_string()),
            }
        }
    })
    .await
    .map_err(|e| e.to_string())??;

    if is_shutdown && resp.status == 200 {
        let exit_app = app.clone();
        let exit_state = Arc::clone(state.inner());
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(120));
            exit_state.full_exit_requested.store(true, Ordering::SeqCst);
            exit_app.exit(0);
        });
    }

    Ok(PanelApiResponse {
        status: resp.status,
        body: resp.body,
    })
}

#[tauri::command]
pub fn desktop_get_info(
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
) -> DesktopInfoPayload {
    let (maximized, always_on_top) = app
        .get_webview_window(MAIN_LABEL)
        .map(|win| {
            (
                win.is_maximized().unwrap_or(false),
                win.is_always_on_top().unwrap_or(false),
            )
        })
        .unwrap_or((false, false));

    DesktopInfoPayload {
        platform: DesktopSharedState::current_platform_label().to_string(),
        panel_port: state.spec.panel_port,
        mcp_port: state.spec.mcp_port,
        version: env!("CARGO_PKG_VERSION").to_string(),
        maximized,
        always_on_top,
    }
}

#[tauri::command]
pub fn desktop_set_always_on_top(
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
    enabled: bool,
) -> Result<bool, String> {
    crate::window_state::set_main_always_on_top(&app, &state.data_dir, enabled)
}

#[tauri::command]
pub fn desktop_hide_window(
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
    label: Option<String>,
) -> Result<(), String> {
    if label.as_deref() == Some(APPROVAL_LABEL) {
        crate::approval_window::dismiss(&app);
    } else {
        crate::window_state::hide_main(&app, &state.data_dir);
    }
    Ok(())
}

#[tauri::command]
pub fn desktop_open_in_browser(
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
    path: Option<String>,
) -> Result<(), String> {
    let url = state.panel_url_for(path.as_deref());
    if !crate::state::intercept_open_url_for_test(&url) {
        app.opener()
            .open_url(&url, None::<&str>)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub fn desktop_focus_main(app: AppHandle) -> Result<(), String> {
    crate::window_state::show_main(&app);
    Ok(())
}

#[tauri::command]
pub fn desktop_dismiss_approval_if_empty(
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
) -> Result<(), String> {
    let empty_now = match nexus_tray::http_client::get(
        state.spec.panel_port,
        "/api/approvals",
        Duration::from_millis(400),
    ) {
        Ok(resp) if resp.status == 200 => serde_json::from_str::<serde_json::Value>(&resp.body)
            .ok()
            .and_then(|val| {
                val.get("pending")
                    .and_then(|v| v.as_array())
                    .map(Vec::is_empty)
            })
            .unwrap_or_else(|| state.latest_status.lock().pending_approvals_count == 0),
        _ => state.latest_status.lock().pending_approvals_count == 0,
    };

    if empty_now {
        state.latest_status.lock().pending_approvals_count = 0;
        crate::approval_window::dismiss(&app);
    }
    Ok(())
}
