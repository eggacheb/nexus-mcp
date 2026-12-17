//! 窗口不在屏幕上时同步隐藏内部 WebView，实现后台零 GPU 休眠。
//!
//! 桌面宿主隐藏原生窗口或最小化时，系统渲染视图默认仍可能按显示器刷新率持续出帧。
//! 显式切换 WebView 可见性后，Chromium / WebKit 停止合成出帧并节流页面计时器，
//! 同时保留前端事件监听与脚本状态，再次唤醒时瞬间恢复显示。

use parking_lot::Mutex;
use tauri::{AppHandle, Manager, Runtime, Window, WindowEvent};

/// 记录当前已置为不可见的窗口 label 列表，避免重复调用视图显隐接口。
static HIDDEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn update_hidden_list(hidden: &mut Vec<String>, label: &str, visible: bool) -> bool {
    let was_hidden = hidden.iter().any(|item| item == label);
    if was_hidden != visible {
        return false;
    }
    if visible {
        hidden.retain(|item| item != label);
    } else {
        hidden.push(label.to_owned());
    }
    true
}

fn remove_hidden_label(hidden: &mut Vec<String>, label: &str) {
    hidden.retain(|item| item != label);
}

/// 同步指定窗口下全部 WebView 的可见性；状态未变化时直接跳过。
pub fn set<R: Runtime>(window: &Window<R>, visible: bool) {
    {
        let mut hidden = HIDDEN.lock();
        if !update_hidden_list(&mut hidden, window.label(), visible) {
            return;
        }
    }
    for webview in window.webviews() {
        let _ = if visible {
            webview.show()
        } else {
            webview.hide()
        };
    }
}

/// 按窗口 label 查找对应 WebViewWindow 并同步其渲染可见性。
pub fn set_by_label(app: &AppHandle, label: &str, visible: bool) {
    if let Some(webview_window) = app.get_webview_window(label) {
        set(&webview_window.as_ref().window(), visible);
    }
}

/// 监听窗口生命周期事件：最小化时暂停渲染，还原或获焦时恢复渲染，销毁时清理状态记录。
pub fn on_window_event<R: Runtime>(window: &Window<R>, event: &WindowEvent) {
    match event {
        WindowEvent::Resized(_) => {
            if let Ok(minimized) = window.is_minimized() {
                set(window, !minimized);
            }
        }
        WindowEvent::Focused(true) => set(window, true),
        WindowEvent::Destroyed => {
            let mut hidden = HIDDEN.lock();
            remove_hidden_label(&mut hidden, window.label());
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::{remove_hidden_label, update_hidden_list};

    #[test]
    fn visibility_state_transitions_are_idempotent_and_clean_on_destroy() {
        let mut hidden = Vec::new();

        // 初始处于可见态，重复设置可见不触发视图调用
        assert!(!update_hidden_list(&mut hidden, "main", true));
        assert!(hidden.is_empty());

        // 首次隐藏返回 true，重复隐藏返回 false
        assert!(update_hidden_list(&mut hidden, "main", false));
        assert_eq!(hidden, vec!["main".to_string()]);
        assert!(!update_hidden_list(&mut hidden, "main", false));

        // 独立授权小窗互不干扰
        assert!(update_hidden_list(&mut hidden, "approval", false));
        assert_eq!(hidden.len(), 2);

        // 恢复显示仅移除目标窗口
        assert!(update_hidden_list(&mut hidden, "main", true));
        assert_eq!(hidden, vec!["approval".to_string()]);

        // 销毁后清理记录，同名窗口重建时默认从可见态开始
        remove_hidden_label(&mut hidden, "approval");
        assert!(hidden.is_empty());
        assert!(update_hidden_list(&mut hidden, "approval", false));
    }
}
