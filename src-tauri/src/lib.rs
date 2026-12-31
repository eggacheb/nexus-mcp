//! Nexus MCP — Tauri 2 跨平台桌面工作台与常驻系统托盘入口。

pub mod approval_window;
pub mod commands;
pub mod profile;
pub mod state;
pub mod tray;
pub mod webview_visibility;
pub mod window_state;

use std::env;
use std::io::{self, BufRead};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tauri::async_runtime::Mutex as AsyncMutex;
use tauri::{Emitter, Manager, WindowEvent};

use nexus_tray::autostart;
use nexus_tray::hotswap::{self, ControlHooks, ControlServerHandle};
use nexus_tray::http_client;
use nexus_tray::platform;
use nexus_tray::server_proc::ManagedServer;
use nexus_tray::single_instance::{self, AcquireResult, DEFAULT_MUTEX_NAME};
use nexus_tray::status_mapper::{MappedStatus, map_status_json, unreachable_status};

use crate::profile::{
    DesktopMode, ManagedLocalNode, build_remote_http_client, load_profile, local_engine_available,
    migrate_legacy_remote_profile_to_local_relay, poll_remote_status,
    prepare_managed_local_node_pairing, save_managed_local_node_credentials,
};
use crate::state::{
    DesktopSharedState, initial_mapped_status_for_profile, resolve_launch_spec, resolve_log_dir,
    resolve_runtime_dirs, resolve_shutdown_timeout,
};

struct ManagedControlGuard(#[allow(dead_code)] Option<ControlServerHandle>);

pub(crate) fn is_dev_hotswap_enabled_with(is_debug: bool, env_val: Option<&str>) -> bool {
    is_debug || env_val.map(str::trim) == Some("1")
}

fn is_dev_hotswap_enabled() -> bool {
    let env_val = env::var("NEXUS_ENABLE_DEV_HOTSWAP").ok();
    is_dev_hotswap_enabled_with(cfg!(debug_assertions), env_val.as_deref())
}

fn poll_once_local(panel_port: u16, mcp_port: u16, token_dir: &std::path::Path) -> MappedStatus {
    let panel_token = http_client::read_panel_token(token_dir);
    match http_client::get_with_token(
        panel_port,
        "/api/status",
        panel_token.as_deref(),
        Duration::from_secs(5),
    ) {
        Ok(resp) if resp.status == 200 => map_status_json(&resp.body, mcp_port),
        _ => unreachable_status(mcp_port),
    }
}

fn format_approval_notification_body(mapped: &MappedStatus) -> String {
    let cmd = mapped
        .pending_approval_summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("检测到待确认的安全授权请求");
    let rule_tag = mapped
        .pending_approval_rule
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|r| format!("（规则 {r}）"))
        .unwrap_or_default();
    if mapped.pending_approvals_count > 1 {
        format!(
            "{cmd}{rule_tag} 等共 {} 项待确认，请在审批小窗中处理。",
            mapped.pending_approvals_count
        )
    } else {
        format!("{cmd}{rule_tag}，请在审批小窗中允许或拒绝。")
    }
}

fn run_headless_mode(shared: Arc<DesktopSharedState>, watch_stdin: bool) {
    let quit_flag = Arc::new(AtomicBool::new(false));
    let quit_include_tunnel = Arc::new(AtomicBool::new(true));

    let q_flag = Arc::clone(&quit_flag);
    let q_inc = Arc::clone(&quit_include_tunnel);
    let shared_for_quit = Arc::clone(&shared);
    let on_quit: Arc<dyn Fn(bool) + Send + Sync> = Arc::new(move |include_tunnel| {
        q_inc.store(include_tunnel, Ordering::SeqCst);
        shared_for_quit.shutdown_server(include_tunnel);
        q_flag.store(true, Ordering::SeqCst);
    });

    let hotswap_state = Arc::clone(&shared);
    let allow_hotswap: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
        is_dev_hotswap_enabled()
            && crate::profile::local_engine_available()
            && hotswap_state.current_profile().mode == DesktopMode::Local
    });

    let on_show: Option<Arc<dyn Fn() + Send + Sync>> = env::var("NEXUS_TRAY_SHOW_SIGNAL_FILE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|path| -> Arc<dyn Fn() + Send + Sync> {
            Arc::new(move || {
                let _ = std::fs::write(&path, "show\n");
            })
        });

    let _control_guard = hotswap::start_control_server_with_hooks(
        shared.data_dir.clone(),
        shared.bin_dir.clone(),
        shared.log_dir.clone(),
        shared.spec.clone(),
        Arc::clone(&shared.server),
        shared.shutdown_timeout,
        ControlHooks {
            on_quit,
            on_show,
            on_hotswapped: None,
            allow_hotswap: Some(allow_hotswap),
        },
    )
    .ok();

    if !shared.start_minimized
        && shared.current_profile().mode == DesktopMode::Local
        && let Ok(ready_signal_file) = env::var("NEXUS_TRAY_READY_SIGNAL_FILE")
    {
        let trimmed = ready_signal_file.trim().to_string();
        if !trimmed.is_empty() {
            let panel_port = shared.spec.panel_port;
            let token_dir = shared.panel_token_dir();
            let stop_probe = Arc::clone(&quit_flag);
            thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(15);
                while Instant::now() < deadline && !stop_probe.load(Ordering::Relaxed) {
                    let panel_token = http_client::read_panel_token(&token_dir);
                    if matches!(
                        http_client::get_with_token(
                            panel_port,
                            "/api/status",
                            panel_token.as_deref(),
                            Duration::from_secs(2),
                        ),
                        Ok(resp) if resp.status == 200
                    ) {
                        let _ = std::fs::write(&trimmed, "ready\n");
                        return;
                    }
                    thread::sleep(Duration::from_millis(150));
                }
            });
        }
    }

    if watch_stdin {
        let stdin_quit = Arc::clone(&quit_flag);
        thread::spawn(move || {
            let stdin = io::stdin();
            for line in stdin.lock().lines() {
                match line {
                    Ok(text) if text.trim().eq_ignore_ascii_case("quit") => break,
                    Ok(_) => continue,
                    Err(_) => break,
                }
            }
            stdin_quit.store(true, Ordering::SeqCst);
        });
    }

    while !quit_flag.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(40));
    }
    let inc = quit_include_tunnel.load(Ordering::SeqCst);
    shared.shutdown_server(inc);
}

#[cfg(feature = "local-engine")]
fn spawn_initial_local_server(spec: &nexus_tray::server_proc::ServerLaunchSpec) -> Option<ManagedServer> {
    match ManagedServer::spawn(spec) {
        Ok(s) => {
            if let Ok(pid_file) = env::var("NEXUS_TRAY_CHILD_PID_FILE") {
                let trimmed = pid_file.trim();
                if !trimmed.is_empty() {
                    let _ = std::fs::write(trimmed, format!("{}\n", s.pid()));
                }
            }
            Some(s)
        }
        Err(_) => std::process::exit(1),
    }
}

#[cfg(not(feature = "local-engine"))]
fn spawn_initial_local_server(
    _spec: &nexus_tray::server_proc::ServerLaunchSpec,
) -> Option<ManagedServer> {
    None
}

pub fn run() {
    let (bin_dir, data_dir) = resolve_runtime_dirs();
    let _ = std::fs::create_dir_all(&data_dir);
    let spec = resolve_launch_spec(&bin_dir, &data_dir);
    let log_dir = resolve_log_dir(&data_dir, spec.config_path.as_deref().unwrap_or(&data_dir));
    let start_minimized = env::args().any(|a| a == "--minimized");
    let mut initial_profile = load_profile(&data_dir);
    let cfg_path = spec
        .config_path
        .clone()
        .unwrap_or_else(|| data_dir.join("config.json"));
    migrate_legacy_remote_profile_to_local_relay(&data_dir, &cfg_path, &mut initial_profile);

    let custom_mutex = env::var("NEXUS_TRAY_MUTEX")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mutex_name = custom_mutex
        .clone()
        .unwrap_or_else(|| DEFAULT_MUTEX_NAME.to_string());

    let _instance_guard = match single_instance::acquire_in(&data_dir, &mutex_name) {
        Ok(AcquireResult::Acquired(guard)) => guard,
        Ok(AcquireResult::AlreadyRunning) => {
            if !start_minimized {
                let _ = hotswap::notify_existing_instance_show(&data_dir);
            }
            return;
        }
        Err(_) => return,
    };

    let headless_mode = env::var("NEXUS_TRAY_HEADLESS").ok();
    let is_headless = matches!(headless_mode.as_deref(), Some("1") | Some("detached"));

    let initial_server = if local_engine_available()
        && (initial_profile.mode == DesktopMode::Local || is_headless)
    {
        spawn_initial_local_server(&spec)
    } else {
        None
    };

    let initial_local_node = if initial_profile.initialized
        && initial_profile.mode == DesktopMode::Remote
        && initial_profile.attach_local_node
        && data_dir.join("node.json").is_file()
    {
        match ManagedLocalNode::spawn(&bin_dir, &data_dir) {
            Ok(node) => Some(node),
            Err(err) => {
                eprintln!("[nexus-desktop] 远程模式启动受管本地节点失败: {err}");
                None
            }
        }
    } else {
        None
    };

    let remote_http = build_remote_http_client(Duration::from_secs(12))
        .expect("初始化远程 HTTP 客户端失败");

    let self_exe =
        env::current_exe().unwrap_or_else(|_| bin_dir.join(platform::bin_name("nexus-mcp")));
    let initial_status = initial_mapped_status_for_profile(&initial_profile, spec.mcp_port);
    let shared = Arc::new(DesktopSharedState {
        bin_dir,
        data_dir,
        log_dir,
        self_exe,
        spec: spec.clone(),
        start_minimized,
        server: Arc::new(StdMutex::new(initial_server)),
        local_node: StdMutex::new(initial_local_node),
        profile: Mutex::new(initial_profile),
        switch_lock: AsyncMutex::new(()),
        profile_generation: AtomicU64::new(0),
        remote_http,
        latest_status: Mutex::new(initial_status),
        dismissed_approval_seq: AtomicU64::new(0),
        full_exit_requested: AtomicBool::new(false),
        shutdown_timeout: resolve_shutdown_timeout(),
    });

    if is_headless {
        run_headless_mode(shared, headless_mode.as_deref() == Some("1"));
        return;
    }

    let stop_poller = Arc::new(AtomicBool::new(false));
    let stop_poller_on_exit = Arc::clone(&stop_poller);
    let shared_for_setup = Arc::clone(&shared);
    let shared_for_events = Arc::clone(&shared);
    let shared_for_run = Arc::clone(&shared);

    let mut builder = tauri::Builder::default();
    if custom_mutex.is_none() {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            if !argv.iter().any(|a| a == "--minimized") {
                window_state::show_main(app);
            }
        }));
    }

    let app = builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .manage(Arc::clone(&shared))
        .invoke_handler(tauri::generate_handler![
            commands::panel_api_request,
            commands::desktop_pick_folder,
            commands::desktop_get_info,
            commands::desktop_get_connection_config,
            commands::desktop_save_connection_config,
            commands::desktop_mark_initialized,
            commands::desktop_login_remote,
            commands::desktop_change_remote_password,
            commands::desktop_logout,
            commands::desktop_set_always_on_top,
            commands::desktop_hide_window,
            commands::desktop_focus_main,
            commands::desktop_dismiss_approval_if_empty,
            commands::desktop_open_browser_extension_settings,
            commands::desktop_stage_userscript_install,
        ])
        .setup(move |app| {
            let handle = app.handle().clone();
            let _ = tray::install(&handle, &shared_for_setup);
            let _ = window_state::ensure_main_window(
                &handle,
                &shared_for_setup.data_dir,
                shared_for_setup.start_minimized,
            )?;

            // 远程模式启动时若已勾选本机工作节点接入但尚未配对 node.json（或远程地址已更换），
            // 后台补齐配对并在确认连接代次与会话快照未变更后才落盘并拉起节点
            {
                let boot_gen = shared_for_setup.current_profile_generation();
                let boot_prof = shared_for_setup.current_profile();
                if boot_prof.initialized
                    && boot_prof.mode == DesktopMode::Remote
                    && boot_prof.attach_local_node
                    && !boot_prof.remote_url.is_empty()
                    && !boot_prof.remote_token.is_empty()
                {
                    let boot_shared = Arc::clone(&shared_for_setup);
                    tauri::async_runtime::spawn(async move {
                        match prepare_managed_local_node_pairing(
                            &boot_shared.remote_http,
                            &boot_prof.remote_url,
                            &boot_prof.remote_token,
                            &boot_shared.data_dir,
                        )
                        .await
                        {
                            Ok(maybe_serialized) => {
                                let _switch_guard = boot_shared.switch_lock.lock().await;
                                if !boot_shared.matches_managed_node_snapshot(boot_gen, &boot_prof) {
                                    return;
                                }
                                let apply_shared = Arc::clone(&boot_shared);
                                let apply_prof = boot_prof.clone();
                                let _ = tauri::async_runtime::spawn_blocking(move || {
                                    if !apply_shared
                                        .matches_managed_node_snapshot(boot_gen, &apply_prof)
                                    {
                                        return;
                                    }
                                    match maybe_serialized {
                                        Some(serialized) => {
                                            if let Err(err) = save_managed_local_node_credentials(
                                                &apply_shared.data_dir,
                                                &serialized,
                                            ) {
                                                eprintln!(
                                                    "[nexus-desktop] 启动落盘本机工作节点凭据失败: {err}"
                                                );
                                                return;
                                            }
                                            if let Err(err) = apply_shared.restart_local_node() {
                                                eprintln!(
                                                    "[nexus-desktop] 启动重启本机工作节点失败: {err}"
                                                );
                                            }
                                        }
                                        None => {
                                            let _ = apply_shared.sync_local_node(true);
                                        }
                                    }
                                })
                                .await;
                            }
                            Err(err) => {
                                eprintln!("[nexus-desktop] 启动自动配对本机工作节点失败: {err}");
                            }
                        }
                    });
                }
            }

            let quit_handle = handle.clone();
            let quit_state = Arc::clone(&shared_for_setup);
            let quit_poller = Arc::clone(&stop_poller);
            let on_quit: Arc<dyn Fn(bool) + Send + Sync> = Arc::new(move |include_tunnel| {
                quit_poller.store(true, Ordering::Relaxed);
                quit_state.shutdown_server(include_tunnel);
                quit_handle.exit(0);
            });

            let show_handle = handle.clone();
            let on_show: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                window_state::show_main(&show_handle);
            });

            let swap_handle = handle.clone();
            let on_hotswapped: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                let _ = swap_handle.emit("nexus://server-hotswapped", ());
            });

            let hotswap_state = Arc::clone(&shared_for_setup);
            let allow_hotswap: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
                is_dev_hotswap_enabled()
                    && crate::profile::local_engine_available()
                    && hotswap_state.current_profile().mode == DesktopMode::Local
            });

            let control_guard = hotswap::start_control_server_with_hooks(
                shared_for_setup.data_dir.clone(),
                shared_for_setup.bin_dir.clone(),
                shared_for_setup.log_dir.clone(),
                shared_for_setup.spec.clone(),
                Arc::clone(&shared_for_setup.server),
                shared_for_setup.shutdown_timeout,
                ControlHooks {
                    on_quit,
                    on_show: Some(on_show),
                    on_hotswapped: Some(on_hotswapped),
                    allow_hotswap: Some(allow_hotswap),
                },
            )
            .ok();
            app.manage(ManagedControlGuard(control_guard));

            // 后台轮询：双模动态轮询本地或远程 /api/status，驱动系统托盘状态灯与独立置顶高危授权小窗
            let poll_handle = handle.clone();
            let poll_state = Arc::clone(&shared_for_setup);
            let poll_stop = Arc::clone(&stop_poller);
            thread::spawn(move || {
                let mut last_notified_seq: u64 = 0;
                let mut last_instance_key = String::new();
                let mut last_target_key = String::new();
                let panel_port = poll_state.spec.panel_port;
                let mcp_port = poll_state.spec.mcp_port;

                while !poll_stop.load(Ordering::Relaxed) {
                    let active_profile = poll_state.current_profile();
                    if !active_profile.initialized {
                        let idle = initial_mapped_status_for_profile(&active_profile, mcp_port);
                        let auto_on = autostart::startup_dir()
                            .map(|d| autostart::is_enabled_in(&d))
                            .unwrap_or(false);
                        *poll_state.latest_status.lock() = idle.clone();
                        tray::sync_tray_ui(&poll_handle, &idle, auto_on);
                        for _ in 0..20 {
                            if poll_stop.load(Ordering::Relaxed) {
                                return;
                            }
                            thread::sleep(Duration::from_millis(100));
                        }
                        continue;
                    }
                    let target_key = match active_profile.mode {
                        DesktopMode::Local => format!("local:{panel_port}"),
                        DesktopMode::Remote => format!("remote:{}", active_profile.remote_url),
                    };
                    if target_key != last_target_key {
                        last_target_key = target_key;
                        last_instance_key.clear();
                        last_notified_seq = 0;
                        poll_state.set_dismissed_approval_seq(0);
                    }

                    let mapped = match active_profile.mode {
                        DesktopMode::Local => {
                            poll_once_local(panel_port, mcp_port, &poll_state.panel_token_dir())
                        }
                        DesktopMode::Remote => tauri::async_runtime::block_on(poll_remote_status(
                            &poll_state.remote_http,
                            &active_profile.remote_url,
                            &active_profile.remote_token,
                            mcp_port,
                        )),
                    };

                    if !mapped.server_instance_key.is_empty()
                        && mapped.server_instance_key != last_instance_key
                    {
                        last_instance_key = mapped.server_instance_key.clone();
                        last_notified_seq = 0;
                        poll_state.set_dismissed_approval_seq(0);
                    }
                    let auto_on = autostart::startup_dir()
                        .map(|d| autostart::is_enabled_in(&d))
                        .unwrap_or(false);
                    *poll_state.latest_status.lock() = mapped.clone();
                    tray::sync_tray_ui(&poll_handle, &mapped, auto_on);

                    if mapped.pending_approvals_count == 0
                        && mapped.pending_approval_latest_seq == 0
                    {
                        if last_notified_seq > 0
                            || approval_window::is_effectively_visible(&poll_handle)
                        {
                            approval_window::dismiss(&poll_handle);
                        }
                        last_notified_seq = 0;
                        poll_state.set_dismissed_approval_seq(0);
                    } else if mapped.pending_approvals_count == 0 {
                        poll_state.set_dismissed_approval_seq(0);
                        approval_window::dismiss(&poll_handle);
                    } else {
                        if mapped.pending_approval_latest_seq > last_notified_seq {
                            last_notified_seq = mapped.pending_approval_latest_seq;
                            let body = format_approval_notification_body(&mapped);
                            tray::notify_pending_approval(
                                &poll_handle,
                                "Nexus MCP 高危命令待授权",
                                &body,
                            );
                        }
                        // 状态持续保障：只要仍有未被用户主动收起的待审批，
                        // 且主窗口不可见/已最小化/未获焦、独立审批小窗未可见未最小化，就立即唤起
                        let dismissed_seq = poll_state.dismissed_approval_seq();
                        if mapped.pending_approval_latest_seq > dismissed_seq {
                            let (main_effectively_visible, main_focused) =
                                window_state::is_main_visible_and_focused(&poll_handle);
                            if (!main_effectively_visible || !main_focused)
                                && !approval_window::is_effectively_visible(&poll_handle)
                            {
                                approval_window::present(&poll_handle);
                            }
                        }
                    }

                    let ticks = if mapped.pending_approvals_count > 0 {
                        5
                    } else {
                        9
                    };
                    for _ in 0..ticks {
                        if poll_stop.load(Ordering::Relaxed) {
                            return;
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            });

            Ok(())
        })
        .on_window_event(move |window, event| {
            webview_visibility::on_window_event(window, event);
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    if window.label() == approval_window::APPROVAL_LABEL {
                        api.prevent_close();
                        shared_for_events.record_current_approval_dismissed();
                        approval_window::dismiss(window.app_handle());
                    } else if window.label() == window_state::MAIN_LABEL
                        && tray::is_ready()
                        && !shared_for_events
                            .full_exit_requested
                            .load(Ordering::Relaxed)
                    {
                        api.prevent_close();
                        window_state::hide_main(window.app_handle(), &shared_for_events.data_dir);
                    }
                }
                WindowEvent::Moved(_) | WindowEvent::Resized(_)
                    if window.label() == window_state::MAIN_LABEL =>
                {
                    window_state::capture_and_save(
                        window.app_handle(),
                        &shared_for_events.data_dir,
                    );
                }
                _ => {}
            }
        })
        .build(tauri::tauri_build_context!())
        .expect("启动 Tauri 2 桌面运行时失败");

    app.run(move |app_handle, event| match event {
        tauri::RunEvent::Exit => {
            stop_poller_on_exit.store(true, Ordering::Relaxed);
            if !shared_for_run.full_exit_requested.load(Ordering::SeqCst) {
                shared_for_run.shutdown_server(true);
            }
        }
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen {
            has_visible_windows: false,
            ..
        } => {
            window_state::show_main(app_handle);
        }
        _ => {
            let _ = app_handle;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_hotswap_is_disabled_in_release_unless_explicitly_opted_in() {
        assert!(!is_dev_hotswap_enabled_with(false, None));
        assert!(!is_dev_hotswap_enabled_with(false, Some("")));
        assert!(!is_dev_hotswap_enabled_with(false, Some("0")));
        assert!(!is_dev_hotswap_enabled_with(false, Some("true")));
        assert!(is_dev_hotswap_enabled_with(false, Some("1")));
        assert!(is_dev_hotswap_enabled_with(false, Some(" 1 ")));
        assert!(is_dev_hotswap_enabled_with(true, None));
        assert!(is_dev_hotswap_enabled_with(true, Some("0")));
    }
}
