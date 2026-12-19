//! 主工作台窗口几何状态持久化、多显示器越界校准与无边框沉浸式窗口管理。

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauri::window::Color;
use tauri::{AppHandle, Manager, Monitor, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

pub const MAIN_LABEL: &str = "main";

const STATE_FILE_NAME: &str = "desktop-window.json";
const DEFAULT_WIDTH: u32 = 1440;
const DEFAULT_HEIGHT: u32 = 900;
const MIN_WIDTH: u32 = 1020;
const MIN_HEIGHT: u32 = 660;
const MAX_FALLBACK_DIM: u32 = 16_384;
/// Windows 最小化窗口常见伪坐标（如 -32000），小于等于该阈值的坐标一律视为无效。
const MINIMIZED_COORD_THRESHOLD: i32 = -20_000;
const MAX_COORD_BOUND: i32 = 32_000;
const MIN_VISIBLE_OVERLAP_X: i64 = 120;
const TOP_DRAG_ALLOWANCE: i64 = 16;
const BOTTOM_DRAG_MARGIN: i64 = 48;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PersistedWindowState {
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
    #[serde(alias = "always_on_top")]
    pub always_on_top: bool,
}

impl Default for PersistedWindowState {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
            maximized: false,
            always_on_top: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LogicalWorkArea {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

fn state_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join(STATE_FILE_NAME)
}

fn is_valid_coord_pair(x: i32, y: i32) -> bool {
    x > MINIMIZED_COORD_THRESHOLD
        && y > MINIMIZED_COORD_THRESHOLD
        && x < MAX_COORD_BOUND
        && y < MAX_COORD_BOUND
}

fn is_reachable_on_monitor(x: i32, y: i32, width: u32, height: u32, mon: LogicalWorkArea) -> bool {
    let _ = height;
    let win_left = i64::from(x);
    let win_right = win_left + i64::from(width);
    let mon_left = i64::from(mon.x);
    let mon_right = mon_left + i64::from(mon.width);
    let overlap_x = win_right.min(mon_right) - win_left.max(mon_left);
    if overlap_x < MIN_VISIBLE_OVERLAP_X {
        return false;
    }

    let win_top = i64::from(y);
    let mon_top = i64::from(mon.y);
    let mon_bottom = mon_top + i64::from(mon.height);
    let max_top = (mon_bottom - BOTTOM_DRAG_MARGIN).max(mon_top);
    win_top >= mon_top - TOP_DRAG_ALLOWANCE && win_top <= max_top
}

fn calibrate_window_state(
    raw: PersistedWindowState,
    monitors: &[LogicalWorkArea],
) -> PersistedWindowState {
    let (max_w, max_h) = if monitors.is_empty() {
        (MAX_FALLBACK_DIM, MAX_FALLBACK_DIM)
    } else {
        let min_x = monitors.iter().map(|m| i64::from(m.x)).min().unwrap_or(0);
        let max_x = monitors
            .iter()
            .map(|m| i64::from(m.x) + i64::from(m.width))
            .max()
            .unwrap_or(i64::from(DEFAULT_WIDTH));
        let min_y = monitors.iter().map(|m| i64::from(m.y)).min().unwrap_or(0);
        let max_y = monitors
            .iter()
            .map(|m| i64::from(m.y) + i64::from(m.height))
            .max()
            .unwrap_or(i64::from(DEFAULT_HEIGHT));
        let union_w = u32::try_from((max_x - min_x).max(i64::from(MIN_WIDTH)))
            .unwrap_or(MAX_FALLBACK_DIM);
        let union_h = u32::try_from((max_y - min_y).max(i64::from(MIN_HEIGHT)))
            .unwrap_or(MAX_FALLBACK_DIM);
        (union_w.max(MIN_WIDTH), union_h.max(MIN_HEIGHT))
    };

    let mut width = raw.width.clamp(MIN_WIDTH, max_w);
    let mut height = raw.height.clamp(MIN_HEIGHT, max_h);

    let (x, y) = match (raw.x, raw.y) {
        (Some(px), Some(py)) if is_valid_coord_pair(px, py) => {
            if monitors.is_empty()
                || monitors
                    .iter()
                    .any(|&mon| is_reachable_on_monitor(px, py, width, height, mon))
            {
                (Some(px), Some(py))
            } else {
                (None, None)
            }
        }
        _ => (None, None),
    };

    // 居中打开时若首块屏幕工作区小于默认尺寸，收敛至首块屏幕工作区与最小尺寸之间
    if x.is_none()
        && let Some(primary) = monitors.first()
    {
        width = width.min(primary.width.max(MIN_WIDTH));
        height = height.min(primary.height.max(MIN_HEIGHT));
    }

    PersistedWindowState {
        x,
        y,
        width,
        height,
        maximized: raw.maximized,
        always_on_top: raw.always_on_top,
    }
}

fn load_persisted_state(data_dir: &Path) -> PersistedWindowState {
    let path = state_file_path(data_dir);
    let Ok(raw) = fs::read_to_string(path) else {
        return PersistedWindowState::default();
    };
    serde_json::from_str::<PersistedWindowState>(&raw).unwrap_or_default()
}

fn save_persisted_state(data_dir: &Path, state: &PersistedWindowState) {
    let _ = fs::create_dir_all(data_dir);
    let Ok(json) = serde_json::to_string_pretty(state) else {
        return;
    };
    let payload = format!("{json}\n");
    let target = state_file_path(data_dir);
    let tmp = data_dir.join(format!(".{STATE_FILE_NAME}.tmp.{}", std::process::id()));
    if fs::write(&tmp, &payload).is_ok() {
        if fs::rename(&tmp, &target).is_err() {
            let _ = fs::write(&target, &payload);
            let _ = fs::remove_file(&tmp);
        }
    } else {
        let _ = fs::write(&target, &payload);
    }
}

fn monitor_to_logical_rect(monitor: &Monitor) -> Option<LogicalWorkArea> {
    let scale = monitor.scale_factor();
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let work = monitor.work_area();
    let width = (f64::from(work.size.width) / scale).round() as u32;
    let height = (f64::from(work.size.height) / scale).round() as u32;
    if width == 0 || height == 0 {
        return None;
    }
    let x = (f64::from(work.position.x) / scale).round() as i32;
    let y = (f64::from(work.position.y) / scale).round() as i32;
    Some(LogicalWorkArea {
        x,
        y,
        width,
        height,
    })
}

fn collect_monitor_work_areas(app: &AppHandle) -> Vec<LogicalWorkArea> {
    let mut areas = Vec::new();
    if let Ok(Some(primary)) = app.primary_monitor()
        && let Some(rect) = monitor_to_logical_rect(&primary)
    {
        areas.push(rect);
    }
    if let Ok(monitors) = app.available_monitors() {
        for mon in &monitors {
            if let Some(rect) = monitor_to_logical_rect(mon)
                && !areas.contains(&rect)
            {
                areas.push(rect);
            }
        }
    }
    areas
}

fn update_state_from_window(win: &WebviewWindow, state: &mut PersistedWindowState) -> bool {
    if !win.is_visible().unwrap_or(false) || win.is_minimized().unwrap_or(false) {
        return false;
    }
    let maximized = win.is_maximized().unwrap_or(false);
    state.maximized = maximized;
    if let Ok(always_on_top) = win.is_always_on_top() {
        state.always_on_top = always_on_top;
    }

    // 非最大化状态下采集当前逻辑尺寸与坐标，避免最大化全屏尺寸覆盖常规还原尺寸
    if !maximized {
        let scale = win
            .scale_factor()
            .ok()
            .filter(|s| s.is_finite() && *s > 0.0)
            .unwrap_or(1.0);
        if let Ok(size) = win.inner_size() {
            let logical_w = (f64::from(size.width) / scale).round() as u32;
            let logical_h = (f64::from(size.height) / scale).round() as u32;
            if logical_w >= MIN_WIDTH && logical_h >= MIN_HEIGHT {
                state.width = logical_w;
                state.height = logical_h;
            }
        }
        if let Ok(pos) = win.outer_position() {
            let logical_x = (f64::from(pos.x) / scale).round() as i32;
            let logical_y = (f64::from(pos.y) / scale).round() as i32;
            if is_valid_coord_pair(logical_x, logical_y) {
                state.x = Some(logical_x);
                state.y = Some(logical_y);
            }
        }
    }
    true
}

/// 确保主工作台窗口已创建；若尚未创建则按持久化几何状态与跨平台无边框圆角规范构建。
pub fn ensure_main_window(
    app: &AppHandle,
    data_dir: &Path,
    start_minimized: bool,
) -> tauri::Result<WebviewWindow> {
    if let Some(existing) = app.get_webview_window(MAIN_LABEL) {
        if !start_minimized {
            show_main(app);
        }
        return Ok(existing);
    }

    let monitors = collect_monitor_work_areas(app);
    let persisted = calibrate_window_state(load_persisted_state(data_dir), &monitors);

    let builder = WebviewWindowBuilder::new(app, MAIN_LABEL, WebviewUrl::App("index.html".into()))
        .title("Nexus MCP")
        .inner_size(f64::from(persisted.width), f64::from(persisted.height))
        .min_inner_size(f64::from(MIN_WIDTH), f64::from(MIN_HEIGHT))
        .always_on_top(persisted.always_on_top)
        .visible(!start_minimized)
        .focused(!start_minimized)
        .background_color(Color(0xf4, 0xf5, 0xf8, 0xff));

    #[cfg(windows)]
    let builder = builder.additional_browser_args(crate::state::BROWSER_ARGS);

    let builder = match (persisted.x, persisted.y) {
        (Some(x), Some(y)) => builder.position(f64::from(x), f64::from(y)),
        _ => builder.center(),
    };

    #[cfg(not(target_os = "macos"))]
    let builder = builder.decorations(false).shadow(true);

    #[cfg(target_os = "macos")]
    let builder = builder
        .decorations(true)
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(tauri::LogicalPosition::new(14.0, 10.0));

    let win = builder.build()?;
    if persisted.maximized && !start_minimized {
        let _ = win.maximize();
    }
    if start_minimized {
        crate::webview_visibility::set_by_label(app, MAIN_LABEL, false);
    }
    Ok(win)
}

/// 唤醒主工作台窗口至前台并恢复内部 WebView 渲染。
pub fn show_main(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    {
        let _ = app.show();
    }
    if let Some(win) = app.get_webview_window(MAIN_LABEL) {
        let _ = win.unminimize();
        let _ = win.show();
        crate::webview_visibility::set_by_label(app, MAIN_LABEL, true);
        let _ = win.set_focus();
    }
}

/// 保存当前主工作台窗口几何状态后将其隐藏至后台，并暂停 WebView 渲染。
pub fn hide_main(app: &AppHandle, data_dir: &Path) {
    capture_and_save(app, data_dir);
    if let Some(win) = app.get_webview_window(MAIN_LABEL) {
        crate::webview_visibility::set_by_label(app, MAIN_LABEL, false);
        let _ = win.hide();
    }
}

/// 在主窗口可见且未处于最小化状态时采集尺寸、坐标、最大化与置顶状态并落盘至 desktop-window.json。
pub fn capture_and_save(app: &AppHandle, data_dir: &Path) {
    let Some(win) = app.get_webview_window(MAIN_LABEL) else {
        return;
    };
    let previous = load_persisted_state(data_dir);
    let mut state = previous.clone();
    if update_state_from_window(&win, &mut state) && state != previous {
        save_persisted_state(data_dir, &state);
    }
}

/// 切换主窗口置顶状态并同步更新 desktop-window.json。
pub fn set_main_always_on_top(
    app: &AppHandle,
    data_dir: &Path,
    enabled: bool,
) -> Result<bool, String> {
    let win = app
        .get_webview_window(MAIN_LABEL)
        .ok_or_else(|| "主工作台窗口尚未创建".to_string())?;
    win.set_always_on_top(enabled)
        .map_err(|err| format!("更新窗口置顶状态失败: {err}"))?;

    let mut state = load_persisted_state(data_dir);
    let _ = update_state_from_window(&win, &mut state);
    state.always_on_top = enabled;
    save_persisted_state(data_dir, &state);
    Ok(enabled)
}

/// 返回 (主窗口可见且未最小化, 主窗口处于激活焦点) 供独立授权小窗决策是否弹出。
pub fn is_main_visible_and_focused(app: &AppHandle) -> (bool, bool) {
    let Some(win) = app.get_webview_window(MAIN_LABEL) else {
        return (false, false);
    };
    let visible = win.is_visible().unwrap_or(false) && !win.is_minimized().unwrap_or(false);
    let focused = visible && win.is_focused().unwrap_or(false);
    (visible, focused)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_primary_monitor() -> LogicalWorkArea {
        LogicalWorkArea {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        }
    }

    #[test]
    fn default_and_persistence_roundtrip_work_in_temp_dir() {
        let dir = std::env::temp_dir().join(format!(
            "nexus-window-state-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();

        let initial = load_persisted_state(&dir);
        assert_eq!(initial, PersistedWindowState::default());
        assert_eq!(initial.width, 1440);
        assert_eq!(initial.height, 900);

        let custom = PersistedWindowState {
            x: Some(160),
            y: Some(90),
            width: 1520,
            height: 940,
            maximized: true,
            always_on_top: true,
        };
        save_persisted_state(&dir, &custom);
        let reloaded = load_persisted_state(&dir);
        assert_eq!(reloaded, custom);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn excludes_minimized_coordinates_and_clamps_minimum_size() {
        let monitors = [sample_primary_monitor()];
        let raw = PersistedWindowState {
            x: Some(-32_000),
            y: Some(-32_000),
            width: 640,
            height: 420,
            maximized: false,
            always_on_top: false,
        };
        let calibrated = calibrate_window_state(raw, &monitors);
        assert_eq!(calibrated.x, None);
        assert_eq!(calibrated.y, None);
        assert_eq!(calibrated.width, MIN_WIDTH);
        assert_eq!(calibrated.height, MIN_HEIGHT);

        let edge_minimized = PersistedWindowState {
            x: Some(-20_000),
            y: Some(120),
            ..PersistedWindowState::default()
        };
        let calibrated_edge = calibrate_window_state(edge_minimized, &monitors);
        assert_eq!(calibrated_edge.x, None);
        assert_eq!(calibrated_edge.y, None);
    }

    #[test]
    fn preserves_valid_secondary_monitor_and_recovers_unplugged_drift() {
        let primary = sample_primary_monitor();
        let left_secondary = LogicalWorkArea {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        };

        // 左侧副屏在线时，合法负坐标应原样保留
        let on_left = PersistedWindowState {
            x: Some(-1600),
            y: Some(60),
            width: 1440,
            height: 900,
            maximized: false,
            always_on_top: true,
        };
        let kept = calibrate_window_state(on_left.clone(), &[primary, left_secondary]);
        assert_eq!(kept.x, Some(-1600));
        assert_eq!(kept.y, Some(60));
        assert!(kept.always_on_top);

        // 拔掉左侧副屏后仅剩主屏，漂移在屏幕外的坐标自动清空以便居中打开
        let recovered = calibrate_window_state(on_left, &[primary]);
        assert_eq!(recovered.x, None);
        assert_eq!(recovered.y, None);

        // 顶部拖拽区完全漂移出屏幕下沿时同样重置坐标
        let buried = PersistedWindowState {
            x: Some(200),
            y: Some(1020),
            ..PersistedWindowState::default()
        };
        let recovered_buried = calibrate_window_state(buried, &[primary]);
        assert_eq!(recovered_buried.x, None);
        assert_eq!(recovered_buried.y, None);
    }
}
