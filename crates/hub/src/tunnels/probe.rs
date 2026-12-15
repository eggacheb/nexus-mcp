use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::ingress::PROBE_HEADER_NAME;

pub const DEFAULT_METRICS_PORT: u16 = 20241;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub ms: u64,
}

#[derive(Debug, Clone)]
pub struct MetricsProbe {
    pub ok: bool,
    pub ready_connections: u64,
    pub error: Option<String>,
}

/// 探测本机 cloudflared metrics `/ready`（直连 127.0.0.1 TCP，绕过任何系统代理）。
pub async fn probe_cloudflared_metrics(port: u16) -> MetricsProbe {
    let addr = format!("127.0.0.1:{port}");
    let connect_fut = TcpStream::connect(&addr);
    let Ok(Ok(mut stream)) = tokio::time::timeout(Duration::from_millis(800), connect_fut).await
    else {
        return MetricsProbe {
            ok: false,
            ready_connections: 0,
            error: Some("连接 metrics 端口超时或未监听".to_string()),
        };
    };

    let req = format!(
        "GET /ready HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(req.as_bytes()).await.is_err() {
        return MetricsProbe {
            ok: false,
            ready_connections: 0,
            error: Some("写入 metrics 请求失败".to_string()),
        };
    }

    let mut raw = vec![0u8; 4096];
    let Ok(Ok(n)) = tokio::time::timeout(Duration::from_millis(800), stream.read(&mut raw)).await
    else {
        return MetricsProbe {
            ok: false,
            ready_connections: 0,
            error: Some("读取 metrics 响应超时".to_string()),
        };
    };
    let text = String::from_utf8_lossy(&raw[..n]);
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return MetricsProbe {
            ok: false,
            ready_connections: 0,
            error: Some("metrics 响应格式无效".to_string()),
        };
    };
    let code = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if code != 200 && code != 503 {
        return MetricsProbe {
            ok: false,
            ready_connections: 0,
            error: Some(format!("HTTP {code}")),
        };
    }
    if let Ok(val) = serde_json::from_str::<Value>(body.trim())
        && let Some(rc) = val.get("readyConnections").and_then(Value::as_u64)
    {
        return MetricsProbe {
            ok: true,
            ready_connections: rc,
            error: None,
        };
    }
    if code == 200 {
        return MetricsProbe {
            ok: true,
            ready_connections: 0,
            error: None,
        };
    }
    MetricsProbe {
        ok: false,
        ready_connections: 0,
        error: Some("HTTP 503".to_string()),
    }
}

/// 一次性手动探测公网入口 `/health`（携带进程内随机 `X-Nexus-Probe` 头穿透 google 门禁）。
pub async fn probe_public_tunnel(target_url: Option<&str>, probe_token: &str) -> ProbeResult {
    let Some(raw) = target_url.map(str::trim).filter(|s| !s.is_empty()) else {
        return ProbeResult {
            ok: false,
            status: None,
            error: Some("当前没有可用的公网隧道地址".to_string()),
            ms: 0,
        };
    };
    let started = Instant::now();
    let endpoint = format!("{}/health", raw.trim_end_matches('/'));
    let client = match reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return ProbeResult {
                ok: false,
                status: None,
                error: Some(e.to_string()),
                ms: started.elapsed().as_millis() as u64,
            };
        }
    };

    let mut req = client.get(&endpoint);
    if !probe_token.is_empty() {
        req = req.header(PROBE_HEADER_NAME, probe_token);
    }
    match req.send().await {
        Ok(resp) => {
            let code = resp.status().as_u16();
            let ms = started.elapsed().as_millis() as u64;
            if code == 200 {
                ProbeResult {
                    ok: true,
                    status: Some(code),
                    error: None,
                    ms,
                }
            } else {
                ProbeResult {
                    ok: false,
                    status: Some(code),
                    error: Some(format!("HTTP {code}")),
                    ms,
                }
            }
        }
        Err(e) => ProbeResult {
            ok: false,
            status: None,
            error: Some(e.to_string()),
            ms: started.elapsed().as_millis() as u64,
        },
    }
}
