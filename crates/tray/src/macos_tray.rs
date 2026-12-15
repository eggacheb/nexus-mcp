//! macOS 原生菜单栏托盘后端（tray-icon + muda + tao 主线程 AppKit 事件循环）。
//!
//! 在 `StartCause::Init` 阶段创建菜单栏图标与 6 项菜单，通过内存合成的 36×36 RGBA 模板图标
//! 自动适配浅色/深色菜单栏，并由后台轮询线程经 `EventLoopProxy` 推送状态更新。

use std::process::{Command, Stdio};
use std::sync::Arc;

use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
use tao::platform::run_return::EventLoopExtRunReturn;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::tray_backend::{
    TrayColor, TrayCommand, TrayHandle, TrayHandleBackend, TrayUiState,
    render_template_icon_rgba, tunnel_menu_spec,
};

const ICON_SIZE: u32 = 36;

enum UserEvent {
    Update(TrayUiState),
    Menu(MenuEvent),
    Quit,
}

struct MacosTrayHandle {
    proxy: EventLoopProxy<UserEvent>,
}

fn escape_applescript_str(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace(['\r', '\n'], " ")
}

impl TrayHandleBackend for MacosTrayHandle {
    fn update(&self, state: TrayUiState) {
        let _ = self.proxy.send_event(UserEvent::Update(state));
    }

    fn notify_approval(&self, title: &str, body: &str) {
        let script = format!(
            "display notification \"{}\" with title \"{}\"",
            escape_applescript_str(body),
            escape_applescript_str(title)
        );
        if let Ok(mut child) = Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }

    fn quit(&self) {
        let _ = self.proxy.send_event(UserEvent::Quit);
    }
}

fn build_icon(color: TrayColor) -> Result<Icon, String> {
    let rgba = render_template_icon_rgba(color, ICON_SIZE);
    Icon::from_rgba(rgba, ICON_SIZE, ICON_SIZE).map_err(|e| format!("构造菜单栏图标失败: {e}"))
}

struct MenuHandles {
    id_open_panel: MenuId,
    id_restart: MenuId,
    id_toggle_tunnel: MenuId,
    id_open_logs: MenuId,
    id_autostart: MenuId,
    id_exit: MenuId,
    item_tunnel: MenuItem,
    item_autostart: CheckMenuItem,
}

pub fn run_tray_loop<FReady, FCmd>(
    initial_state: TrayUiState,
    on_ready: FReady,
    on_command: FCmd,
) -> Result<(), String>
where
    FReady: FnOnce(TrayHandle) + 'static,
    FCmd: Fn(TrayCommand) + 'static,
{
    let mut event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    // 直接二进制启动（非 open .app）时同样兜底隐藏 Dock 图标，确保仅驻留菜单栏
    event_loop.set_activation_policy(ActivationPolicy::Accessory);
    let proxy = event_loop.create_proxy();

    let menu_proxy = proxy.clone();
    MenuEvent::set_event_handler(Some(move |event| {
        let _ = menu_proxy.send_event(UserEvent::Menu(event));
    }));

    let mut on_ready_opt = Some(on_ready);
    let mut tray_icon: Option<TrayIcon> = None;
    let mut menu_handles: Option<MenuHandles> = None;
    let mut current_color = initial_state.color;
    let mut current_tooltip = initial_state.tooltip.clone();
    let mut init_error: Option<String> = None;

    event_loop.run_return(|event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::NewEvents(StartCause::Init) => {
                let menu = Menu::new();
                let item_open_panel = MenuItem::new("打开控制面板", true, None);
                let item_restart = MenuItem::new("重启 MCP 服务", true, None);
                let (tunnel_label, tunnel_enabled) = tunnel_menu_spec(
                    initial_state.tunnel_configured,
                    initial_state.tunnel_running,
                );
                let item_tunnel = MenuItem::new(tunnel_label, tunnel_enabled, None);
                let item_open_logs = MenuItem::new("打开日志目录", true, None);
                let item_autostart =
                    CheckMenuItem::new("开机自启", true, initial_state.autostart_enabled, None);
                let item_exit = MenuItem::new("退出（同时停止服务与隧道）", true, None);

                let _ = menu.append_items(&[
                    &item_open_panel,
                    &item_restart,
                    &item_tunnel,
                    &PredefinedMenuItem::separator(),
                    &item_open_logs,
                    &item_autostart,
                    &PredefinedMenuItem::separator(),
                    &item_exit,
                ]);

                menu_handles = Some(MenuHandles {
                    id_open_panel: item_open_panel.id().clone(),
                    id_restart: item_restart.id().clone(),
                    id_toggle_tunnel: item_tunnel.id().clone(),
                    id_open_logs: item_open_logs.id().clone(),
                    id_autostart: item_autostart.id().clone(),
                    id_exit: item_exit.id().clone(),
                    item_tunnel,
                    item_autostart,
                });

                match build_icon(initial_state.color).and_then(|icon| {
                    TrayIconBuilder::new()
                        .with_menu(Box::new(menu))
                        .with_tooltip(&initial_state.tooltip)
                        .with_icon(icon)
                        .with_icon_as_template(true)
                        .build()
                        .map_err(|e| format!("创建 macOS 菜单栏图标失败: {e}"))
                }) {
                    Ok(built) => {
                        tray_icon = Some(built);
                        if let Some(cb) = on_ready_opt.take() {
                            cb(TrayHandle::new(Arc::new(MacosTrayHandle {
                                proxy: proxy.clone(),
                            })));
                        }
                    }
                    Err(err) => {
                        eprintln!("[nexus-tray] {err}");
                        init_error = Some(err);
                        *control_flow = ControlFlow::Exit;
                    }
                }
            }
            Event::UserEvent(UserEvent::Update(next)) => {
                if let Some(icon_handle) = &tray_icon {
                    if next.tooltip != current_tooltip {
                        let _ = icon_handle.set_tooltip(Some(&next.tooltip));
                        current_tooltip = next.tooltip.clone();
                    }
                    if next.color != current_color
                        && let Ok(icon) = build_icon(next.color)
                    {
                        let _ = icon_handle.set_icon(Some(icon));
                        icon_handle.set_icon_as_template(true);
                        current_color = next.color;
                    }
                }
                if let Some(handles) = &menu_handles {
                    let (label, enabled) =
                        tunnel_menu_spec(next.tunnel_configured, next.tunnel_running);
                    handles.item_tunnel.set_text(label);
                    handles.item_tunnel.set_enabled(enabled);
                    handles.item_autostart.set_checked(next.autostart_enabled);
                }
            }
            Event::UserEvent(UserEvent::Menu(ev)) => {
                if let Some(handles) = &menu_handles {
                    let cmd = if ev.id == handles.id_open_panel {
                        Some(TrayCommand::OpenPanel)
                    } else if ev.id == handles.id_restart {
                        Some(TrayCommand::RestartService)
                    } else if ev.id == handles.id_toggle_tunnel {
                        Some(TrayCommand::ToggleTunnel)
                    } else if ev.id == handles.id_open_logs {
                        Some(TrayCommand::OpenLogs)
                    } else if ev.id == handles.id_autostart {
                        Some(TrayCommand::ToggleAutostart)
                    } else if ev.id == handles.id_exit {
                        Some(TrayCommand::Exit)
                    } else {
                        None
                    };
                    if let Some(command) = cmd {
                        on_command(command);
                    }
                }
            }
            Event::UserEvent(UserEvent::Quit) => {
                tray_icon.take();
                *control_flow = ControlFlow::Exit;
            }
            _ => {}
        }
    });

    if let Some(err) = init_error {
        return Err(err);
    }
    Ok(())
}
