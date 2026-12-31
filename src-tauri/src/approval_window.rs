//! 独立置顶授权小窗：当主工作台窗口最小化、隐藏至托盘或未获焦时，
//! 单独弹出无边框圆角置顶小窗处理待确认的高危命令请求。
//!
//! 授权小窗创建后常驻复用：关闭或处理完毕时隐藏并暂停 WebView 渲染，
//! 下次待授权到达时直接唤醒，无需重复初始化前端资源。
//!
//! 为消除快速连续 `present` / `dismiss` 导致的异步乱序竞态，所有动作均通过
//! 单调递增版本号 + 串行互斥锁执行，旧序号动作自动作废。

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use tauri::async_runtime::Mutex as AsyncMutex;
use tauri::window::Color;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

pub const APPROVAL_LABEL: &str = "approval";

const APPROVAL_WIDTH: f64 = 560.0;
const APPROVAL_HEIGHT: f64 = 296.0;
const APPROVAL_MIN_WIDTH: f64 = 500.0;
const APPROVAL_MIN_HEIGHT: f64 = 248.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApprovalIntent {
    Present,
    Dismiss,
}

#[derive(Debug, Default)]
pub(crate) struct ApprovalSequencer {
    latest_seq: AtomicU64,
}

impl ApprovalSequencer {
    pub(crate) fn issue(&self) -> u64 {
        self.latest_seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub(crate) fn is_current(&self, seq: u64) -> bool {
        seq == self.latest_seq.load(Ordering::SeqCst)
    }

    /// 评估动作是否仍有效（若已被更新序号覆盖则返回 `None`）。
    pub(crate) fn decide(&self, seq: u64, intent: ApprovalIntent) -> Option<ApprovalIntent> {
        if self.is_current(seq) {
            Some(intent)
        } else {
            None
        }
    }
}

struct ApprovalRuntimeGate {
    sequencer: ApprovalSequencer,
    serial_lock: AsyncMutex<()>,
}

fn runtime_gate() -> &'static ApprovalRuntimeGate {
    static GATE: OnceLock<ApprovalRuntimeGate> = OnceLock::new();
    GATE.get_or_init(|| ApprovalRuntimeGate {
        sequencer: ApprovalSequencer::default(),
        serial_lock: AsyncMutex::new(()),
    })
}

/// 返回独立审批小窗当前是否处于可见且未最小化状态。
pub fn is_effectively_visible(app: &AppHandle) -> bool {
    app.get_webview_window(APPROVAL_LABEL)
        .map(|win| win.is_visible().unwrap_or(false) && !win.is_minimized().unwrap_or(false))
        .unwrap_or(false)
}

/// 弹出（必要时创建）独立置顶授权小窗但不抢夺键盘输入焦点；带单调序号串行执行，旧序号自动作废。
pub fn present(app: &AppHandle) {
    let gate = runtime_gate();
    let seq = gate.sequencer.issue();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _serial = gate.serial_lock.lock().await;
        if gate.sequencer.decide(seq, ApprovalIntent::Present).is_none() {
            return;
        }

        if let Some(win) = app.get_webview_window(APPROVAL_LABEL) {
            if !gate.sequencer.is_current(seq) {
                return;
            }
            let _ = win.unminimize();
            let _ = win.show();
            crate::webview_visibility::set_by_label(&app, APPROVAL_LABEL, true);
            // 先取消再开启置顶以刷新 Windows Topmost Z-order，且不调用 set_focus() 避免打断用户打字
            let _ = win.set_always_on_top(false);
            let _ = win.set_always_on_top(true);
            let _ = win.request_user_attention(Some(tauri::UserAttentionType::Informational));
            let _ = win.emit("approval://present", ());
            return;
        }

        let builder = WebviewWindowBuilder::new(
            &app,
            APPROVAL_LABEL,
            WebviewUrl::App("index.html?desktop_mode=approval".into()),
        )
        .title("Nexus MCP 安全授权")
        .inner_size(APPROVAL_WIDTH, APPROVAL_HEIGHT)
        .min_inner_size(APPROVAL_MIN_WIDTH, APPROVAL_MIN_HEIGHT)
        .center()
        .always_on_top(true)
        .visible_on_all_workspaces(true)
        .focused(false)
        .maximizable(false)
        .minimizable(false)
        .background_color(Color(0xff, 0xff, 0xff, 0xff));

        #[cfg(windows)]
        let builder = builder.additional_browser_args(crate::state::BROWSER_ARGS);

        #[cfg(not(target_os = "macos"))]
        let builder = builder.decorations(false).shadow(true);

        #[cfg(target_os = "macos")]
        let builder = builder
            .decorations(true)
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true)
            .traffic_light_position(tauri::LogicalPosition::new(14.0, 11.0))
            .tabbing_identifier("nexus-mcp-approval");

        match builder.build() {
            Ok(win) => {
                // 若创建期间已有更新序号的 dismiss 到达，立即隐藏新窗口避免闪现滞留
                if !gate.sequencer.is_current(seq) {
                    crate::webview_visibility::set_by_label(&app, APPROVAL_LABEL, false);
                    let _ = win.hide();
                } else {
                    let _ = win.set_always_on_top(true);
                    let _ = win.request_user_attention(Some(tauri::UserAttentionType::Informational));
                    let _ = win.emit("approval://present", ());
                }
            }
            Err(err) => {
                eprintln!("[nexus-desktop] 创建独立授权小窗失败: {err}");
            }
        }
    });
}

/// 隐藏独立授权小窗并同步暂停其 WebView 渲染；带单调序号串行执行，旧序号自动作废。
pub fn dismiss(app: &AppHandle) {
    let gate = runtime_gate();
    let seq = gate.sequencer.issue();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _serial = gate.serial_lock.lock().await;
        if gate.sequencer.decide(seq, ApprovalIntent::Dismiss).is_none() {
            return;
        }
        if let Some(win) = app.get_webview_window(APPROVAL_LABEL) {
            crate::webview_visibility::set_by_label(&app, APPROVAL_LABEL, false);
            let _ = win.hide();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_sequencer_invalidates_stale_actions_monotonically() {
        let seq = ApprovalSequencer::default();
        let s1 = seq.issue();
        let s2 = seq.issue();
        let s3 = seq.issue();
        assert!(s1 < s2 && s2 < s3);

        // 旧序号 present / dismiss 均自动作废
        assert_eq!(seq.decide(s1, ApprovalIntent::Present), None);
        assert_eq!(seq.decide(s2, ApprovalIntent::Dismiss), None);
        // 仅最新序号有效
        assert_eq!(
            seq.decide(s3, ApprovalIntent::Present),
            Some(ApprovalIntent::Present)
        );

        // 随后新 dismiss 到达后，s3 立刻失效
        let s4 = seq.issue();
        assert_eq!(seq.decide(s3, ApprovalIntent::Present), None);
        assert_eq!(
            seq.decide(s4, ApprovalIntent::Dismiss),
            Some(ApprovalIntent::Dismiss)
        );
    }
}
