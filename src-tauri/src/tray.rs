//! Tauri 2 跨平台系统托盘宿主：纯 Rust 内存合成 32x32 抗锯齿三色状态图标、
//! 快捷管控菜单、轮询状态同步与跨平台待授权系统通知。

use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use parking_lot::Mutex;
use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;

use nexus_tray::autostart;
use nexus_tray::http_client;
#[cfg(feature = "local-engine")]
use nexus_tray::server_proc::ManagedServer;
use nexus_tray::status_mapper::{LightColor, MappedStatus, map_status_json, unreachable_status};

use crate::profile::{DesktopMode, poll_remote_status, remote_api_request};
use crate::state::DesktopSharedState;

const TRAY_ID: &str = "nexus-main";
const ICON_SIZE: u32 = 32;

const MENU_OPEN_WORKBENCH: &str = "tray-open-workbench";
const MENU_RESTART_SERVICE: &str = "tray-restart-service";
const MENU_TOGGLE_TUNNEL: &str = "tray-toggle-tunnel";
const MENU_OPEN_LOGS: &str = "tray-open-logs";
const MENU_AUTOSTART: &str = "tray-autostart";
const MENU_QUIT: &str = "tray-quit";

static READY: AtomicBool = AtomicBool::new(false);
static TUNNEL_ITEM: Mutex<Option<MenuItem<tauri::Wry>>> = Mutex::new(None);
static AUTOSTART_ITEM: Mutex<Option<CheckMenuItem<tauri::Wry>>> = Mutex::new(None);

struct LastTraySnapshot {
    color: Option<LightColor>,
    tooltip: String,
    tunnel_text: String,
    tunnel_enabled: Option<bool>,
    autostart_checked: Option<bool>,
}

static LAST_SNAPSHOT: Mutex<LastTraySnapshot> = Mutex::new(LastTraySnapshot {
    color: None,
    tooltip: String::new(),
    tunnel_text: String::new(),
    tunnel_enabled: None,
    autostart_checked: None,
});

/// 返回系统托盘是否已就绪；未就绪时主窗口点关闭应直接退出进程而非隐藏至后台。
pub fn is_ready() -> bool {
    READY.load(Ordering::SeqCst)
}

fn tunnel_menu_spec(configured: bool, running: bool) -> (&'static str, bool) {
    let label = if running { "停止隧道" } else { "启动隧道" };
    (label, configured)
}

fn open_log_directory(app: &AppHandle, state: &DesktopSharedState) {
    let _ = fs::create_dir_all(&state.log_dir);
    let dir_str = state.log_dir.to_string_lossy().into_owned();
    if app
        .try_state::<tauri_plugin_opener::Opener<tauri::Wry>>()
        .is_some()
    {
        let _ = app.opener().open_path(dir_str, None::<&str>);
    } else {
        let _ = tauri_plugin_opener::open_path(dir_str, None::<&str>);
    }
}

fn restart_mcp_service_async(state: Arc<DesktopSharedState>) {
    let profile = state.current_profile();
    match profile.mode {
        DesktopMode::Remote => {
            tauri::async_runtime::spawn(async move {
                let _ = remote_api_request(
                    &state.remote_http,
                    &profile.remote_url,
                    &profile.remote_token,
                    "POST",
                    "/api/service",
                    Some(r#"{"action":"restart"}"#),
                )
                .await;
            });
        }
        DesktopMode::Local => {
            thread::spawn(move || {
                let panel_token = state.read_local_panel_token();
                let resp = http_client::post_json_with_token(
                    state.spec.panel_port,
                    "/api/service",
                    r#"{"action":"restart"}"#,
                    panel_token.as_deref(),
                    Duration::from_secs(5),
                );
                // 若本地面板未响应（协议层子进程已退出），由托盘宿主直接重新拉起受管协议层
                let panel_ok = matches!(resp, Ok(r) if r.status == 200);
                #[cfg(feature = "local-engine")]
                if !panel_ok
                    && !state.full_exit_requested.load(Ordering::SeqCst)
                    && let Ok(mut guard) = state.server.lock()
                {
                    if let Some(mut old) = guard.take()
                        && old.is_running()
                    {
                        let _ = old.shutdown(false, Duration::from_secs(2));
                    }
                    if let Ok(fresh) = ManagedServer::spawn(&state.spec) {
                        *guard = Some(fresh);
                    }
                }
                #[cfg(not(feature = "local-engine"))]
                let _ = panel_ok;
            });
        }
    }
}

fn toggle_tunnel_async(app: AppHandle, state: Arc<DesktopSharedState>) {
    let is_running = state.latest_status.lock().tunnel_running;
    let body = if is_running {
        r#"{"action":"stop"}"#
    } else {
        r#"{"action":"start"}"#
    };
    let profile = state.current_profile();
    match profile.mode {
        DesktopMode::Remote => {
            tauri::async_runtime::spawn(async move {
                let _ = remote_api_request(
                    &state.remote_http,
                    &profile.remote_url,
                    &profile.remote_token,
                    "POST",
                    "/api/tunnel",
                    Some(body),
                )
                .await;
                let mapped = poll_remote_status(
                    &state.remote_http,
                    &profile.remote_url,
                    &profile.remote_token,
                    state.spec.mcp_port,
                )
                .await;
                let auto_on = autostart::startup_dir()
                    .map(|d| autostart::is_enabled_in(&d))
                    .unwrap_or(false);
                *state.latest_status.lock() = mapped.clone();
                sync_tray_ui(&app, &mapped, auto_on);
            });
        }
        DesktopMode::Local => {
            thread::spawn(move || {
                let panel_token = state.read_local_panel_token();
                let _ = http_client::post_json_with_token(
                    state.spec.panel_port,
                    "/api/tunnel",
                    body,
                    panel_token.as_deref(),
                    Duration::from_secs(5),
                );
                let mapped = match http_client::get_with_token(
                    state.spec.panel_port,
                    "/api/status",
                    panel_token.as_deref(),
                    Duration::from_secs(5),
                ) {
                    Ok(resp) if resp.status == 200 => {
                        map_status_json(&resp.body, state.spec.mcp_port)
                    }
                    _ => unreachable_status(state.spec.mcp_port),
                };
                let auto_on = autostart::startup_dir()
                    .map(|d| autostart::is_enabled_in(&d))
                    .unwrap_or(false);
                *state.latest_status.lock() = mapped.clone();
                sync_tray_ui(&app, &mapped, auto_on);
            });
        }
    }
}

fn toggle_autostart_async(state: Arc<DesktopSharedState>) {
    thread::spawn(move || {
        let actual = match autostart::startup_dir() {
            Ok(dir) => {
                let target = !autostart::is_enabled_in(&dir);
                if let Err(err) = autostart::set_enabled_in(&dir, &state.self_exe, target) {
                    eprintln!("[nexus-desktop] 切换开机自启失败: {err}");
                }
                autostart::is_enabled_in(&dir)
            }
            Err(err) => {
                eprintln!("[nexus-desktop] 解析开机自启目录失败: {err}");
                false
            }
        };
        LAST_SNAPSHOT.lock().autostart_checked = Some(actual);
        let item = AUTOSTART_ITEM.lock().clone();
        if let Some(item) = item {
            let _ = item.set_checked(actual);
        }
    });
}

fn handle_menu_event(app: &AppHandle, menu_id: &str, state: &Arc<DesktopSharedState>) {
    match menu_id {
        MENU_OPEN_WORKBENCH => crate::window_state::show_main(app),
        MENU_RESTART_SERVICE => restart_mcp_service_async(Arc::clone(state)),
        MENU_TOGGLE_TUNNEL => toggle_tunnel_async(app.clone(), Arc::clone(state)),
        MENU_OPEN_LOGS => open_log_directory(app, state),
        MENU_AUTOSTART => toggle_autostart_async(Arc::clone(state)),
        MENU_QUIT => {
            state.shutdown_server(true);
            app.exit(0);
        }
        _ => {}
    }
}

/// 初始化并挂载跨平台系统托盘图标与菜单。
pub fn install(app: &AppHandle, state: &Arc<DesktopSharedState>) -> tauri::Result<()> {
    let initial_status = state.latest_status.lock().clone();
    let initial_autostart = autostart::startup_dir()
        .map(|d| autostart::is_enabled_in(&d))
        .unwrap_or(false);
    let (tunnel_text, tunnel_enabled) = tunnel_menu_spec(
        initial_status.tunnel_configured,
        initial_status.tunnel_running,
    );

    let open_workbench = MenuItem::with_id(app, MENU_OPEN_WORKBENCH, "打开工作台", true, None::<&str>)?;
    let restart_service =
        MenuItem::with_id(app, MENU_RESTART_SERVICE, "重启 MCP 服务", true, None::<&str>)?;
    let toggle_tunnel = MenuItem::with_id(
        app,
        MENU_TOGGLE_TUNNEL,
        tunnel_text,
        tunnel_enabled,
        None::<&str>,
    )?;
    let sep_1 = PredefinedMenuItem::separator(app)?;
    let open_logs = MenuItem::with_id(app, MENU_OPEN_LOGS, "打开日志目录", true, None::<&str>)?;
    let autostart_item = CheckMenuItem::with_id(
        app,
        MENU_AUTOSTART,
        "开机自启",
        true,
        initial_autostart,
        None::<&str>,
    )?;
    let sep_2 = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(
        app,
        MENU_QUIT,
        "退出（同时停止服务与隧道）",
        true,
        None::<&str>,
    )?;

    let menu = Menu::with_items(
        app,
        &[
            &open_workbench,
            &restart_service,
            &toggle_tunnel,
            &sep_1,
            &open_logs,
            &autostart_item,
            &sep_2,
            &quit,
        ],
    )?;

    *TUNNEL_ITEM.lock() = Some(toggle_tunnel);
    *AUTOSTART_ITEM.lock() = Some(autostart_item);
    {
        let mut snap = LAST_SNAPSHOT.lock();
        snap.color = Some(initial_status.color);
        snap.tooltip = initial_status.tooltip.clone();
        snap.tunnel_text = tunnel_text.to_string();
        snap.tunnel_enabled = Some(tunnel_enabled);
        snap.autostart_checked = Some(initial_autostart);
    }

    let state_for_menu = Arc::clone(state);
    TrayIconBuilder::with_id(TRAY_ID)
        .icon(render_status_icon(initial_status.color))
        .tooltip(&initial_status.tooltip)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app_handle, event| {
            handle_menu_event(app_handle, event.id().as_ref(), &state_for_menu);
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                crate::window_state::show_main(tray.app_handle());
            }
        })
        .build(app)?;

    READY.store(true, Ordering::SeqCst);
    Ok(())
}

fn sdf_rounded_box(px: f32, py: f32, cx: f32, cy: f32, half_w: f32, half_h: f32, radius: f32) -> f32 {
    let qx = (px - cx).abs() - (half_w - radius);
    let qy = (py - cy).abs() - (half_h - radius);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    outside + inside - radius
}

fn dist_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let vx = bx - ax;
    let vy = by - ay;
    let wx = px - ax;
    let wy = py - ay;
    let len_sq = vx * vx + vy * vy;
    let t = if len_sq > 0.0 {
        ((wx * vx + wy * vy) / len_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dx = px - (ax + t * vx);
    let dy = py - (ay + t * vy);
    (dx * dx + dy * dy).sqrt()
}

fn is_inside_n_glyph(px: f32, py: f32) -> bool {
    if !(7.8..=21.6).contains(&py) {
        return false;
    }
    let left_bar = (8.0..=10.8).contains(&px);
    let right_bar = (18.6..=21.4).contains(&px);
    let diag = dist_to_segment(px, py, 9.5, 8.8, 19.9, 20.6) <= 1.38;
    left_bar || right_bar || diag
}

fn sample_icon_subpixel(px: f32, py: f32, dot_rgb: (f32, f32, f32)) -> (f32, f32, f32, f32) {
    // 右下角三色状态圆点（圆心 24.5, 24.5）：带深色外环分隔底板与系统任务栏
    let dot_dx = px - 24.5;
    let dot_dy = py - 24.5;
    let dot_dist = (dot_dx * dot_dx + dot_dy * dot_dy).sqrt();
    if dot_dist <= 4.7 {
        return (dot_rgb.0, dot_rgb.1, dot_rgb.2, 1.0);
    }
    if dot_dist <= 6.4 {
        return (13.0, 16.0, 23.0, 1.0);
    }

    // 圆角品牌底板（范围 2..27.4，圆角半径 6.4）
    let box_sdf = sdf_rounded_box(px, py, 14.7, 14.7, 12.7, 12.7, 6.4);
    if box_sdf > 0.0 {
        return (0.0, 0.0, 0.0, 0.0);
    }

    if is_inside_n_glyph(px, py) {
        return (244.0, 246.0, 251.0, 1.0);
    }

    // 1px 内描边高光与深色渐变底板
    if box_sdf >= -1.05 {
        return (46.0, 53.0, 72.0, 1.0);
    }
    let grad = ((py - 2.0) / 25.4).clamp(0.0, 1.0);
    let r = 26.0 - 8.0 * grad;
    let g = 30.0 - 9.0 * grad;
    let b = 42.0 - 11.0 * grad;
    (r, g, b, 1.0)
}

/// 纯 Rust 合成 32x32 4x4 超采样抗锯齿圆角品牌底板 + 右下角三色状态灯 RGBA 图标。
pub fn render_status_icon(color: LightColor) -> Image<'static> {
    let dot_rgb = match color {
        LightColor::Green => (34.0, 197.0, 94.0),
        LightColor::Yellow => (245.0, 158.0, 11.0),
        LightColor::Red => (239.0, 68.0, 68.0),
    };

    let mut rgba = vec![0u8; (ICON_SIZE * ICON_SIZE * 4) as usize];
    let grid = 4u32;
    let samples = (grid * grid) as f32;

    for y in 0..ICON_SIZE {
        for x in 0..ICON_SIZE {
            let mut sum_r = 0.0f32;
            let mut sum_g = 0.0f32;
            let mut sum_b = 0.0f32;
            let mut sum_a = 0.0f32;

            for sy in 0..grid {
                for sx in 0..grid {
                    let px = x as f32 + (sx as f32 + 0.5) / grid as f32;
                    let py = y as f32 + (sy as f32 + 0.5) / grid as f32;
                    let (r, g, b, a) = sample_icon_subpixel(px, py, dot_rgb);
                    sum_r += r * a;
                    sum_g += g * a;
                    sum_b += b * a;
                    sum_a += a;
                }
            }

            let idx = ((y * ICON_SIZE + x) * 4) as usize;
            if sum_a > 0.0 {
                let alpha = (sum_a / samples).clamp(0.0, 1.0);
                rgba[idx] = (sum_r / sum_a).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 1] = (sum_g / sum_a).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 2] = (sum_b / sum_a).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 3] = (alpha * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    Image::new_owned(rgba, ICON_SIZE, ICON_SIZE)
}

/// 同步系统托盘提示文案、三色状态图标、隧道启停菜单项与开机自启勾选态。
pub fn sync_tray_ui(app: &AppHandle, mapped: &MappedStatus, autostart_enabled: bool) {
    if !is_ready() {
        return;
    }

    let (tunnel_text, tunnel_enabled) =
        tunnel_menu_spec(mapped.tunnel_configured, mapped.tunnel_running);

    let (color_changed, tooltip_changed, tunnel_text_changed, tunnel_enabled_changed, auto_changed) =
        {
            let mut snap = LAST_SNAPSHOT.lock();
            let c_changed = snap.color != Some(mapped.color);
            let tip_changed = snap.tooltip != mapped.tooltip;
            let t_text_changed = snap.tunnel_text != tunnel_text;
            let t_en_changed = snap.tunnel_enabled != Some(tunnel_enabled);
            let a_changed = snap.autostart_checked != Some(autostart_enabled);

            snap.color = Some(mapped.color);
            if tip_changed {
                snap.tooltip = mapped.tooltip.clone();
            }
            if t_text_changed {
                snap.tunnel_text = tunnel_text.to_string();
            }
            snap.tunnel_enabled = Some(tunnel_enabled);
            snap.autostart_checked = Some(autostart_enabled);

            (
                c_changed,
                tip_changed,
                t_text_changed,
                t_en_changed,
                a_changed,
            )
        };

    // 锁外执行主线程 UI 更新，避免与菜单事件回调交叉持锁
    if (color_changed || tooltip_changed)
        && let Some(tray) = app.tray_by_id(TRAY_ID)
    {
        if color_changed {
            let _ = tray.set_icon(Some(render_status_icon(mapped.color)));
        }
        if tooltip_changed {
            let _ = tray.set_tooltip(Some(&mapped.tooltip));
        }
    }

    if tunnel_text_changed || tunnel_enabled_changed {
        let item = TUNNEL_ITEM.lock().clone();
        if let Some(item) = item {
            if tunnel_text_changed {
                let _ = item.set_text(tunnel_text);
            }
            if tunnel_enabled_changed {
                let _ = item.set_enabled(tunnel_enabled);
            }
        }
    }

    if auto_changed {
        let item = AUTOSTART_ITEM.lock().clone();
        if let Some(item) = item {
            let _ = item.set_checked(autostart_enabled);
        }
    }
}

/// 发送跨平台待授权高危命令系统通知（未注册通知插件时安全跳过）。
pub fn notify_pending_approval(app: &AppHandle, title: &str, body: &str) {
    if app
        .try_state::<tauri_plugin_notification::Notification<tauri::Wry>>()
        .is_none()
    {
        return;
    }
    if let Err(err) = app.notification().builder().title(title).body(body).show() {
        eprintln!("[nexus-desktop] 发送待授权系统通知失败: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_status_icon_builds_distinct_32x32_rgba_for_three_colors() {
        let green = render_status_icon(LightColor::Green);
        let yellow = render_status_icon(LightColor::Yellow);
        let red = render_status_icon(LightColor::Red);

        assert_eq!(green.width(), 32);
        assert_eq!(green.height(), 32);
        assert_eq!(green.rgba().len(), 32 * 32 * 4);
        assert_ne!(green.rgba(), yellow.rgba());
        assert_ne!(yellow.rgba(), red.rgba());
        assert_ne!(green.rgba(), red.rgba());

        // 四角留白应完全透明，右下角状态灯中心 (24, 24) 应不透明且呈现对应主色
        assert_eq!(green.rgba()[3], 0);
        let dot_idx = ((24 * 32 + 24) * 4) as usize;
        assert_eq!(green.rgba()[dot_idx + 3], 255);
        assert!(green.rgba()[dot_idx + 1] > green.rgba()[dot_idx]);
        assert!(red.rgba()[dot_idx] > red.rgba()[dot_idx + 1]);
    }

    #[test]
    fn tunnel_menu_spec_matches_configured_and_running_states() {
        assert_eq!(tunnel_menu_spec(false, false), ("启动隧道", false));
        assert_eq!(tunnel_menu_spec(true, false), ("启动隧道", true));
        assert_eq!(tunnel_menu_spec(true, true), ("停止隧道", true));
    }
}
