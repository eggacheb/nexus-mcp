//! Tauri 2 命令层：提供双模 API 转发（本地回环 / 远程 HTTP(S)）、连接模式切换与测试、窗口置顶显隐及待授权弹窗收起能力。

use std::io::ErrorKind;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};

use crate::approval_window::APPROVAL_LABEL;
use crate::profile::{
    DesktopConnectionConfig, DesktopConnectionConfigInput, DesktopMode, RemoteConnectionTestResult,
    normalize_api_path, normalize_remote_url, remote_api_request, test_remote_connection,
    validate_connection_input, validate_http_method,
};
use crate::state::{DesktopInfoPayload, DesktopSharedState, PanelApiResponse};
use crate::window_state::MAIN_LABEL;

fn ensure_main_window(window: &WebviewWindow) -> Result<(), String> {
    if window.label() == MAIN_LABEL {
        Ok(())
    } else {
        Err("仅主窗口允许执行此操作".to_string())
    }
}

pub(crate) fn ensure_known_window_label(label: &str) -> Result<(), String> {
    match label {
        MAIN_LABEL | APPROVAL_LABEL => Ok(()),
        _ => Err("未授权的窗口来源".to_string()),
    }
}

fn ensure_known_window(window: &WebviewWindow) -> Result<(), String> {
    ensure_known_window_label(window.label())
}

fn is_approval_window_allowed_path(normalized_path: &str) -> bool {
    let path_only = normalized_path.split('?').next().unwrap_or(normalized_path);
    path_only == "/api/status"
        || path_only == "/api/approvals"
        || path_only.starts_with("/api/approvals/")
}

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
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
    method: String,
    path: String,
    body: Option<String>,
) -> Result<PanelApiResponse, String> {
    let valid_method = validate_http_method(&method)?;
    let normalized_path = normalize_api_path(&path)?;

    match window.label() {
        MAIN_LABEL => {}
        APPROVAL_LABEL => {
            if !is_approval_window_allowed_path(&normalized_path) {
                return Err("授权弹窗仅允许访问 /api/approvals 与 /api/status".to_string());
            }
        }
        _ => return Err("未授权的窗口来源".to_string()),
    }

    let profile = state.current_profile();
    match profile.mode {
        DesktopMode::Remote => {
            let (status, resp_body) = remote_api_request(
                &state.remote_http,
                &profile.remote_url,
                &profile.remote_token,
                valid_method,
                &normalized_path,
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
            let token_dir = state.panel_token_dir();
            let is_shutdown = valid_method == "POST" && normalized_path == "/api/shutdown";
            let req_path = normalized_path;

            let resp = tauri::async_runtime::spawn_blocking(move || {
                const MAX_RETRIES: usize = 20;
                const MAX_AUTH_RETRIES: usize = 3;
                let mut retries = 0usize;
                let mut auth_retries = 0usize;
                loop {
                    let panel_token = nexus_tray::http_client::read_panel_token(&token_dir);
                    match nexus_tray::http_client::request_with_token(
                        port,
                        valid_method,
                        &req_path,
                        body.as_deref(),
                        panel_token.as_deref(),
                        Duration::from_secs(12),
                    ) {
                        Ok(res) if res.status == 401 && auth_retries < MAX_AUTH_RETRIES => {
                            auth_retries += 1;
                            thread::sleep(Duration::from_millis(100));
                        }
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
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
) -> Result<DesktopInfoPayload, String> {
    ensure_known_window(&window)?;
    let (maximized, always_on_top) = read_main_window_flags(&app);
    Ok(state.info_payload(maximized, always_on_top))
}

#[tauri::command]
pub fn desktop_get_connection_config(
    window: WebviewWindow,
    state: State<'_, Arc<DesktopSharedState>>,
) -> Result<DesktopConnectionConfig, String> {
    ensure_main_window(&window)?;
    Ok(state.connection_config())
}

#[tauri::command]
pub async fn desktop_save_connection_config(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
    config: DesktopConnectionConfigInput,
) -> Result<DesktopInfoPayload, String> {
    ensure_main_window(&window)?;
    let mut config = config;
    if config.remote_token.trim().is_empty() {
        let current = state.current_profile();
        let reuse_token = match config.mode {
            DesktopMode::Local => true,
            DesktopMode::Remote => {
                normalize_remote_url(&config.remote_url).ok().as_deref()
                    == Some(current.remote_url.as_str())
            }
        };
        if reuse_token {
            config.remote_token = current.remote_token;
        }
    }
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
    window: WebviewWindow,
    state: State<'_, Arc<DesktopSharedState>>,
    remote_url: String,
    remote_token: String,
) -> Result<RemoteConnectionTestResult, String> {
    ensure_main_window(&window)?;
    let effective_token = if remote_token.trim().is_empty() {
        let current = state.current_profile();
        if !current.remote_token.trim().is_empty()
            && normalize_remote_url(&remote_url).ok().as_deref()
                == Some(current.remote_url.as_str())
        {
            current.remote_token
        } else {
            remote_token
        }
    } else {
        remote_token
    };
    test_remote_connection(&remote_url, &effective_token).await
}

#[tauri::command]
pub fn desktop_set_always_on_top(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
    enabled: bool,
) -> Result<bool, String> {
    ensure_main_window(&window)?;
    crate::window_state::set_main_always_on_top(&app, &state.data_dir, enabled)
}

#[tauri::command]
pub fn desktop_hide_window(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
    label: Option<String>,
) -> Result<(), String> {
    ensure_known_window(&window)?;
    if window.label() == APPROVAL_LABEL || label.as_deref() == Some(APPROVAL_LABEL) {
        crate::approval_window::dismiss(&app);
    } else {
        ensure_main_window(&window)?;
        crate::window_state::hide_main(&app, &state.data_dir);
    }
    Ok(())
}

#[tauri::command]
pub fn desktop_focus_main(window: WebviewWindow, app: AppHandle) -> Result<(), String> {
    ensure_known_window(&window)?;
    crate::window_state::show_main(&app);
    Ok(())
}

#[tauri::command]
pub async fn desktop_dismiss_approval_if_empty(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
) -> Result<(), String> {
    ensure_known_window(&window)?;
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
            let token_dir = state.panel_token_dir();
            let local_resp = tauri::async_runtime::spawn_blocking(move || {
                let panel_token = nexus_tray::http_client::read_panel_token(&token_dir);
                nexus_tray::http_client::get_with_token(
                    port,
                    "/api/approvals",
                    panel_token.as_deref(),
                    Duration::from_millis(400),
                )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_known_window_label_allows_only_main_and_approval() {
        assert!(ensure_known_window_label(MAIN_LABEL).is_ok());
        assert!(ensure_known_window_label(APPROVAL_LABEL).is_ok());
        assert!(ensure_known_window_label("popup").is_err());
        assert!(ensure_known_window_label("").is_err());
        assert!(ensure_known_window_label("MAIN").is_err());
    }
}
