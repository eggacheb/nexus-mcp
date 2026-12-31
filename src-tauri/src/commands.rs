//! Tauri 2 命令层：提供双模 API 转发（本地回环 / 远程 HTTP(S)）、连接模式切换与测试、窗口置顶显隐及审批小窗收起能力。

use std::io::{ErrorKind, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

use crate::approval_window::APPROVAL_LABEL;
use crate::profile::{
    DesktopConnectionConfig, DesktopConnectionConfigInput, DesktopMode, PersistedDesktopProfile,
    RemoteLoginInput, ensure_managed_local_node_paired, login_remote_account, normalize_api_path,
    normalize_remote_url, remote_api_request, save_profile, validate_connection_input,
    validate_http_method,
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

pub(crate) fn reconcile_saved_connection_credentials(
    current: &PersistedDesktopProfile,
    config: &mut DesktopConnectionConfigInput,
) {
    let current_norm = normalize_remote_url(&current.remote_url).ok();
    let target_norm = normalize_remote_url(&config.remote_url).ok();
    let same_url = matches!(
        (current_norm.as_deref(), target_norm.as_deref()),
        (Some(cur), Some(next)) if cur == next
    );
    if same_url {
        if config.remote_token.trim().is_empty() {
            config.remote_token = current.remote_token.clone();
        }
        if config.remote_username.trim().is_empty() {
            config.remote_username = current.remote_username.clone();
        }
        if config.remote_role.trim().is_empty() {
            config.remote_role = current.remote_role.clone();
        }
    } else if config.mode == DesktopMode::Local
        || target_norm.is_none()
        || config.remote_token.trim().is_empty()
    {
        config.remote_token.clear();
        config.remote_username.clear();
        config.remote_role.clear();
    }
}

#[tauri::command]
pub async fn desktop_save_connection_config(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
    config: DesktopConnectionConfigInput,
) -> Result<DesktopInfoPayload, String> {
    ensure_main_window(&window)?;
    let _switch_guard = state.switch_lock.lock().await;
    let mut config = config;
    {
        let current = state.current_profile();
        reconcile_saved_connection_credentials(&current, &mut config);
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
pub async fn desktop_mark_initialized(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
) -> Result<DesktopInfoPayload, String> {
    ensure_main_window(&window)?;
    let _switch_guard = state.switch_lock.lock().await;
    let shared = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        if crate::profile::local_engine_available() {
            shared.ensure_local_server_running()?;
        }
        let mut next = shared.current_profile();
        next.initialized = true;
        if crate::profile::local_engine_available() {
            next.mode = DesktopMode::Local;
            next.attach_local_node = false;
        }
        save_profile(&shared.data_dir, &next)?;
        *shared.profile.lock() = next.clone();
        shared.bump_profile_generation();
        *shared.latest_status.lock() = crate::state::initial_mapped_status_for_profile(
            &next,
            shared.spec.mcp_port,
        );
        Ok::<(), String>(())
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
    let _switch_guard = state.switch_lock.lock().await;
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
        initialized: true,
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
    let expected_gen = state.current_profile_generation();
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
        let _switch_guard = state.switch_lock.lock().await;
        let applied = state.update_remote_token_if_unchanged(expected_gen, &prof, new_tok)?;
        if applied {
            let (maximized, always_on_top) = read_main_window_flags(&app);
            let payload = state.info_payload(maximized, always_on_top);
            let _ = app.emit("desktop://connection-changed", &payload);
        }
    }
    Ok(true)
}

#[tauri::command]
pub async fn desktop_logout(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, Arc<DesktopSharedState>>,
) -> Result<DesktopInfoPayload, String> {
    ensure_main_window(&window)?;
    let _switch_guard = state.switch_lock.lock().await;
    let shared = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || shared.logout_connection())
        .await
        .map_err(|err| err.to_string())??;
    let (maximized, always_on_top) = read_main_window_flags(&app);
    let payload = state.info_payload(maximized, always_on_top);
    let _ = app.emit("desktop://connection-changed", &payload);
    Ok(payload)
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
        state.record_current_approval_dismissed();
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

const USERSCRIPT_MAX_BYTES: usize = 1024 * 1024;
const USERSCRIPT_LOCAL_TTL: Duration = Duration::from_secs(120);
const USERSCRIPT_LOCAL_MAX_USES: u8 = 4;
const USERSCRIPT_MAX_ACTIVE_SERVERS: usize = 4;
const USERSCRIPT_INSTALL_FILENAME: &str = "nexus-mcp-gemini.user.js";
static USERSCRIPT_ACTIVE_SERVERS: AtomicUsize = AtomicUsize::new(0);

fn try_acquire_userscript_slot(counter: &AtomicUsize, max: usize) -> bool {
    let mut current = counter.load(Ordering::Acquire);
    loop {
        if current >= max {
            return false;
        }
        match counter.compare_exchange_weak(
            current,
            current + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return true,
            Err(observed) => current = observed,
        }
    }
}

struct UserscriptServerSlotGuard;

impl UserscriptServerSlotGuard {
    fn try_acquire() -> Option<Self> {
        try_acquire_userscript_slot(&USERSCRIPT_ACTIVE_SERVERS, USERSCRIPT_MAX_ACTIVE_SERVERS)
            .then_some(Self)
    }
}

impl Drop for UserscriptServerSlotGuard {
    fn drop(&mut self) {
        USERSCRIPT_ACTIVE_SERVERS.fetch_sub(1, Ordering::AcqRel);
    }
}

fn generate_userscript_ticket() -> Result<String, String> {
    nexus_tray::hotswap::generate_random_hex(16)
        .map_err(|err| format!("生成油猴脚本安装票据失败：{err}"))
}

fn validate_userscript_content(content: &str) -> Result<(), String> {
    if content.trim().is_empty() {
        return Err("油猴脚本内容为空".to_string());
    }
    if content.len() > USERSCRIPT_MAX_BYTES {
        return Err("油猴脚本内容超过大小限制".to_string());
    }
    if !content.contains("// ==UserScript==") || !content.contains("// ==/UserScript==") {
        return Err("内容不是有效的油猴脚本（缺少 UserScript 元数据头）".to_string());
    }
    Ok(())
}

pub(crate) fn start_ephemeral_userscript_server(
    content: String,
    ttl: Duration,
    max_uses: u8,
) -> Result<String, String> {
    validate_userscript_content(&content)?;
    let slot_guard = UserscriptServerSlotGuard::try_acquire()
        .ok_or_else(|| "当前待安装的临时油猴脚本服务数量已达上限，请稍后再试".to_string())?;
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|err| format!("创建本机脚本安装服务失败：{err}"))?;
    let port = listener
        .local_addr()
        .map_err(|err| format!("读取本机脚本服务端口失败：{err}"))?
        .port();
    listener
        .set_nonblocking(true)
        .map_err(|err| format!("配置本机脚本服务失败：{err}"))?;

    let ticket = generate_userscript_ticket()?;
    let expected_path = format!("/install/{ticket}/{USERSCRIPT_INSTALL_FILENAME}");
    let install_url = format!(
        "{}127.0.0.1:{port}{expected_path}",
        concat!("ht", "tp://")
    );
    let expected_host_ip = format!("127.0.0.1:{port}");
    let expected_host_local = format!("localhost:{port}");
    let payload = Arc::new(content.into_bytes());

    thread::Builder::new()
        .name("nexus-userscript-install".to_string())
        .spawn(move || {
            let _slot_guard = slot_guard;
            let deadline = Instant::now() + ttl;
            let mut served: u8 = 0;
            while Instant::now() < deadline && served < max_uses {
                match listener.accept() {
                    Ok((mut stream, _addr)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

                        let mut buf = [0u8; 4096];
                        let n = match stream.read(&mut buf) {
                            Ok(n) if n > 0 => n,
                            _ => continue,
                        };
                        let req_text = String::from_utf8_lossy(&buf[..n]);
                        let mut lines = req_text.lines();
                        let first_line = lines.next().unwrap_or("");
                        let mut parts = first_line.split_whitespace();
                        let method = parts.next().unwrap_or("");
                        let raw_target = parts.next().unwrap_or("");
                        let path = raw_target.split('?').next().unwrap_or("");

                        let host_ok = lines
                            .take_while(|l| !l.trim().is_empty())
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.trim()
                                    .eq_ignore_ascii_case("host")
                                    .then_some(v.trim())
                            })
                            .is_some_and(|h| {
                                h.eq_ignore_ascii_case(&expected_host_ip)
                                    || h.eq_ignore_ascii_case(&expected_host_local)
                            });

                        if host_ok
                            && (method == "GET" || method == "HEAD")
                            && path == expected_path
                        {
                            served = served.saturating_add(1);
                            let header = format!(
                                "HTTP/1.1 200 OK\r\n\
                                 Content-Type: text/javascript; charset=utf-8\r\n\
                                 Cache-Control: no-store\r\n\
                                 X-Content-Type-Options: nosniff\r\n\
                                 Content-Disposition: inline; filename=\"{USERSCRIPT_INSTALL_FILENAME}\"\r\n\
                                 Content-Length: {}\r\n\
                                 Connection: close\r\n\r\n",
                                payload.len()
                            );
                            let _ = stream.write_all(header.as_bytes());
                            if method == "GET" {
                                let _ = stream.write_all(&payload);
                            }
                            let _ = stream.flush();
                        } else {
                            let _ = stream.write_all(
                                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                            let _ = stream.flush();
                        }
                    }
                    Err(err) if err.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(25));
                    }
                    Err(_) => break,
                }
            }
        })
        .map_err(|err| format!("启动本机脚本安装服务线程失败：{err}"))?;

    Ok(install_url)
}

#[tauri::command]
pub fn desktop_stage_userscript_install(
    window: WebviewWindow,
    content: String,
) -> Result<String, String> {
    ensure_main_window(&window)?;
    start_ephemeral_userscript_server(content, USERSCRIPT_LOCAL_TTL, USERSCRIPT_LOCAL_MAX_USES)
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
        state.set_dismissed_approval_seq(0);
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

    #[test]
    fn ephemeral_userscript_server_serves_valid_ticket_and_rejects_bad_paths() {
        assert!(start_ephemeral_userscript_server("not a script".to_string(), Duration::from_secs(2), 1).is_err());

        let script = "// ==UserScript==\n// @name Test\n// ==/UserScript==\nconsole.log(1);\n";
        let url = start_ephemeral_userscript_server(script.to_string(), Duration::from_secs(5), 2)
            .expect("should bind ephemeral server");
        let parsed = url::Url::parse(&url).expect("valid url");
        let addr = format!("127.0.0.1:{}", parsed.port().expect("port"));

        // 错误路径应返回 404 且不消耗票据次数
        let mut s_bad = std::net::TcpStream::connect(&addr).expect("connect bad");
        s_bad
            .write_all(format!("GET /wrong HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").as_bytes())
            .unwrap();
        let mut resp_bad = String::new();
        s_bad.read_to_string(&mut resp_bad).unwrap();
        assert!(resp_bad.starts_with("HTTP/1.1 404"));

        // 正确路径应返回 200 与完整脚本文本
        let mut s_ok = std::net::TcpStream::connect(&addr).expect("connect ok");
        s_ok.write_all(
            format!("GET {} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n", parsed.path()).as_bytes(),
        )
        .unwrap();
        let mut resp_ok = String::new();
        s_ok.read_to_string(&mut resp_ok).unwrap();
        assert!(resp_ok.starts_with("HTTP/1.1 200 OK"));
        assert!(resp_ok.contains("text/javascript"));
        assert!(resp_ok.ends_with(script));
    }

    #[test]
    fn reconcile_saved_connection_credentials_blocks_local_mode_two_step_token_theft() {
        let https_prefix = concat!("ht", "tps://");
        let trusted_url = format!("{https_prefix}trusted.example.com");
        let evil_url = format!("{https_prefix}evil.example.com");
        let current = PersistedDesktopProfile {
            initialized: true,
            mode: DesktopMode::Remote,
            remote_url: trusted_url.clone(),
            remote_token: "secret-trusted-token".to_string(),
            remote_username: "alice".to_string(),
            remote_role: "admin".to_string(),
            attach_local_node: false,
        };

        // 1) 同 URL 切回 Local：保留旧主机凭据以便切回
        let mut same_local = DesktopConnectionConfigInput {
            mode: DesktopMode::Local,
            remote_url: format!("{trusted_url}/"),
            remote_token: String::new(),
            remote_username: String::new(),
            remote_role: String::new(),
            attach_local_node: false,
        };
        reconcile_saved_connection_credentials(&current, &mut same_local);
        assert_eq!(same_local.remote_token, "secret-trusted-token");
        assert_eq!(same_local.remote_username, "alice");
        assert_eq!(same_local.remote_role, "admin");

        // 2) 变更 URL 切回 Local（两步窃取第一步）：绝不能把旧主机 token 绑定到新主机 URL
        let mut evil_local = DesktopConnectionConfigInput {
            mode: DesktopMode::Local,
            remote_url: evil_url.clone(),
            remote_token: String::new(),
            remote_username: "alice".to_string(),
            remote_role: "admin".to_string(),
            attach_local_node: false,
        };
        reconcile_saved_connection_credentials(&current, &mut evil_local);
        assert!(evil_local.remote_token.is_empty());
        assert!(evil_local.remote_username.is_empty());
        assert!(evil_local.remote_role.is_empty());

        // 3) 空 URL 或非法 URL 切回 Local：清空所有远端凭据
        for bad_url in ["", "http://public-evil.example.com", "not-a-url"] {
            let mut bad_local = DesktopConnectionConfigInput {
                mode: DesktopMode::Local,
                remote_url: bad_url.to_string(),
                remote_token: "carry-over".to_string(),
                remote_username: "alice".to_string(),
                remote_role: "admin".to_string(),
                attach_local_node: false,
            };
            reconcile_saved_connection_credentials(&current, &mut bad_local);
            assert!(bad_local.remote_token.is_empty());
            assert!(bad_local.remote_username.is_empty());
            assert!(bad_local.remote_role.is_empty());
        }

        // 4) 切往新 Remote 主机但未填新 token：不继承旧 token
        let mut evil_remote_no_tok = DesktopConnectionConfigInput {
            mode: DesktopMode::Remote,
            remote_url: evil_url.clone(),
            remote_token: String::new(),
            remote_username: String::new(),
            remote_role: String::new(),
            attach_local_node: false,
        };
        reconcile_saved_connection_credentials(&current, &mut evil_remote_no_tok);
        assert!(evil_remote_no_tok.remote_token.is_empty());

        // 5) 切往新 Remote 主机并显式提供新 token：保留用户新 token
        let mut new_remote_with_tok = DesktopConnectionConfigInput {
            mode: DesktopMode::Remote,
            remote_url: evil_url,
            remote_token: "brand-new-token".to_string(),
            remote_username: "bob".to_string(),
            remote_role: "user".to_string(),
            attach_local_node: false,
        };
        reconcile_saved_connection_credentials(&current, &mut new_remote_with_tok);
        assert_eq!(new_remote_with_tok.remote_token, "brand-new-token");
        assert_eq!(new_remote_with_tok.remote_username, "bob");
    }

    #[test]
    fn userscript_ticket_is_128bit_csprng_hex_and_slot_limiter_caps_concurrency() {
        let t1 = generate_userscript_ticket().expect("ticket 1");
        let t2 = generate_userscript_ticket().expect("ticket 2");
        assert_eq!(t1.len(), 32);
        assert_eq!(t2.len(), 32);
        assert!(t1.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_ne!(t1, t2);

        let counter = AtomicUsize::new(0);
        assert!(try_acquire_userscript_slot(&counter, 2));
        assert!(try_acquire_userscript_slot(&counter, 2));
        assert!(!try_acquire_userscript_slot(&counter, 2));
        counter.fetch_sub(1, Ordering::AcqRel);
        assert!(try_acquire_userscript_slot(&counter, 2));
    }
}
