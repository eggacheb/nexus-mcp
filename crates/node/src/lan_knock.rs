use std::io::{self, IsTerminal, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
#[cfg(any(windows, target_os = "macos"))]
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use nexus_executor::wire::{
    KnockPollRequest, KnockPollResponse, KnockStartRequest, KnockStartResponse, decode_pair_code,
    hub_http_to_ws_url,
};
use serde_json::Value;

use crate::pairing::{
    NodeCredentials, build_http_client, detect_default_shell_label, detect_hostname,
    detect_os_label, validate_hub_and_ws_urls, validate_hub_base_url,
};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const DISCOVERY_PORT: u16 = 8789;
pub const DISCOVERY_REQ_MAGIC: &[u8] = b"NEXUS_NODE_DISCOVER_V1";
pub const DISCOVERY_RES_MAGIC: &str = "NEXUS_HUB_HERE_V1";

pub fn discover_lan_hub(timeout: Duration) -> Option<String> {
    discover_lan_hub_on_port(DISCOVERY_PORT, timeout)
}

pub fn discover_lan_hub_on_port(port: u16, timeout: Duration) -> Option<String> {
    let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    let _ = sock.set_broadcast(true);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));

    let targets = [
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::BROADCAST, port)),
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)),
    ];

    let started = Instant::now();
    let mut buf = [0u8; 1024];
    let mut sent_rounds = 0;

    while started.elapsed() < timeout {
        if sent_rounds < 2 {
            for addr in &targets {
                let _ = sock.send_to(DISCOVERY_REQ_MAGIC, addr);
            }
            sent_rounds += 1;
        }
        if let Ok((n, peer)) = sock.recv_from(&mut buf)
            && let Ok(val) = serde_json::from_slice::<Value>(&buf[..n])
            && val.get("magic").and_then(Value::as_str) == Some(DISCOVERY_RES_MAGIC)
            && let Some(mcp_port) = val.get("port").and_then(Value::as_u64)
            && (1..=65535).contains(&mcp_port)
        {
            let host = match peer.ip() {
                std::net::IpAddr::V4(v4) => v4.to_string(),
                std::net::IpAddr::V6(v6) => format!("[{v6}]"),
            };
            return Some(format!("http://{host}:{mcp_port}"));
        }
    }
    None
}

pub fn extract_pair_code_from_text(raw: &str) -> Option<String> {
    for token in raw.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>')) {
        let trimmed = token.trim();
        if trimmed.starts_with("nxp1_") && trimmed.len() >= 20 && decode_pair_code(trimmed).is_ok() {
            return Some(trimmed.to_string());
        }
    }
    None
}

pub fn detect_pair_code_from_clipboard() -> Option<String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        for prog in ["powershell.exe", "pwsh.exe"] {
            let out = Command::new(prog)
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-WindowStyle",
                    "Hidden",
                    "-Command",
                    "Get-Clipboard",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            if let Ok(o) = out
                && o.status.success()
            {
                let text = String::from_utf8_lossy(&o.stdout);
                if let Some(code) = extract_pair_code_from_text(&text) {
                    return Some(code);
                }
                break;
            }
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        let out = Command::new("/usr/bin/pbpaste")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        extract_pair_code_from_text(&String::from_utf8_lossy(&out.stdout))
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        None
    }
}

fn confirm_answer_is_yes(input: &str) -> bool {
    matches!(input.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// 对剪贴板或局域网 UDP 自动发现的目标主控进行交互式二次确认，防止零交互静默劫持并安装常驻服务。
pub fn confirm_auto_discovered_target(
    source_label: &str,
    target_hub_url: &str,
    auto_confirm: bool,
) -> Result<(), String> {
    if auto_confirm {
        eprintln!(
            "[nexus-node] 已通过{source_label}发现目标主控 ({target_hub_url})，已指定 --yes 自动确认继续。"
        );
        return Ok(());
    }
    if !io::stdin().is_terminal() {
        return Err(format!(
            "通过{source_label}发现了目标主控 ({target_hub_url})，但当前标准输入非交互终端；为防止静默劫持，已安全中止（如确认信任该主控，请显式传入 --yes 或使用 --pair / --knock）。"
        ));
    }
    eprintln!();
    eprintln!("[nexus-node] 安全确认：通过{source_label}发现目标主控:");
    eprintln!("  目标主控地址: {target_hub_url}");
    eprint!("是否信任该主控并继续配对/安装后台节点服务？[y/N]: ");
    let _ = io::stderr().flush();

    let mut line = String::new();
    let n = io::stdin()
        .read_line(&mut line)
        .map_err(|e| format!("读取终端确认输入失败: {e}"))?;
    if n == 0 {
        return Err(
            "标准输入已结束（EOF），未收到用户确认，已安全中止自动配对与服务安装。".to_string(),
        );
    }
    if confirm_answer_is_yes(&line) {
        Ok(())
    } else {
        Err(format!(
            "用户未确认接入目标主控 ({target_hub_url})，已安全中止。"
        ))
    }
}

pub fn prompt_interactive_pair_input() -> Result<String, String> {
    eprintln!();
    eprintln!("========================================================");
    eprintln!("  Nexus MCP 客户端节点向导（零配置接入）");
    eprintln!("========================================================");
    eprintln!("未在剪贴板或当前局域网自动发现主控。");
    eprint!("请粘贴主控面板生成的 nxp1_ 配对码（或主控地址如 http://192.168.1.10:8787）并按回车: ");
    let _ = io::stderr().flush();

    let mut line = String::new();
    io::stdin()
        .read_line(&mut line)
        .map_err(|e| format!("读取终端输入失败: {e}"))?;
    let trimmed = line.trim().to_string();
    if trimmed.is_empty() {
        return Err("未输入配对码或主控地址，已退出。".to_string());
    }
    Ok(trimmed)
}

pub async fn knock_and_wait(
    hub_base_url: &str,
    requested_label: Option<&str>,
    max_wait: Duration,
) -> Result<NodeCredentials, String> {
    let hub_url = validate_hub_base_url(hub_base_url)?;
    let client = build_http_client()?;
    let start_req = KnockStartRequest {
        hostname: detect_hostname(),
        os: detect_os_label().to_string(),
        arch: std::env::consts::ARCH.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        shell: detect_default_shell_label().to_string(),
        requested_label: requested_label.map(str::trim).filter(|s| !s.is_empty()).map(String::from),
    };

    let start_resp = client
        .post(format!("{hub_url}/node/knock"))
        .json(&start_req)
        .send()
        .await
        .map_err(|e| format!("发起局域网敲门失败 ({hub_url}): {e}"))?;

    if !start_resp.status().is_success() {
        let status = start_resp.status();
        let text = start_resp.text().await.unwrap_or_default();
        return Err(format!("敲门请求被拒绝 (HTTP {status}): {text}"));
    }

    let started: KnockStartResponse = start_resp
        .json()
        .await
        .map_err(|e| format!("解析敲门回执失败: {e}"))?;

    let deadline = tokio::time::Instant::now() + max_wait;
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err("等待主控面板放行超时，请重新发起敲门".to_string());
        }
        tokio::time::sleep(Duration::from_millis(1200)).await;

        let poll_resp = client
            .post(format!("{hub_url}/node/knock/poll"))
            .json(&KnockPollRequest {
                knock_id: started.knock_id.clone(),
                poll_secret: started.poll_secret.clone(),
            })
            .send()
            .await
            .map_err(|e| format!("轮询敲门状态失败: {e}"))?;

        if !poll_resp.status().is_success() {
            let status = poll_resp.status();
            let text = poll_resp.text().await.unwrap_or_default();
            return Err(format!("敲门状态查询失败 (HTTP {status}): {text}"));
        }

        let polled: KnockPollResponse = poll_resp
            .json()
            .await
            .map_err(|e| format!("解析敲门轮询响应失败: {e}"))?;

        match polled.status.as_str() {
            "pending" => continue,
            "approved" => {
                let node_id = polled.node_id.ok_or("敲门放行响应缺少 nodeId")?;
                let node_token = polled.node_token.ok_or("敲门放行响应缺少 nodeToken")?;
                let label = polled.label.unwrap_or_else(|| node_id.clone());
                let raw_hub = polled
                    .hub_url
                    .filter(|u| !u.trim().is_empty())
                    .unwrap_or_else(|| hub_url.clone());
                let raw_ws = match polled.ws_url {
                    Some(w) if !w.trim().is_empty() => w,
                    _ => hub_http_to_ws_url(&hub_url)?,
                };
                let (final_hub, ws_url) =
                    validate_hub_and_ws_urls(&hub_url, &raw_hub, &raw_ws)?;
                return Ok(NodeCredentials {
                    node_id,
                    label,
                    node_token,
                    hub_url: final_hub,
                    ws_url,
                    local_grants: None,
                });
            }
            "rejected" => return Err("主控已拒绝本次敲门接入请求".to_string()),
            "expired" => return Err("敲门请求已过期，请重试".to_string()),
            other => return Err(format!("未知的敲门状态: {other}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_executor::wire::encode_pair_code;

    #[test]
    fn extract_pair_code_finds_valid_code_inside_dirty_clipboard_text() {
        let code = encode_pair_code("https://mcp.example.com", "ps_test_secret_123456");
        let dirty = format!("请运行以下命令接入:\r\n  irm \"https://x\" ; {code}  \n谢谢");
        assert_eq!(extract_pair_code_from_text(&dirty), Some(code));
        assert_eq!(extract_pair_code_from_text("nxp1_not_valid_base64_json"), None);
    }

    #[test]
    fn udp_lan_discovery_roundtrip_on_ephemeral_port() {
        let hub_sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = hub_sock.local_addr().unwrap().port();
        let responder = std::thread::spawn(move || {
            let mut buf = [0u8; 256];
            if let Ok((n, peer)) = hub_sock.recv_from(&mut buf)
                && &buf[..n] == DISCOVERY_REQ_MAGIC
            {
                let reply = r#"{"magic":"NEXUS_HUB_HERE_V1","port":18787,"version":"0.7.0"}"#;
                let _ = hub_sock.send_to(reply.as_bytes(), peer);
            }
        });

        let found = discover_lan_hub_on_port(port, Duration::from_secs(2));
        let _ = responder.join();
        assert_eq!(found.as_deref(), Some("http://127.0.0.1:18787"));
    }

    #[test]
    fn confirm_answer_requires_explicit_yes() {
        assert!(confirm_answer_is_yes("y"));
        assert!(confirm_answer_is_yes("Y"));
        assert!(confirm_answer_is_yes("yes"));
        assert!(confirm_answer_is_yes(" YES \r\n"));
        assert!(!confirm_answer_is_yes(""));
        assert!(!confirm_answer_is_yes("n"));
        assert!(!confirm_answer_is_yes("no"));
        assert!(!confirm_answer_is_yes("maybe"));
        assert!(confirm_auto_discovered_target("测试", "http://127.0.0.1:8787", true).is_ok());
    }
}
