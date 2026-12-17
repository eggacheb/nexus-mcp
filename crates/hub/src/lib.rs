//! `nexus-hub` 纯 Rust 主控核心库：
//! 统一承载 MCP Streamable HTTP / Stdio 协议、OAuth 2.1 + Google CIDR 隐身门禁、
//! 进程内 0ms 本地执行器、反向 WebSocket 多节点调度中心、零落盘 HTTP 流式数据管道、
//! 客户端自托管分发与 UDP 局域网自动发现、内置公网隧道编排与内嵌单文件 WebUI 面板。

pub mod approvals;
pub mod config;
pub mod history_db;
pub mod ingress;
pub mod log_maintenance;
pub mod log_store;
pub mod mcp;
pub mod media;
pub mod node_dist;
pub mod node_hub;
pub mod oauth;
pub mod panel;
pub mod router;
pub mod sessions;
pub mod tool_calls;
pub mod tools;
pub mod tunnels;
pub mod upstreams;

mod http_dispatch;
mod hub_runtime;
#[cfg(test)]
mod hub_tests;
#[cfg(test)]
mod panel_archive_tests;

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use tokio::sync::RwLock;

use crate::config::{
    VERSION, config_file_path, load_config_from_path, resolve_log_dir,
};
use crate::log_store::LogStore;
use crate::mcp::run_stdio_mcp;
use crate::node_hub::NodeHub;
use crate::panel::collect_config_secrets;
use crate::router::ExecutorRouter;
use crate::upstreams::UpstreamManager;

pub use hub_runtime::{HubRuntime, HubServer, HubStartOptions, LifecycleSweepOutcome};

/// CLI 启动入口（支持默认全功能模式、`--mode hub` 无头主控模式与 `--stdio` 直连模式）。
pub async fn run_hub_cli(args: &[String]) -> Result<(), String> {
    let mut cfg_path = config_file_path();
    let mut force_stdio = false;
    let mut open_panel = false;
    let mut no_panel = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" if i + 1 < args.len() => {
                cfg_path = PathBuf::from(&args[i + 1]);
                i += 2;
                continue;
            }
            "--mode" if i + 1 < args.len() => {
                let m = args[i + 1].as_str();
                if !m.eq_ignore_ascii_case("hub") && !m.eq_ignore_ascii_case("all") {
                    return Err(format!("未知的 --mode 参数: {m}（支持 hub / node）"));
                }
                i += 2;
                continue;
            }
            "--stdio" => {
                force_stdio = true;
                i += 1;
                continue;
            }
            "--open-panel" => {
                open_panel = true;
                i += 1;
                continue;
            }
            "--no-panel" => {
                no_panel = true;
                i += 1;
                continue;
            }
            other => {
                return Err(format!("未知参数: {other}（使用 --help 查看帮助）"));
            }
        }
    }

    let cfg = load_config_from_path(&cfg_path)?;
    let log_dir = resolve_log_dir(&cfg_path);
    nexus_executor::init_output_dir(Some(log_dir.join("outputs")));

    if force_stdio || cfg.transport == "stdio" {
        let secrets = collect_config_secrets(&cfg);
        let logs = Arc::new(LogStore::new(cfg.log_level, Some(log_dir), secrets));
        let cfg_arc = Arc::new(RwLock::new(cfg.clone()));
        let write_lock = Arc::new(tokio::sync::Mutex::new(()));
        let node_hub = NodeHub::new(cfg_arc, cfg_path, write_lock, Arc::clone(&logs));
        let router = ExecutorRouter::new(node_hub);
        let upstreams = UpstreamManager::new(Arc::clone(&logs));
        logs.info(
            "service.ready",
            &[
                ("transport", json!("stdio")),
                ("version", json!(VERSION)),
                ("root", json!(cfg.root)),
            ],
        );
        return run_stdio_mcp(cfg, router, upstreams, logs).await;
    }

    let server = HubServer::start(HubStartOptions {
        config_path: cfg_path,
        enable_panel: !no_panel,
        open_panel,
    })
    .await?;
    server.wait_for_shutdown().await;
    Ok(())
}
