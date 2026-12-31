//! `nexus-node` 命令行与零门槛双击交互启动入口（同时复用于 `nexus-server --mode node`）。

use std::path::PathBuf;
use std::time::Duration;

use nexus_executor::PathGrant;
use nexus_executor::wire::decode_pair_code;
use tokio::sync::watch;

use crate::install::{
    canonical_node_config_path, canonical_node_pid_path, confirm_auto_discovered_target,
    detect_pair_code_from_clipboard, discover_lan_hub, extract_pair_code_from_text,
    install_and_start_daemon, prompt_interactive_pair_input, uninstall_daemon,
    write_daemon_pid_file,
};
use crate::pairing::validate_hub_base_url;
use crate::{
    NodeAgentOptions, NodeCredentials, knock_and_wait, load_node_credentials, redeem_pair_code,
    pairing::redeem_pair_code_with_server,
    run_node_agent, save_node_credentials,
};

fn legacy_node_config_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA")
            && !local.trim().is_empty()
        {
            return Some(
                PathBuf::from(local.trim())
                    .join("nexus-node")
                    .join("node.json"),
            );
        }
        if let Ok(up) = std::env::var("USERPROFILE")
            && !up.trim().is_empty()
        {
            return Some(
                PathBuf::from(up.trim())
                    .join("AppData")
                    .join("Local")
                    .join("nexus-node")
                    .join("node.json"),
            );
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
            && !xdg.trim().is_empty()
        {
            return Some(
                PathBuf::from(xdg.trim())
                    .join("nexus-node")
                    .join("node.json"),
            );
        }
        if let Ok(home) = std::env::var("HOME")
            && !home.trim().is_empty()
        {
            return Some(
                PathBuf::from(home.trim())
                    .join(".config")
                    .join("nexus-node")
                    .join("node.json"),
            );
        }
    }
    None
}

fn resolve_default_node_config_path(primary: PathBuf, legacy: Option<PathBuf>) -> (PathBuf, bool) {
    if primary.is_file() {
        return (primary, false);
    }
    if let Some(leg) = legacy
        && leg.is_file()
    {
        // 只读兜底兼容旧目录 nexus-node/node.json
        return (leg, true);
    }
    (primary, false)
}

fn default_node_config_path() -> (PathBuf, bool, PathBuf) {
    if let Ok(override_path) = std::env::var("NEXUS_NODE_CONFIG") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            return (p.clone(), true, p);
        }
    }
    let primary = canonical_node_config_path();
    let (read_path, _used_legacy) =
        resolve_default_node_config_path(primary.clone(), legacy_node_config_path());
    (read_path, false, primary)
}

async fn pair_or_knock_from_token_or_url(
    raw: &str,
    label: Option<&str>,
) -> Result<NodeCredentials, String> {
    let trimmed = raw.trim();
    if let Some(code) = extract_pair_code_from_text(trimmed) {
        eprintln!("[nexus-node] 正在向主控兑换一次性配对码…");
        redeem_pair_code(&code, label).await
    } else if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        eprintln!(
            "[nexus-node] 已向主控 ({trimmed}) 发起敲门，请在主控网页「设备节点」点击「允许接入」…"
        );
        knock_and_wait(trimmed, label, Duration::from_secs(300)).await
    } else if trimmed.contains(':')
        || trimmed.starts_with("192.168.")
        || trimmed.starts_with("10.")
        || trimmed.starts_with("172.")
    {
        let url = format!("http://{trimmed}");
        eprintln!(
            "[nexus-node] 已向主控 ({url}) 发起敲门，请在主控网页「设备节点」点击「允许接入」…"
        );
        knock_and_wait(&url, label, Duration::from_secs(300)).await
    } else {
        Err(format!(
            "无法识别输入 \"{trimmed}\"（请输入 nxp1_ 开头的配对码，或 http://主控IP:8787 地址）"
        ))
    }
}

pub async fn run_node_cli(args: &[String]) -> Result<(), String> {
    let (mut config_path, mut explicit_config, mut save_config_path) = default_node_config_path();
    let mut pair_code: Option<String> = None;
    let mut server_url: Option<String> = None;
    let mut knock_url: Option<String> = None;
    let mut label: Option<String> = None;
    let mut allow_dirs: Vec<PathGrant> = Vec::new();
    let mut pair_only = false;
    let mut install_service = false;
    let mut uninstall_service = false;
    let mut daemon_mode = false;
    let mut auto_discover = false;
    let mut auto_confirm = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" => {
                i += 2;
                continue;
            }
            "--config" if i + 1 < args.len() => {
                config_path = PathBuf::from(&args[i + 1]);
                save_config_path = config_path.clone();
                explicit_config = true;
                i += 2;
                continue;
            }
            "--pair" if i + 1 < args.len() => {
                pair_code = Some(args[i + 1].clone());
                i += 2;
                continue;
            }
            "--server" | "--hub" if i + 1 < args.len() => {
                server_url = Some(args[i + 1].clone());
                i += 2;
                continue;
            }
            "--knock" if i + 1 < args.len() => {
                knock_url = Some(args[i + 1].clone());
                i += 2;
                continue;
            }
            "--discover" => {
                auto_discover = true;
                i += 1;
                continue;
            }
            "--yes" | "-y" => {
                auto_confirm = true;
                i += 1;
                continue;
            }
            "--install" => {
                install_service = true;
                i += 1;
                continue;
            }
            "--uninstall" => {
                uninstall_service = true;
                i += 1;
                continue;
            }
            "--daemon" => {
                daemon_mode = true;
                i += 1;
                continue;
            }
            "--label" if i + 1 < args.len() => {
                label = Some(args[i + 1].clone());
                i += 2;
                continue;
            }
            "--allow-dir" if i + 1 < args.len() => {
                allow_dirs.push(PathGrant {
                    path: args[i + 1].clone(),
                    readonly: false,
                    label: None,
                });
                i += 2;
                continue;
            }
            "--allow-ro-dir" if i + 1 < args.len() => {
                allow_dirs.push(PathGrant {
                    path: args[i + 1].clone(),
                    readonly: true,
                    label: None,
                });
                i += 2;
                continue;
            }
            "--pair-only" => {
                pair_only = true;
                i += 1;
                continue;
            }
            "--version" | "-V" => {
                println!("nexus-node {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--help" | "-h" => {
                println!(
                    "nexus-node (v{}) — 纯 Rust 零配置轻量多节点客户端

用法:
  nexus-node                                      # 双击零配置启动：自动读剪贴板配对码 / UDP 自动发现局域网主控并经确认后安装后台常驻
  nexus-node --install --server <主控URL> --pair <XXXX-XXXX> # 凭 8 位短配对码配对并安装为后台常驻服务
  nexus-node --install --knock <http://主控:8787> # 局域网免码敲门并安装为无黑框后台常驻服务
  nexus-node --uninstall                          # 停止后台常驻节点并移除开机自启
  nexus-node [--config <node.json>] [--yes] [--allow-dir <读写目录>] [--allow-ro-dir <只读目录>]",
                    env!("CARGO_PKG_VERSION")
                );
                return Ok(());
            }
            other => {
                if other.starts_with("nxp1_") && pair_code.is_none() {
                    pair_code = Some(other.to_string());
                    i += 1;
                    continue;
                }
                return Err(format!("未知的节点命令行参数: {other}（使用 --help 查看帮助）"));
            }
        }
    }

    if uninstall_service {
        uninstall_daemon()?;
        eprintln!("[nexus-node] 已停止后台常驻进程并清理开机自启项。");
        return Ok(());
    }

    // Windows 下直接调用 `--daemon` 时自动剥离控制台窗口，保证零黑框运行
    #[cfg(windows)]
    if daemon_mode && crate::install::maybe_detach_windows_daemon(args)? {
        return Ok(());
    }

    let is_zero_arg_launch = !explicit_config
        && !daemon_mode
        && pair_code.is_none()
        && knock_url.is_none()
        && !auto_discover
        && !pair_only;

    let mut creds = if let Some(ref code) = pair_code {
        eprintln!("[nexus-node] 正在向主控兑换一次性配对码…");
        let mut redeemed = redeem_pair_code_with_server(code, server_url.as_deref(), label.as_deref()).await?;
        if !allow_dirs.is_empty() {
            redeemed.local_grants = Some(allow_dirs.clone());
        }
        if !install_service || explicit_config {
            save_node_credentials(&save_config_path, &redeemed)?;
        }
        redeemed
    } else if let Some(ref url) = knock_url {
        eprintln!(
            "[nexus-node] 已向局域网主控 ({url}) 发起敲门，请在主控面板「设备节点」页点击「允许接入」…"
        );
        let mut approved = knock_and_wait(url, label.as_deref(), Duration::from_secs(300)).await?;
        if !allow_dirs.is_empty() {
            approved.local_grants = Some(allow_dirs.clone());
        }
        if !install_service || explicit_config {
            save_node_credentials(&save_config_path, &approved)?;
        }
        approved
    } else if auto_discover {
        let Some(found_url) = discover_lan_hub(Duration::from_millis(1200)) else {
            return Err("未在当前局域网发现运行中的 Nexus MCP 主控".to_string());
        };
        confirm_auto_discovered_target("局域网 UDP 广播", &found_url, auto_confirm)?;
        eprintln!(
            "[nexus-node] 已确认局域网主控 ({found_url}) 并发送敲门请求，请在主控面板点击「允许接入」…"
        );
        let mut approved =
            knock_and_wait(&found_url, label.as_deref(), Duration::from_secs(300)).await?;
        if !allow_dirs.is_empty() {
            approved.local_grants = Some(allow_dirs.clone());
        }
        if !install_service || explicit_config {
            save_node_credentials(&save_config_path, &approved)?;
        }
        approved
    } else if is_zero_arg_launch {
        // 无参双击启动：
        // 1) 若剪贴板中有新的有效 nxp1_ 配对码，先展示目标主控并经用户确认（或显式 --yes）后再兑换并安装守护；
        // 2) 否则若本机已有 node.json，自动升级替换二进制并重启单实例守护（绝不拉起第二个前台实例互踢！）；
        // 3) 否则执行首次 UDP 局域网自动发现（同样须经用户确认或 --yes）-> 交互粘贴向导并安装后台守护。
        install_service = true;
        if let Some(clip_code) = detect_pair_code_from_clipboard() {
            let decoded = decode_pair_code(&clip_code)?;
            let safe_hub_url = validate_hub_base_url(&decoded.u)?;
            confirm_auto_discovered_target("剪贴板配对码", &safe_hub_url, auto_confirm)?;
            let c = redeem_pair_code(&clip_code, label.as_deref()).await?;
            eprintln!("[nexus-node] 已从剪贴板识别配对码并完成兑换！");
            c
        } else if config_path.is_file() {
            load_node_credentials(&config_path)?
        } else if let Some(lan_url) = discover_lan_hub(Duration::from_millis(900)) {
            confirm_auto_discovered_target("局域网 UDP 广播", &lan_url, auto_confirm)?;
            eprintln!(
                "[nexus-node] 已确认局域网主控 ({lan_url})！请在主控网页「设备节点」点击「允许接入」…"
            );
            knock_and_wait(&lan_url, label.as_deref(), Duration::from_secs(300)).await?
        } else {
            let manual = prompt_interactive_pair_input()?;
            pair_or_knock_from_token_or_url(&manual, label.as_deref()).await?
        }
    } else {
        load_node_credentials(&config_path)?
    };

    if !allow_dirs.is_empty() {
        creds.local_grants = Some(allow_dirs);
    }

    if pair_only {
        eprintln!(
            "[nexus-node] 配对成功！节点 ID: {} ({})",
            creds.node_id, creds.label
        );
        return Ok(());
    }

    if install_service {
        let installed_home = install_and_start_daemon(&creds)?;
        eprintln!(
            "[nexus-node] 安装并启动成功！节点 「{}」({}) 已在后台无黑框常驻，并已注册开机自启（目录: {}）。",
            creds.label,
            creds.node_id,
            installed_home.display()
        );
        return Ok(());
    }

    let pid_path = config_path
        .parent()
        .map(|p| p.join("node.pid"))
        .unwrap_or_else(canonical_node_pid_path);
    if daemon_mode {
        write_daemon_pid_file(&pid_path);
    }

    let output_dir = config_path
        .parent()
        .map(|p| p.join("logs").join("node-outputs"));

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            let mut sigterm =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = async {
                    if let Some(ref mut s) = sigterm {
                        let _ = s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {}
            }
            let _ = shutdown_tx.send(true);
        }
        #[cfg(not(unix))]
        {
            if tokio::signal::ctrl_c().await.is_ok() {
                let _ = shutdown_tx.send(true);
            }
        }
    });

    if !daemon_mode {
        eprintln!(
            "[nexus-node] 节点 {} ({}) 正在连接主控 {} …",
            creds.node_id, creds.label, creds.ws_url
        );
    }
    let res = run_node_agent(
        NodeAgentOptions {
            credentials: creds,
            output_dir,
        },
        shutdown_rx,
    )
    .await;
    if daemon_mode {
        let _ = std::fs::remove_file(&pid_path);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::{canonical_node_config_path, resolve_default_node_config_path};
    use std::fs;

    #[test]
    fn default_node_config_path_unifies_to_nexus_mcp_node_with_legacy_fallback() {
        let canonical = canonical_node_config_path();
        assert_eq!(
            canonical.file_name().and_then(|s| s.to_str()),
            Some("node.json")
        );
        assert_eq!(
            canonical
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str()),
            Some("nexus-mcp-node")
        );

        let base = std::env::temp_dir().join(format!(
            "nexus-node-cfg-fallback-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let primary = base.join("nexus-mcp-node").join("node.json");
        let legacy = base.join("nexus-node").join("node.json");

        // 1. 两者均不存在 -> 默认返回新目录 nexus-mcp-node/node.json
        let (p1, used_legacy1) =
            resolve_default_node_config_path(primary.clone(), Some(legacy.clone()));
        assert_eq!(p1, primary);
        assert!(!used_legacy1);

        // 2. 仅旧目录存在 -> 只读兜底返回旧目录
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        fs::write(&legacy, "{}").unwrap();
        let (p2, used_legacy2) =
            resolve_default_node_config_path(primary.clone(), Some(legacy.clone()));
        assert_eq!(p2, legacy);
        assert!(used_legacy2);

        // 3. 新目录存在 -> 优先返回新目录
        fs::create_dir_all(primary.parent().unwrap()).unwrap();
        fs::write(&primary, "{}").unwrap();
        let (p3, used_legacy3) =
            resolve_default_node_config_path(primary.clone(), Some(legacy.clone()));
        assert_eq!(p3, primary);
        assert!(!used_legacy3);

        let _ = fs::remove_dir_all(&base);
    }
}
