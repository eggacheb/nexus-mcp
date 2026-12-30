use std::error::Error as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::ingress::PROBE_HEADER_NAME;

pub const DEFAULT_METRICS_PORT: u16 = 20241;

fn format_probe_http_error(code: u16) -> String {
    match code {
        404 => "HTTP 404（隧道已连通但域名未匹配到本机 MCP 服务，请检查命名隧道 config.yml 或外部反代的域名与端口转发规则）".to_string(),
        502 | 503 => format!(
            "HTTP {code}（公网入口已连通但本机后端未响应，请检查本地 SSH 隧道 / 外部反代或 config.yml 转发端口是否与当前 MCP 端口一致）"
        ),
        530 => "HTTP 530（Cloudflare 隧道连接未就绪或 DNS 指向了离线隧道）".to_string(),
        _ => format!("HTTP {code}"),
    }
}

fn format_probe_transport_error(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        return "探测超时（请检查公网域名是否可达或本地代理设置）".to_string();
    }
    let mut chain = err.to_string().to_ascii_lowercase();
    let mut cur = err.source();
    while let Some(src) = cur {
        chain.push(' ');
        chain.push_str(&src.to_string().to_ascii_lowercase());
        cur = src.source();
    }
    if chain.contains("dns")
        || chain.contains("no such host")
        || chain.contains("name or service not known")
        || chain.contains("failed to lookup")
    {
        return "域名 DNS 未解析（请确认已在 DNS 添加该子域的 CNAME 记录并等待生效）".to_string();
    }
    if chain.contains("tls")
        || chain.contains("ssl")
        || chain.contains("handshake")
        || chain.contains("certificate")
        || chain.contains("schannel")
        || chain.contains("rustls")
    {
        return "TLS 握手失败（常见原因：域名 DNS 未配置或未生效、证书未就绪，或本地代理拦截）".to_string();
    }
    if err.is_connect() || chain.contains("refused") || chain.contains("reset") {
        return "无法连接到公网入口（请检查域名 DNS、隧道进程及网络代理）".to_string();
    }
    format!("公网探测请求失败（{}）", err)
}

/// 去掉 YAML 行内非引号包裹的 `#` 注释。
fn strip_yaml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '\'' => in_single = true,
            '"' => in_double = true,
            '#' => return &line[..idx],
            _ => {}
        }
    }
    line
}

#[derive(Debug, Clone)]
struct IngressItem {
    start_idx: usize,
    hostname: Option<(usize, String)>,
    service: Option<(usize, String, bool)>,
    prop_indent: String,
}

fn find_ingress_section(lines: &[String]) -> Result<Option<(usize, usize)>, String> {
    let mut ing_start = None;
    for (idx, raw) in lines.iter().enumerate() {
        let no_comment = strip_yaml_comment(raw);
        if no_comment.starts_with(' ') || no_comment.starts_with('\t') {
            continue;
        }
        let trimmed = no_comment.trim();
        if let Some(rest) = trimmed.strip_prefix("ingress:") {
            if !rest.trim().is_empty() {
                return Err(
                    "当前 config.yml 使用了行内 ingress 语法，请先改为标准多行 YAML 后再一键写入"
                        .to_string(),
                );
            }
            ing_start = Some(idx);
            break;
        }
    }
    let Some(start) = ing_start else {
        return Ok(None);
    };
    let mut end = lines.len();
    for (idx, raw) in lines.iter().enumerate().skip(start + 1) {
        let no_comment = strip_yaml_comment(raw);
        if !no_comment.trim().is_empty()
            && !no_comment.starts_with(' ')
            && !no_comment.starts_with('\t')
        {
            end = idx;
            break;
        }
    }
    Ok(Some((start, end)))
}

fn is_dash_item_at(no_comment: &str, expected_col: Option<usize>) -> Option<(&str, &str)> {
    let lead_len = no_comment
        .bytes()
        .take_while(|b| *b == b' ' || *b == b'\t')
        .count();
    if let Some(col) = expected_col
        && lead_len != col
    {
        return None;
    }
    let rest = &no_comment[lead_len..];
    let after = rest.strip_prefix('-')?;
    if after.is_empty() || after.starts_with(' ') || after.starts_with('\t') {
        Some((&no_comment[..lead_len], after))
    } else {
        None
    }
}

fn parse_ingress_items(
    lines: &[String],
    ing_start: usize,
    ing_end: usize,
) -> (String, Vec<IngressItem>) {
    let mut item_indent: Option<String> = None;
    let mut item_starts: Vec<usize> = Vec::new();
    for (idx, raw) in lines.iter().enumerate().take(ing_end).skip(ing_start + 1) {
        let no_comment = strip_yaml_comment(raw);
        if no_comment.trim().is_empty() {
            continue;
        }
        let expected_col = item_indent.as_ref().map(|s| s.len());
        if let Some((lead, _)) = is_dash_item_at(no_comment, expected_col) {
            if item_indent.is_none() {
                item_indent = Some(lead.to_string());
            }
            item_starts.push(idx);
        }
    }

    let indent_str = item_indent.unwrap_or_else(|| "  ".to_string());
    let item_col = indent_str.len();
    let mut items = Vec::with_capacity(item_starts.len());

    for (pos, &start_idx) in item_starts.iter().enumerate() {
        let end_idx = item_starts.get(pos + 1).copied().unwrap_or(ing_end);
        let mut hostname: Option<(usize, String)> = None;
        let mut service: Option<(usize, String, bool)> = None;
        let mut prop_col: Option<usize> = None;
        let mut prop_indent = format!("{indent_str}  ");

        let first_nc = strip_yaml_comment(&lines[start_idx]);
        if let Some((_, after_dash)) = is_dash_item_at(first_nc, Some(item_col)) {
            let ws_after = after_dash
                .bytes()
                .take_while(|b| *b == b' ' || *b == b'\t')
                .count();
            let inline = after_dash[ws_after..].trim();
            if !inline.is_empty() {
                let col = item_col + 1 + ws_after;
                prop_col = Some(col);
                prop_indent = " ".repeat(col);
                if let Some(rest) = inline.strip_prefix("hostname:") {
                    let h = rest.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
                    if !h.is_empty() {
                        hostname = Some((start_idx, h));
                    }
                } else if let Some(rest) = inline.strip_prefix("service:") {
                    let s = rest.trim().trim_matches(['"', '\'']).to_string();
                    if !s.is_empty() {
                        service = Some((start_idx, s, true));
                    }
                }
            }
        }

        for (idx, raw) in lines.iter().enumerate().take(end_idx).skip(start_idx + 1) {
            let no_comment = strip_yaml_comment(raw);
            let trimmed = no_comment.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lead_len = no_comment
                .bytes()
                .take_while(|b| *b == b' ' || *b == b'\t')
                .count();
            if lead_len <= item_col {
                continue;
            }
            let expected_prop = match prop_col {
                Some(c) => c,
                None => {
                    prop_col = Some(lead_len);
                    prop_indent = no_comment[..lead_len].to_string();
                    lead_len
                }
            };
            if lead_len != expected_prop {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("hostname:") {
                let h = rest.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
                if !h.is_empty() && hostname.is_none() {
                    hostname = Some((idx, h));
                }
            } else if let Some(rest) = trimmed.strip_prefix("service:") {
                let s = rest.trim().trim_matches(['"', '\'']).to_string();
                if !s.is_empty() && service.is_none() {
                    service = Some((idx, s, false));
                }
            }
        }

        items.push(IngressItem {
            start_idx,
            hostname,
            service,
            prop_indent,
        });
    }

    (indent_str, items)
}

/// 解析 `cloudflared` 的 `config.yml` 中的 `ingress:` 段 `hostname`/`service` 映射，若目标域名缺失或转发端口不匹配则给出清晰中文提示。
pub fn check_named_ingress_hint(
    config_yml: &str,
    target_url: &str,
    local_port: u16,
) -> Option<String> {
    let parsed = url::Url::parse(target_url.trim()).ok()?;
    let target_host = parsed.host_str()?.to_ascii_lowercase();
    let lines: Vec<String> = config_yml.lines().map(String::from).collect();
    let missing_msg = || {
        Some(format!(
            "config.yml 未配置 {target_host} 的转发规则（请添加 hostname 与 service: http://127.0.0.1:{local_port} 并重启隧道）"
        ))
    };
    let Ok(Some((ing_start, ing_end))) = find_ingress_section(&lines) else {
        return missing_msg();
    };
    let (_, items) = parse_ingress_items(&lines, ing_start, ing_end);
    let Some(matched) = items
        .iter()
        .find(|it| it.hostname.as_ref().is_some_and(|(_, h)| h == &target_host))
    else {
        return missing_msg();
    };
    if let Some((_, svc, _)) = matched.service.as_ref()
        && let Ok(svc_url) = url::Url::parse(svc)
        && svc_url.port_or_known_default() != Some(local_port)
    {
        return Some(format!(
            "config.yml 中 {target_host} 当前指向 {svc}，与本实例 MCP 端口 {local_port} 不一致"
        ));
    }
    None
}

/// 提取 `config.yml` 顶层的 `tunnel:` 标识（UUID 或合法名称，拒绝 `-` 开头以防参数注入）。
pub fn parse_tunnel_id(config_yml: &str) -> Option<String> {
    for raw_line in config_yml.lines() {
        let line = strip_yaml_comment(raw_line);
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        if let Some(rest) = line.trim().strip_prefix("tunnel:") {
            let val = rest.trim().trim_matches(['"', '\'']).trim();
            if !val.is_empty()
                && !val.starts_with('-')
                && val
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn validate_ingress_hostname(hostname: &str) -> Result<String, String> {
    let h = hostname.trim().to_ascii_lowercase();
    if h.is_empty() || h.len() > 253 || !h.contains('.') {
        return Err("命名隧道仅支持完整公网域名（不支持 localhost 或 IP）".to_string());
    }
    if !h
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-')
    {
        return Err("域名包含非法字符".to_string());
    }
    if h.split('.')
        .any(|label| label.is_empty() || label.starts_with('-') || label.ends_with('-'))
    {
        return Err("域名格式非法".to_string());
    }
    Ok(h)
}

/// 在 `cloudflared` 的 `config.yml` 中新增或更新指定 `hostname` 的 `ingress` 转发规则，保留原换行符、注释与其他规则。
pub fn upsert_named_ingress_rule(
    config_yml: &str,
    hostname: &str,
    local_port: u16,
) -> Result<String, String> {
    let host = validate_ingress_hostname(hostname)?;
    let eol = if config_yml.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut lines: Vec<String> = config_yml.lines().map(String::from).collect();
    let target_service = format!("http://127.0.0.1:{local_port}");

    // 1. 定位 ingress: 段落范围（拒绝行内流式 ingress: [...]）
    let Some((ing_start, ing_end)) = find_ingress_section(&lines)? else {
        if !lines.is_empty() && !lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.push(String::new());
        }
        lines.push("ingress:".to_string());
        lines.push(format!("  - hostname: {host}"));
        lines.push(format!("    service: {target_service}"));
        lines.push("  - service: http_status:404".to_string());
        return Ok(format!("{}{eol}", lines.join(eol)));
    };

    let (item_indent, items) = parse_ingress_items(&lines, ing_start, ing_end);

    // 2. 若已存在该 hostname，则就地更新其对应的 service 行（兼容 service 在 hostname 前或裸 `-` 换行）
    if let Some(matched) = items
        .iter()
        .find(|it| it.hostname.as_ref().is_some_and(|(_, h)| h == &host))
    {
        if let Some((svc_idx, _, inline_on_dash)) = matched.service.as_ref() {
            if *inline_on_dash {
                lines[*svc_idx] = format!("{item_indent}- service: {target_service}");
            } else {
                let leading: String = lines[*svc_idx]
                    .chars()
                    .take_while(|c| *c == ' ' || *c == '\t')
                    .collect();
                lines[*svc_idx] = format!("{leading}service: {target_service}");
            }
        } else if let Some((h_idx, _)) = matched.hostname.as_ref() {
            lines.insert(
                h_idx + 1,
                format!("{}service: {target_service}", matched.prop_indent),
            );
        }
        return Ok(format!("{}{eol}", lines.join(eol)));
    }

    // 3. 尚未存在该 hostname，在兜底规则（无 hostname 仅有 service 的条目，如 http_status:404）之前插入
    let fallback_idx = items
        .iter()
        .find(|it| it.hostname.is_none() && it.service.is_some())
        .map(|it| it.start_idx);
    let insert_at = fallback_idx.unwrap_or(ing_end);
    let prop_indent = format!("{item_indent}  ");
    lines.insert(insert_at, format!("{prop_indent}service: {target_service}"));
    lines.insert(insert_at, format!("{item_indent}- hostname: {host}"));
    Ok(format!("{}{eol}", lines.join(eol)))
}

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

/// 探测本机 cloudflared metrics `/ready`（直连本机回环 TCP，优先 `127.0.0.1` 并回退 `[::1]`，绕过任何系统代理）。
pub async fn probe_cloudflared_metrics(port: u16) -> MetricsProbe {
    let v4_res = tokio::time::timeout(
        Duration::from_millis(600),
        TcpStream::connect(("127.0.0.1", port)),
    )
    .await;
    let (mut stream, host_header) = match v4_res {
        Ok(Ok(s)) => (s, format!("127.0.0.1:{port}")),
        _ => {
            let v6_res = tokio::time::timeout(
                Duration::from_millis(400),
                TcpStream::connect((std::net::Ipv6Addr::LOCALHOST, port)),
            )
            .await;
            match v6_res {
                Ok(Ok(s)) => (s, format!("[::1]:{port}")),
                _ => {
                    return MetricsProbe {
                        ok: false,
                        ready_connections: 0,
                        error: Some("连接 metrics 端口超时或未监听".to_string()),
                    };
                }
            }
        }
    };

    let req = format!(
        "GET /ready HTTP/1.1\r\nHost: {host_header}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(req.as_bytes()).await.is_err() {
        return MetricsProbe {
            ok: false,
            ready_connections: 0,
            error: Some("写入 metrics 请求失败".to_string()),
        };
    }

    let mut raw = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let read_res = tokio::time::timeout(Duration::from_millis(800), async {
        loop {
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            let remain = 16384usize.saturating_sub(raw.len());
            if remain == 0 {
                break;
            }
            raw.extend_from_slice(&chunk[..n.min(remain)]);
            if raw.len() >= 16384 {
                break;
            }
        }
        Ok::<(), std::io::Error>(())
    })
    .await;
    if !matches!(read_res, Ok(Ok(()))) || raw.is_empty() {
        return MetricsProbe {
            ok: false,
            ready_connections: 0,
            error: Some("读取 metrics 响应超时".to_string()),
        };
    }
    let text = String::from_utf8_lossy(&raw);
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

fn is_forbidden_ipv4(ip: Ipv4Addr) -> bool {
    let oct = ip.octets();
    ip.is_unspecified()
        || oct[0] == 0 // 0.0.0.0/8 (RFC 1122)
        || ip.is_loopback() // 127.0.0.0/8
        || ip.is_private() // 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16
        || ip.is_link_local() // 169.254.0.0/16 (含云元数据服务地址)
        || ip.is_broadcast() // 255.255.255.255
        || ip.is_multicast() // 224.0.0.0/4
        || ip.is_documentation() // 192.0.2.0/24, 198.51.100.0/24, 203.0.113.0/24
        || (oct[0] == 100 && (oct[1] & 0b1100_0000) == 64) // 100.64.0.0/10 (RFC 6598)
        || (oct[0] == 192 && oct[1] == 0 && oct[2] == 0) // 192.0.0.0/24
        || (oct[0] == 198 && (oct[1] & 0xfe) == 18) // 198.18.0.0/15
        || oct[0] >= 240 // 240.0.0.0/4 (保留段)
}

fn is_forbidden_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(mapped_v4) = ip.to_ipv4_mapped() {
        return is_forbidden_ipv4(mapped_v4);
    }
    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() {
        return true;
    }
    let seg = ip.segments();
    // NAT64 熟知前缀 64:ff9b::/96：按内嵌 IPv4 地址校验
    if seg[0] == 0x0064
        && seg[1] == 0xff9b
        && seg[2] == 0
        && seg[3] == 0
        && seg[4] == 0
        && seg[5] == 0
    {
        let embedded = Ipv4Addr::new(
            (seg[6] >> 8) as u8,
            seg[6] as u8,
            (seg[7] >> 8) as u8,
            seg[7] as u8,
        );
        return is_forbidden_ipv4(embedded);
    }
    // ULA (fc00::/7)、链路本地 (fe80::/10)、废弃站点本地 (fec0::/10)、文档段 (2001:db8::/32)、丢弃段 (100::/64)
    if (seg[0] & 0xfe00) == 0xfc00
        || (seg[0] & 0xffc0) == 0xfe80
        || (seg[0] & 0xffc0) == 0xfec0
        || (seg[0] == 0x2001 && seg[1] == 0x0db8)
        || (seg[0] == 0x0100 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0)
    {
        return true;
    }
    // 仅允许全球单播地址段 2000::/3，其余未分配或保留地址一律拒绝
    (seg[0] & 0xe000) != 0x2000
}

fn is_forbidden_probe_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_ipv4(v4),
        IpAddr::V6(v6) => is_forbidden_ipv6(v6),
    }
}

/// 一次性手动探测公网入口 `/health`（携带进程内随机 `X-Nexus-Probe` 头穿透 google 门禁）。
pub async fn probe_public_tunnel(target_url: Option<&str>, probe_token: &str) -> ProbeResult {
    probe_public_tunnel_inner(target_url, probe_token, false).await
}

async fn probe_public_tunnel_inner(
    target_url: Option<&str>,
    probe_token: &str,
    allow_non_public_for_test: bool,
) -> ProbeResult {
    let Some(raw) = target_url.map(str::trim).filter(|s| !s.is_empty()) else {
        return ProbeResult {
            ok: false,
            status: None,
            error: Some("当前没有可用的公网隧道地址".to_string()),
            ms: 0,
        };
    };
    let started = Instant::now();
    let fail = |msg: String| ProbeResult {
        ok: false,
        status: None,
        error: Some(msg),
        ms: started.elapsed().as_millis() as u64,
    };

    let parsed = match url::Url::parse(raw) {
        Ok(u) => u,
        Err(_) => return fail("公网隧道地址格式非法".to_string()),
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return fail("公网探测仅支持 http:// 或 https:// 地址".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return fail("公网隧道地址禁止包含内嵌用户名或密码".to_string());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return fail("公网隧道地址不能包含查询参数或片段".to_string());
    }
    let Some(port) = parsed.port_or_known_default() else {
        return fail("公网隧道地址缺少合法端口".to_string());
    };

    let (domain_for_pin, resolved_addrs): (Option<String>, Vec<SocketAddr>) = match parsed.host() {
        Some(url::Host::Ipv4(v4)) => (None, vec![SocketAddr::new(IpAddr::V4(v4), port)]),
        Some(url::Host::Ipv6(v6)) => (None, vec![SocketAddr::new(IpAddr::V6(v6), port)]),
        Some(url::Host::Domain(domain)) => {
            let lookup_res = tokio::time::timeout(
                Duration::from_secs(5),
                tokio::net::lookup_host((domain, port)),
            )
            .await;
            let iter = match lookup_res {
                Ok(Ok(it)) => it,
                Ok(Err(_)) => {
                    return fail(
                        "域名 DNS 未解析（请确认已在 DNS 添加该子域的 CNAME 记录并等待生效）"
                            .to_string(),
                    );
                }
                Err(_) => {
                    return fail("探测超时（域名 DNS 解析超时，请检查网络或代理设置）".to_string());
                }
            };
            let addrs: Vec<SocketAddr> = iter.collect();
            if addrs.is_empty() {
                return fail(
                    "域名 DNS 未解析（请确认已在 DNS 添加该子域的 CNAME 记录并等待生效）"
                        .to_string(),
                );
            }
            (Some(domain.to_string()), addrs)
        }
        None => return fail("公网隧道地址缺少合法主机名".to_string()),
    };

    if !allow_non_public_for_test
        && resolved_addrs
            .iter()
            .any(|addr| is_forbidden_probe_ip(addr.ip()))
    {
        return fail(
            "安全策略拒绝探测回环、私网、链路本地或保留 IP 地址（防 SSRF）".to_string(),
        );
    }

    let base = raw.trim_end_matches('/');
    let endpoint = format!("{base}/health");
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8));
    if allow_non_public_for_test {
        builder = builder.no_proxy();
    } else if let Some(ref domain) = domain_for_pin {
        builder = builder.resolve_to_addrs(domain, &resolved_addrs);
    }
    let client = match builder.build() {
        Ok(c) => c,
        Err(e) => return fail(e.to_string()),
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
            } else if code == 404 && !probe_token.is_empty() {
                // 兼容仅反代 /mcp 与 /.well-known/* 而未暴露 /health 的自建 Nginx / SSH 反向隧道
                let fallback_ep = format!("{base}/.well-known/oauth-protected-resource");
                if let Ok(fb_resp) = client
                    .get(&fallback_ep)
                    .header(PROBE_HEADER_NAME, probe_token)
                    .send()
                    .await
                    && fb_resp.status().as_u16() == 200
                    && fb_resp
                        .text()
                        .await
                        .ok()
                        .is_some_and(|body| {
                            body.contains("\"Nexus MCP\"") || body.contains("\"nexus-mcp\"")
                        })
                {
                    return ProbeResult {
                        ok: true,
                        status: Some(200),
                        error: None,
                        ms: started.elapsed().as_millis() as u64,
                    };
                }
                ProbeResult {
                    ok: false,
                    status: Some(code),
                    error: Some(format_probe_http_error(code)),
                    ms: started.elapsed().as_millis() as u64,
                }
            } else {
                ProbeResult {
                    ok: false,
                    status: Some(code),
                    error: Some(format_probe_http_error(code)),
                    ms,
                }
            }
        }
        Err(e) => ProbeResult {
            ok: false,
            status: None,
            error: Some(format_probe_transport_error(&e)),
            ms: started.elapsed().as_millis() as u64,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_named_ingress_hint_detects_missing_host_and_port_mismatch() {
        let yml = r#"
tunnel: demo-id
ingress:
  - hostname: mcp.example.com
    service: http://127.0.0.1:8787
  - service: http_status:404
"#;
        // 完全匹配时不提示
        assert_eq!(
            check_named_ingress_hint(yml, "https://mcp.example.com", 8787),
            None
        );
        // 域名缺失时明确提示添加转发规则
        let missing = check_named_ingress_hint(yml, "https://v2.example.com", 18797).unwrap();
        assert!(missing.contains("v2.example.com"));
        assert!(missing.contains("18797"));
        // 域名存在但端口不一致时提示端口差异
        let mismatch = check_named_ingress_hint(yml, "https://mcp.example.com", 18797).unwrap();
        assert!(mismatch.contains("8787"));
        assert!(mismatch.contains("18797"));
    }

    #[test]
    fn parse_tunnel_id_and_upsert_named_ingress_rule_preserve_existing_rules() {
        let yml = "tunnel: 11111111-2222-3333-4444-555555555555\ningress:\n  - hostname: mcp.example.com\n    service: http://127.0.0.1:8787\n  - service: http_status:404\n";
        assert_eq!(
            parse_tunnel_id(yml).as_deref(),
            Some("11111111-2222-3333-4444-555555555555")
        );

        // 插入新域名到 404 兜底规则之前，保留已有规则
        let added = upsert_named_ingress_rule(yml, "v2.example.com", 18797).unwrap();
        assert_eq!(
            check_named_ingress_hint(&added, "https://v2.example.com", 18797),
            None
        );
        assert_eq!(
            check_named_ingress_hint(&added, "https://mcp.example.com", 8787),
            None
        );
        assert!(
            added.find("v2.example.com").unwrap() < added.find("http_status:404").unwrap(),
            "新规则必须插在 404 兜底之前"
        );

        // 更新已有域名端口
        let updated = upsert_named_ingress_rule(&added, "v2.example.com", 19000).unwrap();
        assert_eq!(
            check_named_ingress_hint(&updated, "https://v2.example.com", 19000),
            None
        );
        assert_eq!(updated.matches("hostname: v2.example.com").count(), 1);

        // 非法域名 / 参数注入 / YAML 注入必须拒绝
        assert!(upsert_named_ingress_rule(yml, "localhost", 18797).is_err());
        assert!(upsert_named_ingress_rule(yml, "-flag.example.com", 18797).is_err());
        assert!(upsert_named_ingress_rule(yml, "evil.example.com\n  - service: x", 18797).is_err());
        assert_eq!(parse_tunnel_id("tunnel: --overwrite-dns\n"), None);
    }

    #[test]
    fn ingress_parser_handles_service_before_hostname_bare_dash_flow_and_crlf() {
        // 1. service 在 hostname 之前 + 裸 `-` 换行 + CRLF
        let yml = "tunnel: demo-id\r\ningress:\r\n  - service: http://127.0.0.1:8787\r\n    hostname: a.example.com\r\n  -\r\n    hostname: b.example.com\r\n    service: http://127.0.0.1:9000\r\n  - service: http_status:404\r\n";
        assert_eq!(
            check_named_ingress_hint(yml, "https://a.example.com", 8787),
            None
        );
        assert_eq!(
            check_named_ingress_hint(yml, "https://b.example.com", 9000),
            None
        );
        assert!(check_named_ingress_hint(yml, "https://a.example.com", 18797).is_some());

        // 就地更新 service 在前的条目，不重复产生第二个 service:，且保留 CRLF
        let updated_a = upsert_named_ingress_rule(yml, "a.example.com", 18797).unwrap();
        assert!(updated_a.contains("\r\n"));
        assert_eq!(
            check_named_ingress_hint(&updated_a, "https://a.example.com", 18797),
            None
        );
        assert_eq!(
            updated_a.matches("http://127.0.0.1:18797").count(),
            1
        );
        assert_eq!(updated_a.matches("http://127.0.0.1:8787").count(), 0);

        // 插入新域名应插在 http_status:404 之前，而不是误插在 a.example.com（以 - service: 开头）之前
        let added_c = upsert_named_ingress_rule(&updated_a, "c.example.com", 18797).unwrap();
        assert!(added_c.find("a.example.com").unwrap() < added_c.find("c.example.com").unwrap());
        assert!(added_c.find("c.example.com").unwrap() < added_c.find("http_status:404").unwrap());

        // 2. 行内流式 ingress: [...] 必须拒绝
        let flow_yml = "tunnel: demo-id\ningress: [{ service: http_status:404 }]\n";
        assert!(upsert_named_ingress_rule(flow_yml, "a.example.com", 18797).is_err());
    }

    #[test]
    fn forbidden_probe_ip_blocks_loopback_private_link_local_and_reserved() {
        for blocked in [
            "0.0.0.0",
            "0.1.2.3",
            "127.0.0.1",
            "127.255.255.254",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.100.100.200",
            "192.0.2.1",
            "198.18.0.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "ff02::1",
            "2001:db8::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:169.254.169.254",
            "64:ff9b::127.0.0.1",
        ] {
            let ip: IpAddr = blocked.parse().unwrap();
            assert!(is_forbidden_probe_ip(ip), "应拒绝非公网 IP: {blocked}");
        }

        for allowed in [
            "1.1.1.1",
            "8.8.8.8",
            "172.32.0.1",
            "100.128.0.1",
            "192.169.0.1",
            "2606:4700:4700::1111",
        ] {
            let ip: IpAddr = allowed.parse().unwrap();
            assert!(!is_forbidden_probe_ip(ip), "应放行公网 IP: {allowed}");
        }
    }

    #[tokio::test]
    async fn probe_public_tunnel_rejects_loopback_private_and_userinfo_without_connecting() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let hit = Arc::new(AtomicBool::new(false));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hit_flag = Arc::clone(&hit);
        let server_task = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                hit_flag.store(true, Ordering::SeqCst);
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                    .await;
            }
        });

        let loopback_url = format!("http://127.0.0.1:{port}");
        let res = probe_public_tunnel(Some(&loopback_url), "secret_probe_tok").await;
        assert!(!res.ok);
        assert_eq!(res.status, None);
        assert!(
            res.error.as_deref().is_some_and(|e| e.contains("SSRF")),
            "回环地址探测应被 SSRF 策略拦截: {res:?}"
        );
        assert!(
            !hit.load(Ordering::SeqCst),
            "被拦截的回环地址绝不能实际建立 TCP 连接"
        );
        server_task.abort();

        for bad_url in [
            "http://localhost:8787",
            "http://[::1]:8787",
            "http://10.0.0.1:8787",
            "http://172.16.0.5:8787",
            "http://192.168.1.10:8787",
            "http://169.254.169.254",
            "http://0.0.0.0:8787",
            "http://[fc00::1]:8787",
            "http://[fe80::1]:8787",
            "http://[::ffff:127.0.0.1]:8787",
            "https://user:pass@1.1.1.1",
            "ftp://1.1.1.1",
            "https://1.1.1.1?foo=bar",
        ] {
            let r = probe_public_tunnel(Some(bad_url), "secret_probe_tok").await;
            assert!(!r.ok && r.status.is_none(), "应拦截非法探测地址 {bad_url}: {r:?}");
        }
    }

    #[tokio::test]
    async fn probe_does_not_follow_redirects_or_leak_probe_header() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        // 目标服务器 B（重定向目的地）：绝不能收到任何请求
        let target_hit = Arc::new(AtomicBool::new(false));
        let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = target_listener.local_addr().unwrap().port();
        let target_flag = Arc::clone(&target_hit);
        let target_task = tokio::spawn(async move {
            if let Ok((mut sock, _)) = target_listener.accept().await {
                target_flag.store(true, Ordering::SeqCst);
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                    .await;
            }
        });

        // 源服务器 A：返回 302 重定向至服务器 B
        let src_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let src_port = src_listener.local_addr().unwrap().port();
        let src_task = tokio::spawn(async move {
            if let Ok((mut sock, _)) = src_listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{target_port}/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let src_url = format!("http://127.0.0.1:{src_port}");
        let res = probe_public_tunnel_inner(Some(&src_url), "probe_secret_9876", true).await;
        assert!(!res.ok);
        assert_eq!(res.status, Some(302));
        assert!(
            !target_hit.load(Ordering::SeqCst),
            "禁用重定向后不得跟随 302 或向跳转目标泄露 X-Nexus-Probe 头"
        );

        let _ = src_task.await;
        target_task.abort();
    }
}
