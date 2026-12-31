//! 主控（Hub）与客户端节点（Node）共享的控制面 / 数据面协议帧与一次性配对码编解码。

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::PathGrant;

/// 一次性配对码前缀（兼容旧版）：`nxp1_<base64url_nopad({"u": hub_url, "c": secret})>`
pub const PAIR_CODE_PREFIX: &str = "nxp1_";

/// 新版人类可读 8 位短配对码字符集（32 字符，剔除易混淆的 0/O/1/I）
pub const SHORT_PAIR_CODE_ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";

/// 规范化 8 位短配对码：忽略大小写、空白与横杠 `-`，非法字符或长度不符返回 None。
pub fn normalize_short_pair_code(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(8);
    for ch in raw.trim().chars() {
        if ch == '-' || ch.is_ascii_whitespace() {
            continue;
        }
        let up = ch.to_ascii_uppercase();
        if !up.is_ascii() || !SHORT_PAIR_CODE_ALPHABET.contains(&(up as u8)) {
            return None;
        }
        out.push(up);
    }
    if out.len() == 8 { Some(out) } else { None }
}

/// 格式化为人类可读 `XXXX-XXXX` 形式。
pub fn format_short_pair_code(raw: &str) -> Option<String> {
    let norm = normalize_short_pair_code(raw)?;
    Some(format!("{}-{}", &norm[..4], &norm[4..]))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PairTokenPayload {
    /// 主控公网或局域网 HTTP(S) 基地址（不含末尾斜杠，如 `https://mcp.example.com` 或 `http://192.168.1.10:8787`）
    pub u: String,
    /// 256-bit 一次性随机密钥
    pub c: String,
}

pub fn encode_pair_code(hub_url: &str, secret: &str) -> String {
    let payload = PairTokenPayload {
        u: hub_url.trim().trim_end_matches('/').to_string(),
        c: secret.trim().to_string(),
    };
    let json_bytes = serde_json::to_vec(&payload).expect("PairTokenPayload 序列化不应失败");
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json_bytes);
    format!("{PAIR_CODE_PREFIX}{b64}")
}

pub fn decode_pair_code(code: &str) -> Result<PairTokenPayload, String> {
    let trimmed = code.trim();
    let Some(raw_b64) = trimmed.strip_prefix(PAIR_CODE_PREFIX) else {
        return Err("配对码格式无效：必须以 nxp1_ 开头".to_string());
    };
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(raw_b64)
        .map_err(|_| "配对码 Base64URL 解码失败".to_string())?;
    let payload: PairTokenPayload =
        serde_json::from_slice(&bytes).map_err(|_| "配对码载荷 JSON 解析失败".to_string())?;
    if payload.u.trim().is_empty() || payload.c.trim().is_empty() {
        return Err("配对码缺少主控地址或密钥".to_string());
    }
    Ok(payload)
}

/// 将 HTTP(S) 主控基地址转换为对应的 WS(S) `/node/ws` 地址。
pub fn hub_http_to_ws_url(hub_base_url: &str) -> Result<String, String> {
    let trimmed = hub_base_url
        .trim()
        .trim_end_matches('/')
        .trim_end_matches("/mcp")
        .trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("https://") {
        Ok(format!("wss://{rest}/node/ws"))
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        Ok(format!("ws://{rest}/node/ws"))
    } else if trimmed.starts_with("wss://") || trimmed.starts_with("ws://") {
        if trimmed.ends_with("/node/ws") {
            Ok(trimmed.to_string())
        } else {
            Ok(format!("{trimmed}/node/ws"))
        }
    } else {
        Err(format!("不支持的主控地址协议（需 http:// 或 https://）: {hub_base_url}"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairRedeemRequest {
    pub secret: String,
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub version: String,
    pub shell: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairRedeemResponse {
    pub ok: bool,
    pub node_id: String,
    pub label: String,
    pub node_token: String,
    pub hub_url: String,
    pub ws_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnockStartRequest {
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub version: String,
    pub shell: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnockStartResponse {
    pub ok: bool,
    pub knock_id: String,
    pub poll_secret: String,
    pub expires_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnockPollRequest {
    pub knock_id: String,
    pub poll_secret: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnockPollResponse {
    /// `"pending" | "approved" | "rejected" | "expired"`
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamDirection {
    /// 节点读取本地文件并以 `POST /node/stream/:ticket` 流式上行到主控
    Upload,
    /// 节点以 `GET /node/stream/:ticket` 从主控拉取字节流并原子落盘到本地文件
    Download,
}

/// 校验后移动（`file_transfer(delete_source: true)`）冻结的源文件身份指纹，用于防 TOCTOU 并发改写或替换。
/// 注意：使用 `i64 + u32` 拆分秒与纳秒，避免 `serde_json` 内部标签枚举 `#[serde(tag = "type")]` 不支持 `i128` 反序列化。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceFileFingerprint {
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime_sec: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime_nanos: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_dev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_ino: Option<u64>,
}

/// 主控 → 子节点 WebSocket 控制帧（纯 UTF-8 JSON，零大体积二进制帧）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HubToNodeFrame {
    HelloAck {
        node_id: String,
        label: String,
        restricted: bool,
        grants: Vec<PathGrant>,
    },
    Exec {
        req_id: u64,
        payload: Value,
    },
    Cancel {
        req_id: u64,
    },
    FsBrowse {
        req_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default)]
        bypass_grants: bool,
    },
    StreamOpen {
        ticket: String,
        direction: StreamDirection,
        root: String,
        path: String,
        #[serde(default)]
        overwrite: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_bytes: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        strict_move_fingerprint: Option<SourceFileFingerprint>,
    },
    GrantsSync {
        restricted: bool,
        grants: Vec<PathGrant>,
    },
    Ping {
        ts: u64,
    },
}

/// 子节点 → 主控 WebSocket 控制帧。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NodeToHubFrame {
    Hello {
        node_id: String,
        hostname: String,
        os: String,
        arch: String,
        version: String,
        shell: String,
        active_jobs: usize,
    },
    ExecRes {
        req_id: u64,
        response: Value,
    },
    FsBrowseRes {
        req_id: u64,
        response: Value,
    },
    StreamReady {
        ticket: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bytes: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    StreamDone {
        ticket: String,
        ok: bool,
        bytes: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sha256: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        created: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Pong {
        ts: u64,
        active_jobs: usize,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_code_roundtrip_and_ws_url_conversion() {
        let code = encode_pair_code("https://mcp.example.com/", "sec_12345");
        assert!(code.starts_with("nxp1_"));
        let decoded = decode_pair_code(&code).unwrap();
        assert_eq!(decoded.u, "https://mcp.example.com");
        assert_eq!(decoded.c, "sec_12345");
        assert_eq!(
            hub_http_to_ws_url(&decoded.u).unwrap(),
            "wss://mcp.example.com/node/ws"
        );
        assert_eq!(
            hub_http_to_ws_url("http://192.168.1.8:8787").unwrap(),
            "ws://192.168.1.8:8787/node/ws"
        );
    }
}
