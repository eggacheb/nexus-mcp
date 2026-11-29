pub mod autostart;
pub mod hotswap;
pub mod http_client;
#[cfg(target_os = "macos")]
pub mod macos_tray;
pub mod platform;
pub mod server_proc;
pub mod single_instance;
pub mod status_mapper;
pub mod tray_backend;

#[cfg(windows)]
pub mod win_tray;
