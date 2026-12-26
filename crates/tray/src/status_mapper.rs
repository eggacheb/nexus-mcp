//! 将面板 /api/status JSON 映射为托盘三色状态灯、待授权摘要与菜单状态。

use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LightColor {
    Green,
    Yellow,
    Red,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedStatus {
    pub color: LightColor,
    pub tooltip: String,
    pub tunnel_configured: bool,
    pub tunnel_running: bool,
    pub server_instance_key: String,
    pub pending_approvals_count: usize,
    pub pending_approval_latest_seq: u64,
    pub pending_approval_summary: Option<String>,
    pub pending_approval_rule: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PanelStatusJson {
    service: ServiceJson,
    executor: ComponentJson,
    tunnel: TunnelJson,
    #[serde(default)]
    pid: u32,
    #[serde(default, rename = "startedAt")]
    started_at: String,
    #[serde(default, rename = "pendingApprovalsCount")]
    pending_approvals_count: usize,
    #[serde(default, rename = "pendingApprovalLatestSeq")]
    pending_approval_latest_seq: u64,
    #[serde(default, rename = "pendingApprovalSummary")]
    pending_approval_summary: Option<String>,
    #[serde(default, rename = "pendingApprovalRule")]
    pending_approval_rule: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ServiceJson {
    state: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    port: u16,
}

#[derive(Debug, Deserialize)]
struct ComponentJson {
    state: String,
    #[serde(default)]
    label: String,
}

#[derive(Debug, Deserialize)]
struct TunnelProcessJson {
    #[serde(default)]
    running: bool,
    #[serde(default, rename = "autoRestarting")]
    auto_restarting: bool,
}

#[derive(Debug, Deserialize)]
struct TunnelJson {
    #[serde(default)]
    mode: String,
    state: String,
    #[serde(default)]
    label: String,
    process: Option<TunnelProcessJson>,
}

/// 根据 /api/status 响应体计算三色状态灯与提示文案：
/// - 绿：服务运行中 + 执行器就绪 + 隧道已连接（up）且无待授权阻塞
/// - 黄：存在待授权命令、启动中、隧道连接中（connecting）、未配置（unconfigured）或不可用（unavailable）
/// - 红：服务已停止 / 执行器异常（down）/ 隧道离线（down）
pub fn map_status_json(raw: &str, fallback_port: u16) -> MappedStatus {
    let Ok(parsed) = serde_json::from_str::<PanelStatusJson>(raw) else {
        return unreachable_status(fallback_port);
    };

    let service_ok = parsed.service.state == "running";
    let executor_ok = parsed.executor.state == "up";
    let process_explicitly_stopped = parsed.tunnel.mode != "none"
        && parsed
            .tunnel
            .process
            .as_ref()
            .is_some_and(|p| !p.running && !p.auto_restarting)
        && matches!(parsed.tunnel.state.as_str(), "up" | "connecting");
    let effective_tunnel_state = if process_explicitly_stopped {
        "down"
    } else {
        parsed.tunnel.state.as_str()
    };
    let is_external = parsed.tunnel.mode == "external";
    let tunnel_configured = !is_external && effective_tunnel_state != "unconfigured";
    let tunnel_running = if is_external {
        false
    } else {
        parsed
            .tunnel
            .process
            .as_ref()
            .map(|p| p.running || p.auto_restarting)
            .unwrap_or_else(|| {
                effective_tunnel_state == "up" || effective_tunnel_state == "connecting"
            })
    };

    let color = if !service_ok
        || parsed.executor.state == "down"
        || effective_tunnel_state == "down"
    {
        LightColor::Red
    } else if parsed.pending_approvals_count > 0 {
        LightColor::Yellow
    } else if executor_ok && effective_tunnel_state == "up" {
        LightColor::Green
    } else {
        LightColor::Yellow
    };

    let port = if parsed.service.port > 0 {
        parsed.service.port
    } else {
        fallback_port
    };
    let svc_label = if parsed.service.label.is_empty() {
        parsed.service.state.as_str()
    } else {
        parsed.service.label.as_str()
    };
    let tun_label = if process_explicitly_stopped {
        "离线"
    } else if parsed.tunnel.label.is_empty() {
        effective_tunnel_state
    } else {
        parsed.tunnel.label.as_str()
    };
    let exec_part = if parsed.executor.state == "up" {
        String::new()
    } else if !parsed.executor.label.is_empty() {
        format!(" · 执行器:{}", parsed.executor.label)
    } else {
        format!(" · 执行器:{}", parsed.executor.state)
    };
    let approval_part = if parsed.pending_approvals_count > 0 {
        format!(" · 待授权:{}", parsed.pending_approvals_count)
    } else {
        String::new()
    };

    MappedStatus {
        color,
        tooltip: format!(
            "nexus-mcp :{port} · 服务:{svc_label} · 隧道:{tun_label}{exec_part}{approval_part}"
        ),
        tunnel_configured,
        tunnel_running,
        server_instance_key: if parsed.pid > 0 || !parsed.started_at.is_empty() {
            format!("{}:{}", parsed.pid, parsed.started_at)
        } else {
            String::new()
        },
        pending_approvals_count: parsed.pending_approvals_count,
        pending_approval_latest_seq: parsed.pending_approval_latest_seq,
        pending_approval_summary: parsed.pending_approval_summary,
        pending_approval_rule: parsed.pending_approval_rule,
    }
}

pub fn unreachable_status(port: u16) -> MappedStatus {
    MappedStatus {
        color: LightColor::Red,
        tooltip: format!("nexus-mcp :{port} · 面板未响应"),
        tunnel_configured: false,
        tunnel_running: false,
        server_instance_key: String::new(),
        pending_approvals_count: 0,
        pending_approval_latest_seq: 0,
        pending_approval_summary: None,
        pending_approval_rule: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_healthy_maps_to_green() {
        let json = r#"{
            "service": { "state": "running", "label": "运行中", "port": 8787 },
            "executor": { "state": "up", "label": "正常" },
            "tunnel": { "state": "up", "label": "已连接", "process": { "running": true } }
        }"#;
        let mapped = map_status_json(json, 8787);
        assert_eq!(mapped.color, LightColor::Green);
        assert!(mapped.tunnel_configured);
        assert!(mapped.tunnel_running);
        assert_eq!(mapped.pending_approvals_count, 0);
        assert!(mapped.tooltip.contains("8787"));
        assert!(mapped.tooltip.contains("已连接"));
    }

    #[test]
    fn pending_approvals_turns_green_to_yellow_and_appends_tooltip() {
        let json = r#"{
            "service": { "state": "running", "label": "运行中", "port": 8787 },
            "executor": { "state": "up", "label": "正常" },
            "tunnel": { "state": "up", "label": "已连接", "process": { "running": true } },
            "pendingApprovalsCount": 2,
            "pendingApprovalLatestSeq": 9,
            "pendingApprovalSummary": "rm -rf ./tmp",
            "pendingApprovalRule": "builtin:rm_rf"
        }"#;
        let mapped = map_status_json(json, 8787);
        assert_eq!(mapped.color, LightColor::Yellow);
        assert_eq!(mapped.pending_approvals_count, 2);
        assert_eq!(mapped.pending_approval_latest_seq, 9);
        assert_eq!(mapped.pending_approval_summary.as_deref(), Some("rm -rf ./tmp"));
        assert_eq!(mapped.pending_approval_rule.as_deref(), Some("builtin:rm_rf"));
        assert!(mapped.tooltip.contains("待授权:2"));
    }

    #[test]
    fn connecting_or_unconfigured_tunnel_maps_to_yellow() {
        let connecting = r#"{
            "service": { "state": "running", "label": "运行中", "port": 8787 },
            "executor": { "state": "up", "label": "正常" },
            "tunnel": { "state": "connecting", "label": "运行中", "process": { "running": true } }
        }"#;
        let m1 = map_status_json(connecting, 8787);
        assert_eq!(m1.color, LightColor::Yellow);
        assert!(m1.tunnel_configured);
        assert!(m1.tunnel_running);

        let unconfigured = r#"{
            "service": { "state": "running", "label": "运行中", "port": 8787 },
            "executor": { "state": "up", "label": "正常" },
            "tunnel": { "state": "unconfigured", "label": "未配置" }
        }"#;
        let m2 = map_status_json(unconfigured, 8787);
        assert_eq!(m2.color, LightColor::Yellow);
        assert!(!m2.tunnel_configured);
        assert!(!m2.tunnel_running);
    }

    #[test]
    fn stopped_service_or_down_tunnel_maps_to_red() {
        let down_tunnel = r#"{
            "service": { "state": "running", "label": "运行中", "port": 8787 },
            "executor": { "state": "up", "label": "正常" },
            "tunnel": { "state": "down", "label": "离线", "process": { "running": false } }
        }"#;
        let m1 = map_status_json(down_tunnel, 8787);
        assert_eq!(m1.color, LightColor::Red);
        assert!(m1.tunnel_configured);
        assert!(!m1.tunnel_running);

        let stopped_svc = r#"{
            "service": { "state": "stopped", "label": "已停止", "port": 8787 },
            "executor": { "state": "up", "label": "正常" },
            "tunnel": { "state": "up", "label": "已连接", "process": { "running": true } }
        }"#;
        let m2 = map_status_json(stopped_svc, 8787);
        assert_eq!(m2.color, LightColor::Red);
    }

    #[test]
    fn invalid_json_maps_to_red_unreachable() {
        let mapped = map_status_json("not-json", 8787);
        assert_eq!(mapped.color, LightColor::Red);
        assert!(mapped.tooltip.contains("未响应"));
    }

    #[test]
    fn stopped_process_never_maps_to_green_while_auto_restarting_stays_yellow_and_stoppable() {
        let split_up_but_stopped = r#"{
            "service": { "state": "running", "label": "运行中", "port": 8787 },
            "executor": { "state": "up", "label": "正常" },
            "tunnel": {
                "mode": "named",
                "state": "up",
                "label": "在线",
                "process": { "running": false, "autoRestarting": false }
            }
        }"#;
        let m1 = map_status_json(split_up_but_stopped, 8787);
        assert_eq!(m1.color, LightColor::Red);
        assert!(!m1.tunnel_running);
        assert!(m1.tooltip.contains("隧道:离线"));

        let backoff_restarting = r#"{
            "service": { "state": "running", "label": "运行中", "port": 8787 },
            "executor": { "state": "up", "label": "正常" },
            "tunnel": {
                "mode": "named",
                "state": "connecting",
                "label": "重启中",
                "process": { "running": false, "autoRestarting": true }
            }
        }"#;
        let m2 = map_status_json(backoff_restarting, 8787);
        assert_eq!(m2.color, LightColor::Yellow);
        assert!(m2.tunnel_running);
        assert!(m2.tooltip.contains("隧道:重启中"));
    }

    #[test]
    fn external_tunnel_maps_to_green_without_tray_toggle() {
        let external_up = r#"{
            "service": { "state": "running", "label": "运行中", "port": 8787 },
            "executor": { "state": "up", "label": "正常" },
            "tunnel": { "mode": "external", "state": "up", "label": "外部中转" }
        }"#;
        let mapped = map_status_json(external_up, 8787);
        assert_eq!(mapped.color, LightColor::Green);
        assert!(!mapped.tunnel_configured);
        assert!(!mapped.tunnel_running);
        assert!(mapped.tooltip.contains("隧道:外部中转"));
    }
}
