//! `nexus-hub` 纯 Rust 主控核心库：
//! 统一承载 MCP Streamable HTTP / Stdio 协议、OAuth 2.1 + Google CIDR 隐身门禁、
//! 进程内 0ms 本地执行器、反向 WebSocket 多节点调度中心、零落盘 HTTP 流式数据管道、
//! 客户端自托管分发与 UDP 局域网自动发现、内置公网隧道编排与内嵌单文件 WebUI 面板。

pub mod approvals;
pub mod auth;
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
pub mod tenants;
pub mod tool_calls;
pub mod tools;
pub mod tunnels;
pub mod upstreams;

mod http_dispatch;
mod hub_runtime;
#[cfg(test)]
mod hub_tests;
#[cfg(test)]
mod multi_tenant_tests;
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedHubCliArgs {
    pub config_path: PathBuf,
    pub force_stdio: bool,
    pub enable_panel: bool,
    pub open_panel: bool,
    pub enable_lan_discovery: bool,
    pub disable_local_executor: bool,
    pub disable_node_dist: bool,
}

pub(crate) fn parse_hub_cli_args(args: &[String]) -> Result<ParsedHubCliArgs, String> {
    let mut cfg_path = config_file_path();
    let mut force_stdio = false;
    let mut open_panel = false;
    let mut no_panel = false;
    let mut hub_only_mode = false;
    let mut disable_local_executor = false;
    let mut disable_node_dist = false;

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
                if m.eq_ignore_ascii_case("hub") {
                    hub_only_mode = true;
                } else if !m.eq_ignore_ascii_case("all") {
                    return Err(format!("未知的 --mode 参数: {m}（支持 hub / all / node）"));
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
            "--disable-local-executor" => {
                disable_local_executor = true;
                i += 1;
                continue;
            }
            "--disable-node-dist" => {
                disable_node_dist = true;
                i += 1;
                continue;
            }
            other => {
                return Err(format!("未知参数: {other}（使用 --help 查看帮助）"));
            }
        }
    }

    // `--mode hub` 云端无头主控预设：默认关闭本地回环管理端口（等价 --no-panel）且关闭局域网 UDP 广播发现
    let enable_panel = !no_panel && !hub_only_mode;
    let enable_lan_discovery = !hub_only_mode;

    Ok(ParsedHubCliArgs {
        config_path: cfg_path,
        force_stdio,
        enable_panel,
        open_panel: open_panel && enable_panel,
        enable_lan_discovery,
        disable_local_executor,
        disable_node_dist,
    })
}

/// CLI 启动入口（支持默认全功能模式、`--mode hub` 无头主控模式与 `--stdio` 直连模式）。
pub async fn run_hub_cli(args: &[String]) -> Result<(), String> {
    let parsed = parse_hub_cli_args(args)?;
    let cfg_path = parsed.config_path;

    let cfg = load_config_from_path(&cfg_path)?;
    let log_dir = resolve_log_dir(&cfg_path);
    nexus_executor::init_output_dir(Some(log_dir.join("outputs")));

    if parsed.force_stdio || cfg.transport == "stdio" {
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

    let server = HubServer::start_with_overrides(
        HubStartOptions {
            config_path: cfg_path,
            enable_panel: parsed.enable_panel,
            open_panel: parsed.open_panel,
            enable_lan_discovery: parsed.enable_lan_discovery,
        },
        parsed.disable_local_executor,
        parsed.disable_node_dist,
    )
    .await?;
    server.wait_for_shutdown().await;
    Ok(())
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    #[test]
    fn mode_hub_preset_disables_panel_and_lan_discovery() {
        let default_parsed = parse_hub_cli_args(&[]).unwrap();
        assert!(default_parsed.enable_panel);
        assert!(default_parsed.enable_lan_discovery);

        let hub_args: Vec<String> = vec!["--mode".into(), "hub".into()];
        let hub_parsed = parse_hub_cli_args(&hub_args).unwrap();
        assert!(!hub_parsed.enable_panel, "--mode hub 应默认关闭本地面板");
        assert!(!hub_parsed.open_panel);
        assert!(
            !hub_parsed.enable_lan_discovery,
            "--mode hub 应关闭局域网 UDP 自动发现广播"
        );
        assert!(!hub_parsed.disable_node_dist);

        let relay_args: Vec<String> = vec![
            "--mode".into(),
            "hub".into(),
            "--disable-local-executor".into(),
            "--disable-node-dist".into(),
        ];
        let relay_parsed = parse_hub_cli_args(&relay_args).unwrap();
        assert!(relay_parsed.disable_local_executor);
        assert!(relay_parsed.disable_node_dist);
    }
}
