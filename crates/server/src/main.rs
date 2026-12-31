//! `nexus-server` 纯 Rust 统一入口二进制：
//! - 默认模式：启动 MCP 主控 + 本地回环管理 API + 进程内 0ms 本地执行器 + 多节点调度与客户端自托管分发中心
//! - `--mode hub`：公网 VPS / Docker 纯服务端主控模式（单端口同时承载 MCP、Node WS 与 Bearer 鉴权远程管理 API）
//! - `--mode node`（或可执行文件名以 `nexus-node` 开头，或携带 `--pair`/`--knock`/`--install`/`--daemon` 等节点参数）：零配置轻量客户端节点模式
//! - `--stdio`：标准输入输出单机直连 MCP 模式

use std::path::Path;

fn is_invoked_as_node_binary() -> bool {
    let check_os = |os: &std::ffi::OsStr| -> bool {
        Path::new(os)
            .file_stem()
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
            .is_some_and(|stem| stem.starts_with("nexus-node"))
    };
    let arg0_hit = std::env::args_os().next().is_some_and(|s| check_os(&s));
    let exe_hit = std::env::current_exe()
        .ok()
        .is_some_and(|p| check_os(p.as_os_str()));
    arg0_hit || exe_hit
}

fn has_node_only_cli_flags(args: &[String]) -> bool {
    let explicit_server_mode = args.windows(2).any(|w| {
        w[0] == "--mode"
            && (w[1].eq_ignore_ascii_case("hub") || w[1].eq_ignore_ascii_case("relay"))
    });
    if explicit_server_mode {
        return false;
    }
    args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--pair"
                | "--knock"
                | "--discover"
                | "--install"
                | "--uninstall"
                | "--daemon"
                | "--pair-only"
                | "--allow-dir"
                | "--allow-ro-dir"
        ) || a.starts_with("nxp1_")
    })
}

fn print_help() {
    println!(
        "nexus-server (v{}) — 100% 纯 Rust 多节点 MCP 主控、纯中继与执行引擎

用法:
  nexus-server [--config <config.json>] [--no-panel] [--disable-local-executor] [--disable-node-dist]
  nexus-server --mode relay [--config <config.json>]
  nexus-server --mode hub [--config <config.json>] [--disable-local-executor] [--disable-node-dist]
  nexus-server --mode node [--install] [--server <主控URL> --pair <XXXX-XXXX> | --knock <主控地址>]
  nexus-server --stdio [--config <config.json>]",
        env!("CARGO_PKG_VERSION")
    );
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag_node_mode = args
        .windows(2)
        .any(|w| w[0] == "--mode" && w[1].eq_ignore_ascii_case("node"));
    let is_node_mode =
        is_invoked_as_node_binary() || flag_node_mode || has_node_only_cli_flags(&args);

    if !is_node_mode {
        if args.iter().any(|a| a == "--version" || a == "-V") {
            println!("nexus-server {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        if args.iter().any(|a| a == "--help" || a == "-h") {
            print_help();
            return;
        }
    }

    let result = if is_node_mode {
        nexus_node::run_node_cli(&args).await
    } else {
        nexus_hub::run_hub_cli(&args).await
    };

    if let Err(err) = result {
        let prefix = if is_node_mode {
            "nexus-node"
        } else {
            "nexus-server"
        };
        eprintln!("[{prefix}] 启动失败: {err}");
        std::process::exit(1);
    }
}
