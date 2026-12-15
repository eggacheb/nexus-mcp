//! 平台无关的托盘 UI 后端抽象：统一 Windows 系统托盘与 macOS 菜单栏的图标状态、菜单项与事件分发。

use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayColor {
    Green,
    Yellow,
    Red,
}

#[derive(Debug, Clone)]
pub struct TrayUiState {
    pub color: TrayColor,
    pub tooltip: String,
    pub tunnel_configured: bool,
    pub tunnel_running: bool,
    pub autostart_enabled: bool,
}

impl Default for TrayUiState {
    fn default() -> Self {
        Self {
            color: TrayColor::Yellow,
            tooltip: "nexus-mcp 启动中…".to_string(),
            tunnel_configured: false,
            tunnel_running: false,
            autostart_enabled: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    OpenPanel,
    RestartService,
    ToggleTunnel,
    OpenLogs,
    ToggleAutostart,
    Exit,
}

pub trait TrayHandleBackend: Send + Sync {
    fn update(&self, state: TrayUiState);
    fn notify_approval(&self, title: &str, body: &str);
    fn quit(&self);
}

#[derive(Clone)]
pub struct TrayHandle {
    inner: Arc<dyn TrayHandleBackend>,
}

impl TrayHandle {
    pub fn new(inner: Arc<dyn TrayHandleBackend>) -> Self {
        Self { inner }
    }

    pub fn update(&self, state: TrayUiState) {
        self.inner.update(state);
    }

    pub fn notify_approval(&self, title: &str, body: &str) {
        self.inner.notify_approval(title, body);
    }

    pub fn quit(&self) {
        self.inner.quit();
    }
}

/// 统一计算「启停隧道」菜单项文案与可用态，确保 Windows 与 macOS 文案一致。
pub fn tunnel_menu_spec(configured: bool, running: bool) -> (&'static str, bool) {
    let label = if running { "停止隧道" } else { "启动隧道" };
    (label, configured)
}

/// 内存合成 macOS 菜单栏模板图标（RGBA，36×36 对应 Retina 2x 的 18×18pt）：
/// macOS 模板图标按 alpha 通道随浅色/深色菜单栏自动着色，故以不同几何形状区分三态：
/// - Green：实心圆点（正常在线）
/// - Yellow：空心圆环（启动中 / 隧道未就绪）
/// - Red：空心圆环 + 中心小点（服务异常 / 失联）
pub fn render_template_icon_rgba(color: TrayColor, size: u32) -> Vec<u8> {
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let center = (size as f32 - 1.0) / 2.0;
    let outer_r = size as f32 * 0.36;
    let inner_r = size as f32 * 0.21;
    let core_r = size as f32 * 0.10;

    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();

            let cov = match color {
                TrayColor::Green => smooth_circle(dist, outer_r),
                TrayColor::Yellow => {
                    let outer = smooth_circle(dist, outer_r);
                    let hole = smooth_circle(dist, inner_r);
                    (outer - hole).clamp(0.0, 1.0)
                }
                TrayColor::Red => {
                    let outer = smooth_circle(dist, outer_r);
                    let hole = smooth_circle(dist, inner_r);
                    let ring = (outer - hole).clamp(0.0, 1.0);
                    let dot = smooth_circle(dist, core_r);
                    ring.max(dot)
                }
            };

            let alpha = (cov * 255.0).round().clamp(0.0, 255.0) as u8;
            let idx = ((y * size + x) * 4) as usize;
            // 模板图标 RGB 使用纯黑，alpha 决定渲染轮廓
            rgba[idx] = 0;
            rgba[idx + 1] = 0;
            rgba[idx + 2] = 0;
            rgba[idx + 3] = alpha;
        }
    }
    rgba
}

fn smooth_circle(dist: f32, radius: f32) -> f32 {
    if dist <= radius - 0.8 {
        1.0
    } else if dist <= radius + 0.8 {
        ((radius + 0.8 - dist) / 1.6).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

#[cfg(windows)]
pub fn run_tray_loop<FReady, FCmd>(
    initial_state: TrayUiState,
    on_ready: FReady,
    on_command: FCmd,
) -> Result<(), String>
where
    FReady: FnOnce(TrayHandle) + 'static,
    FCmd: Fn(TrayCommand) + 'static,
{
    crate::win_tray::run_tray_loop(
        initial_state,
        move |win_handle| on_ready(TrayHandle::new(Arc::new(win_handle))),
        on_command,
    )
    .map_err(|err| err.to_string())
}

#[cfg(target_os = "macos")]
pub fn run_tray_loop<FReady, FCmd>(
    initial_state: TrayUiState,
    on_ready: FReady,
    on_command: FCmd,
) -> Result<(), String>
where
    FReady: FnOnce(TrayHandle) + 'static,
    FCmd: Fn(TrayCommand) + 'static,
{
    crate::macos_tray::run_tray_loop(initial_state, on_ready, on_command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tunnel_menu_spec_matches_expected_labels_and_enabled_state() {
        assert_eq!(tunnel_menu_spec(false, false), ("启动隧道", false));
        assert_eq!(tunnel_menu_spec(true, false), ("启动隧道", true));
        assert_eq!(tunnel_menu_spec(true, true), ("停止隧道", true));
    }

    #[test]
    fn render_template_icon_rgba_produces_distinct_retina_buffers() {
        let g = render_template_icon_rgba(TrayColor::Green, 36);
        let y = render_template_icon_rgba(TrayColor::Yellow, 36);
        let r = render_template_icon_rgba(TrayColor::Red, 36);

        assert_eq!(g.len(), 36 * 36 * 4);
        assert_eq!(y.len(), 36 * 36 * 4);
        assert_eq!(r.len(), 36 * 36 * 4);

        let alpha_sum = |buf: &[u8]| -> u64 {
            buf.iter().skip(3).step_by(4).map(|&a| u64::from(a)).sum()
        };
        assert!(alpha_sum(&g) > alpha_sum(&r));
        assert!(alpha_sum(&r) > alpha_sum(&y));
        assert!(alpha_sum(&y) > 0);
        assert_ne!(g, y);
        assert_ne!(y, r);
        assert_ne!(g, r);
    }
}
