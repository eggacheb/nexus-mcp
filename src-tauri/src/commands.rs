//! Tauri 2 命令层：提供双模 API 转发（本地回环 / 远程 HTTP(S)）、连接模式切换与测试、窗口置顶显隐及待授权弹窗收起能力。

use std::io::ErrorKind;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager, State};

use crate::approval_window::APPROVAL_LABEL;
use crate::profile::{
    DesktopConnectionConfig, DesktopConnectionConfigInput, DesktopMode, RemoteConnectionTestResult,
    remote_api_request, test_remote_connection, validate_connection_input,
};
use crate::state::{DesktopInfoPayload, DesktopSharedState, PanelApiResponse};
use crate::window_state::MAIN_LABEL;

fn read_main_window_flags(app: &AppHandle) -> (bool, bool) {
    app.get_webview_window(MAIN_LABEL)
        .map(|win| {
            (
                win.is_maximized().unwrap_or(false),
                win.is_always_on_top().unwrap_or(false),
            )
        })
        .unwrap_or((false, false))
}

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
        return Err("仅允许代理 /api/ 路径".to_string());
    }

    let profile = state.current_profile();
    match profile.mode {
        DesktopMode::Remote => {
            let (status, resp_body) = remote_api_request(
                &state.remote_http,
                &profile.remote_url,
                &profile.remote_token,
                &method,
                trimmed,
                body.as_deref(),
            )
            .await?;
            Ok(PanelApiResponse {
                status,
                body: resp_body,
            })
        }
        DesktopMode::Local => {
            let port = state.spec.panel_port;
            let is_shutdown =
                method.trim().eq_ignore_ascii_case("POST") && trimmed == "/api/shutdown";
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
    }
}

#[tauri::command]
pub fn desktop_get_info(
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
) -> DesktopInfoPayload {
    let (maximized, always_on_top) = read_main_window_flags(&app);
    state.info_payload(maximized, always_on_top)
}

#[tauri::command]
pub fn desktop_get_connection_config(
    state: State<'_, Arc<DesktopSharedState>>,
) -> DesktopConnectionConfig {
    state.connection_config()
}

#[tauri::command]
pub async fn desktop_save_connection_config(
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
    config: DesktopConnectionConfigInput,
) -> Result<DesktopInfoPayload, String> {
    let next = validate_connection_input(config)?;
    let shared = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || shared.apply_connection_profile(next))
        .await
        .map_err(|err| err.to_string())??;

    let (maximized, always_on_top) = read_main_window_flags(&app);
    let payload = state.info_payload(maximized, always_on_top);
    let _ = app.emit("desktop://connection-changed", &payload);
    Ok(payload)
}

#[tauri::command]
pub async fn desktop_test_remote_connection(
    remote_url: String,
    remote_token: String,
) -> Result<RemoteConnectionTestResult, String> {
    test_remote_connection(&remote_url, &remote_token).await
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
pub fn desktop_focus_main(app: AppHandle) -> Result<(), String> {
    crate::window_state::show_main(&app);
    Ok(())
}

#[tauri::command]
pub async fn desktop_dismiss_approval_if_empty(
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
) -> Result<(), String> {
    let profile = state.current_profile();
    let empty_now = match profile.mode {
        DesktopMode::Remote => match remote_api_request(
            &state.remote_http,
            &profile.remote_url,
            &profile.remote_token,
            "GET",
            "/api/approvals",
            None,
        )
        .await
        {
            Ok((200, body)) => serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|val| {
                    val.get("pending")
                        .and_then(|v| v.as_array())
                        .map(Vec::is_empty)
                })
                .unwrap_or_else(|| state.latest_status.lock().pending_approvals_count == 0),
            _ => state.latest_status.lock().pending_approvals_count == 0,
        },
        DesktopMode::Local => {
            let port = state.spec.panel_port;
            let local_resp = tauri::async_runtime::spawn_blocking(move || {
                nexus_tray::http_client::get(port, "/api/approvals", Duration::from_millis(400))
            })
            .await
            .ok()
            .and_then(Result::ok);
            match local_resp {
                Some(resp) if resp.status == 200 => {
                    serde_json::from_str::<serde_json::Value>(&resp.body)
                        .ok()
                        .and_then(|val| {
                            val.get("pending")
                                .and_then(|v| v.as_array())
                                .map(Vec::is_empty)
                        })
                        .unwrap_or_else(|| state.latest_status.lock().pending_approvals_count == 0)
                }
                _ => state.latest_status.lock().pending_approvals_count == 0,
            }
        }
    };

    if empty_now {
        state.latest_status.lock().pending_approvals_count = 0;
        crate::approval_window::dismiss(&app);
    }
    Ok(())
}
