//! Tauri 2 命令层：提供双模 API 转发（本地回环 / 远程 HTTP(S)）、连接模式切换与测试、窗口置顶显隐及审批小窗收起能力。

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

use crate::approval_window::APPROVAL_LABEL;
use crate::profile::{
    DesktopConnectionConfig, DesktopConnectionConfigInput, DesktopMode, PersistedDesktopProfile,
    RemoteConnectionTestResult, RemoteLoginInput, ensure_managed_local_node_paired,
    login_remote_account, normalize_api_path, normalize_remote_url, remote_api_request,
    save_profile, test_remote_connection, validate_connection_input, validate_http_method,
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

pub(crate) fn ensure_local_desktop_mode(mode: DesktopMode) -> Result<(), String> {
    match mode {
        DesktopMode::Local => Ok(()),
        DesktopMode::Remote => Err("远程模式下不支持打开本机系统目录选择框".to_string()),
    }
}

pub(crate) fn should_retry_local_panel_error(method: &str, kind: ErrorKind) -> bool {
    match kind {
        ErrorKind::ConnectionRefused => true,
        ErrorKind::TimedOut | ErrorKind::ConnectionReset => matches!(method, "GET" | "HEAD"),
        _ => false,
    }
}

static DESKTOP_FOLDER_PICKER_ACTIVE: AtomicBool = AtomicBool::new(false);

pub(crate) struct DesktopFolderPickerGuard;

impl DesktopFolderPickerGuard {
    pub(crate) fn try_acquire() -> Option<Self> {
        DESKTOP_FOLDER_PICKER_ACTIVE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for DesktopFolderPickerGuard {
    fn drop(&mut self) {
        DESKTOP_FOLDER_PICKER_ACTIVE.store(false, Ordering::Release);
    }
}

pub(crate) fn normalize_picker_title(raw: Option<&str>) -> String {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| "选择文件夹".to_string())
}

pub(crate) fn resolve_existing_initial_dir(raw: Option<&str>) -> Option<PathBuf> {
    let trimmed = raw.map(str::trim).filter(|s| !s.is_empty())?;
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return None;
    }
    let mut cursor = Some(path);
    while let Some(candidate) = cursor {
        if candidate.is_dir() {
            return Some(candidate.to_path_buf());
        }
        cursor = candidate.parent();
    }
    None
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
                return Err("审批小窗仅允许访问 /api/approvals 与 /api/status".to_string());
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
                                && should_retry_local_panel_error(valid_method, e.kind()) =>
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
pub async fn desktop_pick_folder(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
    title: Option<String>,
    default_path: Option<String>,
) -> Result<Option<String>, String> {
    ensure_main_window(&window)?;
    let prof = state.current_profile();
    if prof.mode == DesktopMode::Remote && !prof.attach_local_node {
        ensure_local_desktop_mode(prof.mode)?;
    }
    let Some(guard) = DesktopFolderPickerGuard::try_acquire() else {
        return Err(
            "DESKTOP_FOLDER_PICKER_BUSY: 当前已有一个系统目录选择框处于打开状态，请先完成或关闭后再试"
                .to_string(),
        );
    };
    let effective_title = normalize_picker_title(title.as_deref());
    let initial_dir = resolve_existing_initial_dir(default_path.as_deref());

    let picked = tauri::async_runtime::spawn_blocking(move || {
        let _guard = guard;
        let mut dialog = app
            .dialog()
            .file()
            .set_parent(&window)
            .set_title(&effective_title);
        if let Some(dir) = initial_dir {
            dialog = dialog.set_directory(dir);
        }
        dialog.blocking_pick_folder()
    })
    .await
    .map_err(|e| format!("打开系统目录选择框失败：{e}"))?;

    match picked {
        Some(file_path) => file_path
            .into_path()
            .map(|p| Some(p.to_string_lossy().into_owned()))
            .map_err(|e| format!("解析所选目录路径失败：{e}")),
        None => Ok(None),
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
    {
        let current = state.current_profile();
        let same_url = match config.mode {
            DesktopMode::Local => true,
            DesktopMode::Remote => {
                normalize_remote_url(&config.remote_url).ok().as_deref()
                    == Some(current.remote_url.as_str())
            }
        };
        if same_url {
            if config.remote_token.trim().is_empty() {
                config.remote_token = current.remote_token;
            }
            if config.remote_username.trim().is_empty() {
                config.remote_username = current.remote_username;
            }
            if config.remote_role.trim().is_empty() {
                config.remote_role = current.remote_role;
            }
        }
    }
    let next = validate_connection_input(config)?;
    let force_restart_local_node = if next.mode == DesktopMode::Remote && next.attach_local_node {
        ensure_managed_local_node_paired(
            &state.remote_http,
            &next.remote_url,
            &next.remote_token,
            &state.data_dir,
        )
        .await?
    } else {
        false
    };
    let shared = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        shared.apply_connection_profile_with_node_reload(next, force_restart_local_node)
    })
    .await
    .map_err(|err| err.to_string())??;

    let (maximized, always_on_top) = read_main_window_flags(&app);
    let payload = state.info_payload(maximized, always_on_top);
    let _ = app.emit("desktop://connection-changed", &payload);
    Ok(payload)
}

#[tauri::command]
pub async fn desktop_login_remote(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
    input: RemoteLoginInput,
) -> Result<DesktopInfoPayload, String> {
    ensure_main_window(&window)?;
    let outcome = login_remote_account(
        &state.remote_http,
        &input.server_url,
        &input.username,
        &input.password,
    )
    .await?;

    let force_restart_local_node = if input.attach_local_node {
        ensure_managed_local_node_paired(
            &state.remote_http,
            &outcome.space_url,
            &outcome.session_token,
            &state.data_dir,
        )
        .await?
    } else {
        false
    };

    let next = PersistedDesktopProfile {
        mode: DesktopMode::Remote,
        remote_url: outcome.space_url,
        remote_token: outcome.session_token,
        remote_username: outcome.username,
        remote_role: outcome.role,
        attach_local_node: input.attach_local_node,
    };
    let shared = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        shared.apply_connection_profile_with_node_reload(next, force_restart_local_node)
    })
    .await
    .map_err(|err| err.to_string())??;

    let (maximized, always_on_top) = read_main_window_flags(&app);
    let payload = state.info_payload(maximized, always_on_top);
    let _ = app.emit("desktop://connection-changed", &payload);
    Ok(payload)
}

#[tauri::command]
pub async fn desktop_change_remote_password(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
    current_password: String,
    new_password: String,
) -> Result<bool, String> {
    ensure_main_window(&window)?;
    let prof = state.current_profile();
    if prof.mode != DesktopMode::Remote || prof.remote_token.trim().is_empty() {
        return Err("当前未登录远端服务端".to_string());
    }
    let body = serde_json::json!({
        "currentPassword": current_password,
        "newPassword": new_password,
    })
    .to_string();
    let (status, resp_body) = remote_api_request(
        &state.remote_http,
        &prof.remote_url,
        &prof.remote_token,
        "POST",
        "/api/auth/change-password",
        Some(&body),
    )
    .await?;
    let parsed: serde_json::Value = serde_json::from_str(&resp_body).unwrap_or(serde_json::Value::Null);
    if status != 200 {
        let msg = parsed
            .get("error")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| format!("修改密码失败（HTTP {status}）"));
        return Err(msg);
    }
    if let Some(new_tok) = parsed
        .get("sessionToken")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mut updated = state.current_profile();
        updated.remote_token = new_tok.to_string();
        save_profile(&state.data_dir, &updated)?;
        *state.profile.lock() = updated;
        let (maximized, always_on_top) = read_main_window_flags(&app);
        let payload = state.info_payload(maximized, always_on_top);
        let _ = app.emit("desktop://connection-changed", &payload);
    }
    Ok(true)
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

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserExtensionOpenResult {
    pub opened: bool,
    pub url: String,
    pub browser_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BrowserKind {
    Chrome,
    Edge,
}

fn resolve_extension_settings_target(
    target: &str,
) -> Result<(BrowserKind, &'static str, &'static str), String> {
    match target.trim() {
        "chrome-tampermonkey" => Ok((
            BrowserKind::Chrome,
            "Google Chrome",
            "chrome://extensions/?id=dhdgffkkebhmkfjojejmpbldmpobfkfo",
        )),
        "chrome-extensions" => Ok((BrowserKind::Chrome, "Google Chrome", "chrome://extensions/")),
        "edge-tampermonkey" => Ok((
            BrowserKind::Edge,
            "Microsoft Edge",
            "edge://extensions/?id=iikmkjmpaadaobahmlepeloendndfphd",
        )),
        "edge-extensions" => Ok((BrowserKind::Edge, "Microsoft Edge", "edge://extensions/")),
        other => Err(format!("不支持的浏览器扩展设置跳转目标：{other}")),
    }
}

#[cfg(target_os = "windows")]
fn spawn_browser_with_internal_url(kind: BrowserKind, url: &str) -> bool {
    let rel_subpaths: &[&str] = match kind {
        BrowserKind::Chrome => &["Google\\Chrome\\Application\\chrome.exe"],
        BrowserKind::Edge => &["Microsoft\\Edge\\Application\\msedge.exe"],
    };
    let mut candidates: Vec<PathBuf> = Vec::new();
    for env_key in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"] {
        if let Ok(base) = std::env::var(env_key) {
            let trimmed = base.trim();
            if !trimmed.is_empty() {
                for rel in rel_subpaths {
                    candidates.push(PathBuf::from(trimmed).join(rel));
                }
            }
        }
    }
    for exe in candidates {
        if exe.is_file() && Command::new(&exe).arg(url).spawn().is_ok() {
            return true;
        }
    }
    let fallback_name = match kind {
        BrowserKind::Chrome => "chrome.exe",
        BrowserKind::Edge => "msedge.exe",
    };
    Command::new(fallback_name).arg(url).spawn().is_ok()
}

#[cfg(target_os = "macos")]
fn spawn_browser_with_internal_url(kind: BrowserKind, url: &str) -> bool {
    let app_name = match kind {
        BrowserKind::Chrome => "Google Chrome",
        BrowserKind::Edge => "Microsoft Edge",
    };
    let app_bundle = format!("{app_name}.app");
    let has_app = Path::new("/Applications").join(&app_bundle).exists()
        || std::env::var("HOME")
            .ok()
            .map(|h| PathBuf::from(h).join("Applications").join(&app_bundle).exists())
            .unwrap_or(false);
    if !has_app {
        return false;
    }
    Command::new("/usr/bin/open")
        .args(["-a", app_name, url])
        .spawn()
        .is_ok()
}

#[cfg(all(unix, not(target_os = "macos")))]
fn spawn_browser_with_internal_url(kind: BrowserKind, url: &str) -> bool {
    let bins: &[&str] = match kind {
        BrowserKind::Chrome => &[
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
        ],
        BrowserKind::Edge => &["microsoft-edge", "microsoft-edge-stable"],
    };
    for bin in bins {
        if Command::new(bin).arg(url).spawn().is_ok() {
            return true;
        }
    }
    false
}

#[tauri::command]
pub fn desktop_open_browser_extension_settings(
    window: WebviewWindow,
    target: String,
) -> Result<BrowserExtensionOpenResult, String> {
    ensure_main_window(&window)?;
    let (kind, browser_name, url) = resolve_extension_settings_target(&target)?;
    let opened = spawn_browser_with_internal_url(kind, url);
    Ok(BrowserExtensionOpenResult {
        opened,
        url: url.to_string(),
        browser_name: browser_name.to_string(),
    })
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

    #[test]
    fn local_panel_retry_policy_blocks_non_idempotent_timeout_and_reset() {
        // ConnectionRefused 表示连接未建立、请求未送达，任何方法均可安全重试
        for method in ["GET", "HEAD", "POST", "PUT", "DELETE", "PATCH"] {
            assert!(
                should_retry_local_panel_error(method, ErrorKind::ConnectionRefused),
                "{method} should retry on ConnectionRefused"
            );
        }

        // TimedOut 与 ConnectionReset 仅对只读幂等方法 GET / HEAD 允许重试
        for kind in [ErrorKind::TimedOut, ErrorKind::ConnectionReset] {
            assert!(should_retry_local_panel_error("GET", kind));
            assert!(should_retry_local_panel_error("HEAD", kind));
            for non_idempotent in ["POST", "PUT", "DELETE", "PATCH"] {
                assert!(
                    !should_retry_local_panel_error(non_idempotent, kind),
                    "{non_idempotent} must NOT retry on {kind:?}"
                );
            }
        }

        // 非网络瞬断错误一律不重试
        assert!(!should_retry_local_panel_error("GET", ErrorKind::PermissionDenied));
        assert!(!should_retry_local_panel_error("POST", ErrorKind::InvalidInput));
    }

    #[test]
    fn resolve_existing_initial_dir_walks_up_and_rejects_relative() {
        assert_eq!(resolve_existing_initial_dir(None), None);
        assert_eq!(resolve_existing_initial_dir(Some("")), None);
        assert_eq!(resolve_existing_initial_dir(Some("   ")), None);
        assert_eq!(resolve_existing_initial_dir(Some("relative/path")), None);

        let unique = format!(
            "nexus-picker-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let root = std::env::temp_dir().join(unique);
        let existing_sub = root.join("sub");
        let existing_file = existing_sub.join("note.txt");
        std::fs::create_dir_all(&existing_sub).expect("create temp dir");
        std::fs::write(&existing_file, "ok").expect("create temp file");

        assert_eq!(
            resolve_existing_initial_dir(Some(&existing_sub.to_string_lossy())),
            Some(existing_sub.clone())
        );
        assert_eq!(
            resolve_existing_initial_dir(Some(&existing_file.to_string_lossy())),
            Some(existing_sub.clone())
        );
        let missing_deep = existing_sub.join("nonexistent-a").join("nonexistent-b");
        assert_eq!(
            resolve_existing_initial_dir(Some(&missing_deep.to_string_lossy())),
            Some(existing_sub.clone())
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn desktop_folder_picker_guard_enforces_single_flight_and_releases_on_drop() {
        let first = DesktopFolderPickerGuard::try_acquire();
        assert!(first.is_some(), "first acquire should succeed");
        assert!(
            DesktopFolderPickerGuard::try_acquire().is_none(),
            "second acquire while held must fail"
        );
        drop(first);
        assert!(
            DesktopFolderPickerGuard::try_acquire().is_some(),
            "acquire after drop should succeed"
        );
    }

    #[test]
    fn normalize_picker_title_falls_back_to_default() {
        assert_eq!(normalize_picker_title(None), "选择文件夹");
        assert_eq!(normalize_picker_title(Some("")), "选择文件夹");
        assert_eq!(normalize_picker_title(Some("   \t\n  ")), "选择文件夹");
        assert_eq!(
            normalize_picker_title(Some("  选择默认工作区目录  ")),
            "选择默认工作区目录"
        );
    }

    #[test]
    fn ensure_local_desktop_mode_rejects_remote() {
        assert!(ensure_local_desktop_mode(DesktopMode::Local).is_ok());
        assert!(ensure_local_desktop_mode(DesktopMode::Remote).is_err());
    }

    #[test]
    fn resolve_extension_settings_target_allows_only_whitelisted_urls() {
        let (k1, b1, u1) = resolve_extension_settings_target("chrome-tampermonkey").unwrap();
        assert_eq!(k1, BrowserKind::Chrome);
        assert_eq!(b1, "Google Chrome");
        assert_eq!(
            u1,
            "chrome://extensions/?id=dhdgffkkebhmkfjojejmpbldmpobfkfo"
        );

        let (k2, b2, u2) = resolve_extension_settings_target("edge-tampermonkey").unwrap();
        assert_eq!(k2, BrowserKind::Edge);
        assert_eq!(b2, "Microsoft Edge");
        assert_eq!(
            u2,
            "edge://extensions/?id=iikmkjmpaadaobahmlepeloendndfphd"
        );

        assert!(resolve_extension_settings_target("chrome://settings").is_err());
        assert!(resolve_extension_settings_target("javascript:alert(1)").is_err());
    }
}
