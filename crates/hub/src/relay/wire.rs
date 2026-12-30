//! 纯中继反向 HTTP-over-WSS 多路复用线协议与路径/请求头安全过滤。
//!
//! 帧格式：
//! - Text 帧：JSON 控制信令（`RelayControlFrame`）
//! - Binary 帧：`[kind: u8][stream_id: u64 big-endian][payload...]`
//!   - `CHUNK_REQ (0x01)`：中继 → 桌面端本地引擎（HTTP 请求体分片）
//!   - `CHUNK_RES (0x02)`：桌面端本地引擎 → 中继（HTTP 响应体分片）

use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};

use crate::ingress::{is_icon_path, is_media_link_path};

pub const RELAY_PROTOCOL_VERSION: u32 = 1;
pub const CHUNK_REQ: u8 = 0x01;
pub const CHUNK_RES: u8 = 0x02;

pub const MAX_CONCURRENT_STREAMS_PER_TUNNEL: usize = 64;
pub const MAX_CHUNK_BYTES: usize = 64 * 1024;
pub const MAX_BINARY_FRAME_BYTES: usize = 256 * 1024 + 9;
pub const MAX_RELAY_REQ_BODY_BYTES: usize = 25 * 1024 * 1024;
pub const RELAY_STREAM_CHANNEL_CAP: usize = 64;
pub const RELAY_WS_TX_CAP: usize = 256;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RelayControlFrame {
    Hello {
        #[serde(rename = "protocolVersion")]
        protocol_version: u32,
        role: String,
        username: String,
        slug: String,
        #[serde(rename = "spaceUrl")]
        space_url: String,
        #[serde(rename = "mcpUrl")]
        mcp_url: String,
        #[serde(rename = "ingressMode")]
        ingress_mode: String,
        #[serde(rename = "serverVersion", default, skip_serializing_if = "Option::is_none")]
        server_version: Option<String>,
        #[serde(rename = "minClientVersion", default, skip_serializing_if = "Option::is_none")]
        min_client_version: Option<String>,
    },
    ReqHead {
        #[serde(rename = "streamId")]
        stream_id: u64,
        method: String,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
        headers: Vec<(String, String)>,
        #[serde(rename = "clientIp", default, skip_serializing_if = "Option::is_none")]
        client_ip: Option<String>,
        #[serde(rename = "isPublic", default)]
        is_public: bool,
        #[serde(rename = "hasBody")]
        has_body: bool,
    },
    ReqEnd {
        #[serde(rename = "streamId")]
        stream_id: u64,
    },
    ResHead {
        #[serde(rename = "streamId")]
        stream_id: u64,
        status: u16,
        headers: Vec<(String, String)>,
        #[serde(rename = "hasBody")]
        has_body: bool,
    },
    ResEnd {
        #[serde(rename = "streamId")]
        stream_id: u64,
    },
    StreamCancel {
        #[serde(rename = "streamId")]
        stream_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    IngressSync {
        #[serde(rename = "ingressMode")]
        ingress_mode: String,
        #[serde(rename = "probeToken", default, skip_serializing_if = "Option::is_none")]
        probe_token: Option<String>,
    },
    Ping {
        ts: u64,
    },
    Pong {
        ts: u64,
    },
}

pub fn encode_chunk_frame(kind: u8, stream_id: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + payload.len());
    out.push(kind);
    out.extend_from_slice(&stream_id.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

pub fn decode_chunk_frame(bytes: &[u8]) -> Option<(u8, u64, &[u8])> {
    if bytes.len() < 9 || bytes.len() > MAX_BINARY_FRAME_BYTES {
        return None;
    }
    let kind = bytes[0];
    if kind != CHUNK_REQ && kind != CHUNK_RES {
        return None;
    }
    let mut id_bytes = [0u8; 8];
    id_bytes.copy_from_slice(&bytes[1..9]);
    let stream_id = u64::from_be_bytes(id_bytes);
    Some((kind, stream_id, &bytes[9..]))
}

/// 严格白名单：中继仅允许转发公网 AI / OAuth / 临时媒体与品牌图标路径，
/// 彻底封堵 `/api/*`、`/node/*`、`/health`、`/relay/*` 等内部接口，绝不进入反向隧道。
pub fn is_relay_forwardable_path(inner_path: &str) -> bool {
    inner_path == "/mcp"
        || inner_path == "/oauth/register"
        || inner_path == "/oauth/authorize"
        || inner_path == "/oauth/token"
        || inner_path == "/oauth/revoke"
        || inner_path == "/.well-known/oauth-protected-resource"
        || inner_path.starts_with("/.well-known/oauth-protected-resource/")
        || inner_path == "/.well-known/oauth-authorization-server"
        || inner_path.starts_with("/.well-known/oauth-authorization-server/")
        || inner_path == "/.well-known/openid-configuration"
        || inner_path.starts_with("/.well-known/openid-configuration/")
        || is_media_link_path(inner_path)
        || is_icon_path(inner_path)
}

fn is_hop_by_hop_header(lower_name: &str) -> bool {
    matches!(
        lower_name,
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

/// 清洗透传给桌面端本地引擎的请求头：剔除 hop-by-hop 与伪造内部管理头，保留鉴权/OAuth/Cookie/Origin/MCP 会话头。
pub fn sanitize_forwarded_req_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    let mut out = Vec::with_capacity(headers.len());
    for (name, value) in headers {
        let lower = name.as_str().to_ascii_lowercase();
        if is_hop_by_hop_header(&lower)
            || lower == "host"
            || lower == "content-length"
            || lower == "x-nexus-panel-token"
            || lower.starts_with("x-nexus-relay-")
            || lower == "x-forwarded-for"
            || lower == "x-real-ip"
            || lower == "cf-connecting-ip"
            || lower == "forwarded"
        {
            continue;
        }
        if let Ok(v) = value.to_str() {
            out.push((lower, v.to_string()));
        }
    }
    out
}

/// 清洗桌面端本地引擎返回给公网客户端的响应头（保留 `Set-Cookie`、`Location`、`WWW-Authenticate`、`Mcp-Session-Id` 等）。
pub fn sanitize_forwarded_res_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    let mut out = Vec::with_capacity(headers.len());
    for (name, value) in headers {
        let lower = name.as_str().to_ascii_lowercase();
        if is_hop_by_hop_header(&lower) || lower == "content-length" {
            continue;
        }
        if let Ok(v) = value.to_str() {
            out.push((lower, v.to_string()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_frame_roundtrip_and_whitelist_guards() {
        let raw = encode_chunk_frame(CHUNK_RES, 42, b"hello-stream");
        let (kind, sid, payload) = decode_chunk_frame(&raw).expect("decode valid chunk");
        assert_eq!(kind, CHUNK_RES);
        assert_eq!(sid, 42);
        assert_eq!(payload, b"hello-stream");
        assert!(decode_chunk_frame(&[CHUNK_REQ, 0, 1]).is_none());
        assert!(decode_chunk_frame(&[0x99, 0, 0, 0, 0, 0, 0, 0, 1]).is_none());

        assert!(is_relay_forwardable_path("/mcp"));
        assert!(is_relay_forwardable_path("/oauth/authorize"));
        assert!(is_relay_forwardable_path("/.well-known/oauth-protected-resource"));
        assert!(is_relay_forwardable_path("/media/nxm_abc123"));
        assert!(is_relay_forwardable_path("/favicon.svg"));

        assert!(!is_relay_forwardable_path("/api/status"));
        assert!(!is_relay_forwardable_path("/api/auth/login"));
        assert!(!is_relay_forwardable_path("/node/ws"));
        assert!(!is_relay_forwardable_path("/relay/ws"));
        assert!(!is_relay_forwardable_path("/health"));
        assert!(!is_relay_forwardable_path("/"));
    }
}
