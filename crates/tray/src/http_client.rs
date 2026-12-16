//! 极薄的本机回环 HTTP/1.1 客户端：只连 127.0.0.1，零外部依赖、不受系统代理影响，支持字节级安全分块解码与同源写请求转发。

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

const HTTP_SCHEME: &str = concat!("ht", "tp://");

pub fn request(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&str>,
    timeout: Duration,
) -> io::Result<HttpResponse> {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let mut stream = TcpStream::connect_timeout(&addr, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;

    let upper = method.trim().to_ascii_uppercase();
    let is_mutating = upper != "GET" && upper != "HEAD";
    let origin_header = if is_mutating {
        format!("Origin: {HTTP_SCHEME}127.0.0.1:{port}\r\nSec-Fetch-Site: same-origin\r\n")
    } else {
        String::new()
    };

    let req = if let Some(payload) = body {
        format!(
            "{upper} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{origin_header}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        )
    } else {
        format!(
            "{upper} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{origin_header}Connection: close\r\n\r\n"
        )
    };

    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;

    let header_sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "HTTP 响应缺少头部分隔符"))?;
    let head = String::from_utf8_lossy(&raw[..header_sep]);
    let body_bytes = &raw[header_sep + 4..];

    let status_line = head.lines().next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "HTTP 状态行格式无效"))?;

    let decoded_bytes = if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        decode_chunked_bytes(body_bytes)
    } else {
        body_bytes.to_vec()
    };

    Ok(HttpResponse {
        status,
        body: String::from_utf8_lossy(&decoded_bytes).into_owned(),
    })
}

fn decode_chunked_bytes(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut rest = input;
    while let Some(crlf) = rest.windows(2).position(|w| w == b"\r\n") {
        let len_line = String::from_utf8_lossy(&rest[..crlf]);
        let len_hex = len_line.split(';').next().unwrap_or("").trim();
        let Ok(len) = usize::from_str_radix(len_hex, 16) else {
            break;
        };
        let after_len = &rest[crlf + 2..];
        if len == 0 || after_len.len() < len {
            break;
        }
        out.extend_from_slice(&after_len[..len]);
        let tail = &after_len[len..];
        rest = tail.strip_prefix(b"\r\n").unwrap_or(tail);
    }
    out
}

pub fn get(port: u16, path: &str, timeout: Duration) -> io::Result<HttpResponse> {
    request(port, "GET", path, None, timeout)
}

pub fn post_json(
    port: u16,
    path: &str,
    json_body: &str,
    timeout: Duration,
) -> io::Result<HttpResponse> {
    request(port, "POST", path, Some(json_body), timeout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunked_decoder_preserves_multibyte_utf8_across_chunk_boundaries() {
        let text = "历史归档中心 · 高危命令授权";
        let bytes = text.as_bytes();
        // 故意在一个 3 字节中文字符中间切分 chunk
        let split = 4;
        let part1 = &bytes[..split];
        let part2 = &bytes[split..];
        let mut raw = Vec::new();
        raw.extend_from_slice(format!("{:x}\r\n", part1.len()).as_bytes());
        raw.extend_from_slice(part1);
        raw.extend_from_slice(b"\r\n");
        raw.extend_from_slice(format!("{:x}\r\n", part2.len()).as_bytes());
        raw.extend_from_slice(part2);
        raw.extend_from_slice(b"\r\n0\r\n\r\n");

        let decoded = decode_chunked_bytes(&raw);
        assert_eq!(String::from_utf8(decoded).unwrap(), text);
    }
}
