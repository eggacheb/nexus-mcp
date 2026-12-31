//! 纯中继反向 HTTP-over-WSS 多路复用线协议与路径/请求头安全过滤。
//!
//! 帧格式：
//! - Text 帧：JSON 控制信令（`RelayControlFrame`）
//! - Binary 帧：`[kind: u8][stream_id: u64 big-endian][payload...]`
//!   - `CHUNK_REQ (0x01)`：中继 → 桌面端本地引擎（HTTP 请求体分片）
//!   - `CHUNK_RES (0x02)`：桌面端本地引擎 → 中继（HTTP 响应体分片）

use std::collections::HashSet;

use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};

use crate::ingress::is_icon_path;

pub const RELAY_PROTOCOL_VERSION: u32 = 1;
pub const CHUNK_REQ: u8 = 0x01;
pub const CHUNK_RES: u8 = 0x02;

pub const MAX_CONCURRENT_STREAMS_PER_TUNNEL: usize = 64;
pub const MAX_CHUNK_BYTES: usize = 64 * 1024;
pub const MAX_BINARY_FRAME_BYTES: usize = 256 * 1024 + 9;
pub const MAX_RELAY_REQ_BODY_BYTES: usize = 25 * 1024 * 1024;
pub const RELAY_STREAM_CHANNEL_CAP: usize = 16;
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

/// 严格白名单：中继仅允许转发公网 AI / OAuth / 临时媒体链与品牌图标路径，
/// 彻底封堵 WHATWG URL 归一化穿透、编码点段、`/api/*`、`/node/*`、`/health`、`/relay/*` 等内部接口。
pub fn is_relay_forwardable_path(inner_path: &str) -> bool {
    if !inner_path.starts_with('/')
        || inner_path.contains("..")
        || inner_path.contains("/./")
        || inner_path.ends_with("/.")
        || inner_path.contains("//")
        || inner_path.contains('\\')
        || inner_path.contains('?')
        || inner_path.contains('#')
        || inner_path.contains('%')
        || inner_path
            .bytes()
            .any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace())
    {
        return false;
    }

    if matches!(
        inner_path,
        "/mcp"
            | "/oauth/register"
            | "/oauth/authorize"
            | "/oauth/token"
            | "/oauth/revoke"
            | "/.well-known/oauth-protected-resource"
            | "/.well-known/oauth-protected-resource/mcp"
            | "/.well-known/oauth-authorization-server"
            | "/.well-known/openid-configuration"
    ) || is_icon_path(inner_path)
    {
        return true;
    }

    if let Some(tok) = inner_path.strip_prefix("/media/") {
        return !tok.is_empty()
            && tok.len() <= 128
            && tok
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    }

    false
}

pub fn is_hop_by_hop_header(lower_name: &str) -> bool {
    matches!(
        lower_name,
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

pub fn collect_connection_hop_headers<'a, I>(headers: I) -> HashSet<String>
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let mut out = HashSet::new();
    for (name, val) in headers {
        if name.eq_ignore_ascii_case("connection") {
            for token in val.split(',') {
                let clean = token.trim().to_ascii_lowercase();
                if !clean.is_empty() {
                    out.insert(clean);
                }
            }
        }
    }
    out
}

pub fn should_strip_forwarded_req_header(lower_name: &str, dynamic_hop: &HashSet<String>) -> bool {
    is_hop_by_hop_header(lower_name)
        || dynamic_hop.contains(lower_name)
        || lower_name == "host"
        || lower_name == "content-length"
        || lower_name == "forwarded"
        || lower_name == "x-original-forwarded-for"
        || lower_name == "x-real-ip"
        || lower_name == "true-client-ip"
        || lower_name == "x-client-ip"
        || lower_name == "fly-client-ip"
        || lower_name == "fastly-client-ip"
        || lower_name == "x-nexus-panel-token"
        || lower_name == "x-nexus-probe"
        || lower_name.starts_with("x-nexus-relay-")
        || lower_name.starts_with("cf-")
        || lower_name.starts_with("x-forwarded-")
        || lower_name.starts_with("tailscale-")
}

/// 清洗透传给桌面端本地主控的请求头：剔除静态/动态 hop-by-hop、所有代理转发头与内部敏感头，保留鉴权/OAuth/Cookie/Origin/MCP 会话头。
pub fn sanitize_forwarded_req_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    let dynamic_hop = collect_connection_hop_headers(
        headers
            .iter()
            .filter_map(|(k, v)| v.to_str().ok().map(|s| (k.as_str(), s))),
    );
    let mut out = Vec::with_capacity(headers.len());
    for (name, value) in headers {
        let lower = name.as_str().to_ascii_lowercase();
        if should_strip_forwarded_req_header(&lower, &dynamic_hop) {
            continue;
        }
        if let Ok(v) = value.to_str() {
            out.push((lower, v.to_string()));
        }
    }
    out
}

/// 清洗桌面端本地主控返回给公网客户端的响应头（剥离 hop-by-hop、CORS 与 Service-Worker 扩权头）。
pub fn sanitize_forwarded_res_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    let dynamic_hop = collect_connection_hop_headers(
        headers
            .iter()
            .filter_map(|(k, v)| v.to_str().ok().map(|s| (k.as_str(), s))),
    );
    let mut out = Vec::with_capacity(headers.len());
    for (name, value) in headers {
        let lower = name.as_str().to_ascii_lowercase();
        if is_hop_by_hop_header(&lower)
            || dynamic_hop.contains(&lower)
            || lower == "content-length"
            || lower == "service-worker-allowed"
            || lower.starts_with("access-control-")
        {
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
    use axum::http::{HeaderName, HeaderValue};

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
        assert!(is_relay_forwardable_path("/.well-known/oauth-protected-resource/mcp"));
        assert!(is_relay_forwardable_path("/.well-known/oauth-authorization-server"));
        assert!(is_relay_forwardable_path("/.well-known/openid-configuration"));
        assert!(is_relay_forwardable_path("/media/nxm_abc123-XYZ"));
        assert!(is_relay_forwardable_path("/favicon.svg"));

        assert!(!is_relay_forwardable_path("/api/status"));
        assert!(!is_relay_forwardable_path("/api/auth/login"));
        assert!(!is_relay_forwardable_path("/node/ws"));
        assert!(!is_relay_forwardable_path("/relay/ws"));
        assert!(!is_relay_forwardable_path("/health"));
        assert!(!is_relay_forwardable_path("/"));
        assert!(!is_relay_forwardable_path("/.well-known/oauth-protected-resource/../../api/status"));
        assert!(!is_relay_forwardable_path("/.well-known/oauth-protected-resource/%2e%2e/api/status"));
        assert!(!is_relay_forwardable_path("/.well-known/oauth-protected-resource/extra"));
        assert!(!is_relay_forwardable_path("/.well-known/oauth-authorization-server/mcp"));
        assert!(!is_relay_forwardable_path("/media/.."));
        assert!(!is_relay_forwardable_path("/media/%2e%2e"));
        assert!(!is_relay_forwardable_path("/mcp?x=1"));
        assert!(!is_relay_forwardable_path("/mcp#frag"));
        assert!(!is_relay_forwardable_path("/mcp/."));
        assert!(!is_relay_forwardable_path("//mcp"));
        assert!(!is_relay_forwardable_path("/mcp\\..\\api"));

        let mut hdrs = HeaderMap::new();
        hdrs.insert(HeaderName::from_static("connection"), HeaderValue::from_static("keep-alive, x-custom-hop"));
        hdrs.insert(HeaderName::from_static("x-custom-hop"), HeaderValue::from_static("strip-me"));
        hdrs.insert(HeaderName::from_static("cf-ray"), HeaderValue::from_static("fake-ray"));
        hdrs.insert(HeaderName::from_static("cf-connecting-ip"), HeaderValue::from_static("8.8.8.8"));
        hdrs.insert(HeaderName::from_static("x-forwarded-host"), HeaderValue::from_static("evil.test"));
        hdrs.insert(HeaderName::from_static("true-client-ip"), HeaderValue::from_static("1.2.3.4"));
        hdrs.insert(HeaderName::from_static("x-client-ip"), HeaderValue::from_static("1.2.3.4"));
        hdrs.insert(HeaderName::from_static("fly-client-ip"), HeaderValue::from_static("1.2.3.4"));
        hdrs.insert(HeaderName::from_static("fastly-client-ip"), HeaderValue::from_static("1.2.3.4"));
        hdrs.insert(HeaderName::from_static("tailscale-user-login"), HeaderValue::from_static("admin"));
        hdrs.insert(HeaderName::from_static("x-nexus-panel-token"), HeaderValue::from_static("secret"));
        hdrs.insert(HeaderName::from_static("x-nexus-probe"), HeaderValue::from_static("probe"));
        hdrs.insert(HeaderName::from_static("authorization"), HeaderValue::from_static("Bearer tok"));
        let cleaned = sanitize_forwarded_req_headers(&hdrs);
        assert_eq!(cleaned, vec![("authorization".to_string(), "Bearer tok".to_string())]);
    }
}
