use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs, UdpSocket};

fn is_usable_lan_ipv4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    if v4.is_loopback()
        || v4.is_unspecified()
        || v4.is_link_local()
        || v4.is_multicast()
        || v4.is_broadcast()
    {
        return false;
    }
    // 排除 Clash / Mihomo / Sing-box TUN 虚拟网卡 fake-ip 基准网段 (198.18.0.0/15)
    if o[0] == 198 && (o[1] == 18 || o[1] == 19) {
        return false;
    }
    // 排除 CGNAT / Tailscale 虚拟地址 (100.64.0.0/10)，避免局域网免码接入误拿组网虚拟 IP
    if o[0] == 100 && (64..=127).contains(&o[1]) {
        return false;
    }
    true
}

fn lan_ipv4_rank(v4: Ipv4Addr, is_route_hit: bool) -> u8 {
    let o = v4.octets();
    let is_dot_one = o[3] == 1;
    if o[0] == 192 && o[1] == 168 {
        return match (is_route_hit, is_dot_one) {
            (true, false) => 0,
            (false, false) => 1,
            _ => 2,
        };
    }
    if o[0] == 10 {
        return match (is_route_hit, is_dot_one) {
            (true, false) => 3,
            (false, false) => 4,
            _ => 5,
        };
    }
    if o[0] == 172 && (16..=31).contains(&o[1]) {
        // WSL / Hyper-V / Docker 虚拟交换机宿主机侧通常固定为 172.16-31.x.1，排到最后兜底
        return if is_dot_one { 8 } else { 6 };
    }
    7
}

/// 探测本机可用物理局域网 IPv4 地址列表（自动过滤 TUN 代理虚拟网卡与 WSL/Hyper-V 宿主网桥）。
pub fn detect_lan_ipv4_urls(port: u16) -> Vec<String> {
    let mut candidates: Vec<(Ipv4Addr, bool)> = Vec::new();
    let mut push_candidate = |v4: Ipv4Addr, route_hit: bool| {
        if !is_usable_lan_ipv4(v4) {
            return;
        }
        if let Some(existing) = candidates.iter_mut().find(|(ip, _)| *ip == v4) {
            existing.1 |= route_hit;
        } else {
            candidates.push((v4, route_hit));
        }
    };

    // 1) 利用 UDP connect 查内核路由表（零真实发包），同时探测默认路由与常见局域网网段以绕过 TUN 全局接管
    for probe in [
        "192.0.2.1:80",
        "192.168.1.1:80",
        "192.168.0.1:80",
        "192.168.31.1:80",
        "192.168.50.1:80",
        "10.0.0.1:80",
    ] {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
            && sock.connect(probe).is_ok()
            && let Ok(local_addr) = sock.local_addr()
            && let IpAddr::V4(v4) = local_addr.ip()
        {
            push_candidate(v4, probe == "192.0.2.1:80");
        }
    }

    // 2) 通过本机主机名枚举所有活跃网卡 IPv4（兜底非上述常见子网的物理网卡，如 192.168.123.x / 172.20.x.x）
    if let Ok(host) = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")) {
        let trimmed = host.trim();
        if !trimmed.is_empty()
            && let Ok(addrs) = (trimmed, port).to_socket_addrs()
        {
            for addr in addrs {
                if let IpAddr::V4(v4) = addr.ip() {
                    push_candidate(v4, false);
                }
            }
        }
    }

    candidates.sort_by_key(|(ip, route_hit)| lan_ipv4_rank(*ip, *route_hit));
    candidates
        .into_iter()
        .map(|(v4, _)| format!("http://{v4}:{port}"))
        .collect()
}
