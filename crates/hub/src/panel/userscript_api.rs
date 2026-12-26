//! Gemini 油猴脚本（Tampermonkey）本地一键安装分发与源码导出接口。
//!
//! - `POST /api/userscript/ticket`（需 `X-Nexus-Panel-Token`，仅本机模式）：签发 120 秒短时票据，返回油猴可自动接管的本机安装链接（无需开启「允许访问文件网址」）。
//! - `GET /api/userscript/install/{ticket}/nexus-mcp-gemini.user.js`（仅本机回环且校验有效票据）：返回 `text/javascript` 脚本文本，自动注入用户自定义的连接器名称作为默认值。
//! - `GET /api/userscript/source`（需 `X-Nexus-Panel-Token`）：返回渲染后的脚本内容，供前端导出 `nexus-mcp-gemini.js` 或复制源码。

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use rand::RngCore;
use serde_json::{Value, json};

use super::guards::{
    get_query_param, panel_json, parse_query_params, parse_write_json, reject_if_remote,
};
use super::{PANEL_LISTEN_HOST, PanelDeps};

const USERSCRIPT_EXPORT_FILENAME: &str = "nexus-mcp-gemini.js";
const USERSCRIPT_INSTALL_FILENAME: &str = "nexus-mcp-gemini.user.js";
const USERSCRIPT_INSTALL_PREFIX: &str = "/api/userscript/install/";
const DEFAULT_MENTION: &str = "@Nexus MCP";
const DEFAULT_MENTION_MARKER: &str = "var DEFAULT_NEXUS_MENTION = \"@Nexus MCP\";";
const USERSCRIPT_TEMPLATE: &str = include_str!("../../assets/nexus-mcp-gemini.js");

const TICKET_TTL_SECS: u64 = 120;
const TICKET_MAX_USES: u8 = 4;
const TICKET_STORE_CAPACITY: usize = 32;
const HTTP_PREFIX: &str = concat!("http:", "//");

#[derive(Debug, Clone)]
struct TicketRecord {
    mention: String,
    expires_at: Instant,
    remaining_uses: u8,
}

fn ticket_store() -> &'static Mutex<HashMap<String, TicketRecord>> {
    static STORE: OnceLock<Mutex<HashMap<String, TicketRecord>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn normalize_mention_name(raw: Option<&str>) -> String {
    let trimmed = raw.map(str::trim).unwrap_or("");
    let stripped = trimmed.trim_start_matches('@').trim();
    if stripped.is_empty() {
        return DEFAULT_MENTION.to_string();
    }
    let mut cleaned = String::with_capacity(stripped.len());
    let mut prev_space = false;
    for ch in stripped.chars() {
        if ch.is_control() {
            if !prev_space {
                cleaned.push(' ');
                prev_space = true;
            }
        } else {
            cleaned.push(ch);
            prev_space = ch.is_whitespace();
        }
    }
    let final_body: String = cleaned.trim().chars().take(64).collect();
    let final_trimmed = final_body.trim();
    if final_trimmed.is_empty() {
        DEFAULT_MENTION.to_string()
    } else {
        format!("@{final_trimmed}")
    }
}

pub(super) fn render_userscript(mention: &str) -> String {
    let norm = normalize_mention_name(Some(mention));
    let escaped = serde_json::to_string(&norm).unwrap_or_else(|_| "\"@Nexus MCP\"".to_string());
    let replacement = format!("var DEFAULT_NEXUS_MENTION = {escaped};");
    USERSCRIPT_TEMPLATE.replacen(DEFAULT_MENTION_MARKER, &replacement, 1)
}

fn generate_ticket_id() -> String {
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn issue_ticket(mention: String) -> String {
    let now = Instant::now();
    let ticket = generate_ticket_id();
    let record = TicketRecord {
        mention,
        expires_at: now + Duration::from_secs(TICKET_TTL_SECS),
        remaining_uses: TICKET_MAX_USES,
    };
    if let Ok(mut map) = ticket_store().lock() {
        map.retain(|_, v| v.expires_at > now && v.remaining_uses > 0);
        if map.len() >= TICKET_STORE_CAPACITY
            && let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, v)| v.expires_at)
                .map(|(k, _)| k.clone())
        {
            map.remove(&oldest_key);
        }
        map.insert(ticket.clone(), record);
    }
    ticket
}

fn consume_ticket(ticket: &str) -> Option<String> {
    if ticket.len() < 16
        || ticket.len() > 64
        || !ticket.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return None;
    }
    let now = Instant::now();
    let mut map = ticket_store().lock().ok()?;
    map.retain(|_, v| v.expires_at > now && v.remaining_uses > 0);
    let entry = map.get_mut(ticket)?;
    let mention = entry.mention.clone();
    entry.remaining_uses = entry.remaining_uses.saturating_sub(1);
    if entry.remaining_uses == 0 {
        map.remove(ticket);
    }
    Some(mention)
}

pub(super) fn parse_install_ticket_path(pathname: &str) -> Option<&str> {
    let rest = pathname.strip_prefix(USERSCRIPT_INSTALL_PREFIX)?;
    let (ticket, file) = rest.split_once('/')?;
    if file == USERSCRIPT_INSTALL_FILENAME && !ticket.is_empty() && !ticket.contains('/') {
        Some(ticket)
    } else {
        None
    }
}

/// 仅限本机回环访问的票据化 `.user.js` 安装端点（在面板路由中于 `host_allowed` 之后调用）。
pub(super) fn handle_userscript_install_download(method: &Method, pathname: &str) -> Option<Response> {
    let ticket = parse_install_ticket_path(pathname)?;
    if *method != Method::GET && *method != Method::HEAD {
        return Some(panel_json(
            StatusCode::METHOD_NOT_ALLOWED,
            &json!({ "error": "只允许 GET 或 HEAD 请求获取用户脚本" }),
        ));
    }
    let Some(mention) = consume_ticket(ticket) else {
        return Some(panel_json(
            StatusCode::NOT_FOUND,
            &json!({ "error": "脚本安装链接已过期或无效，请在桌面面板重新点击「一键安装脚本」" }),
        ));
    };

    let script_text = render_userscript(&mention);
    let body = if *method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(script_text)
    };
    let mut resp = Response::new(body);
    *resp.status_mut() = StatusCode::OK;
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/javascript; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("inline; filename=\"nexus-mcp-gemini.user.js\""),
    );
    Some(resp)
}

/// 需通过 `X-Nexus-Panel-Token` 鉴权的油猴脚本辅助接口。
pub(super) async fn handle_userscript_route(
    deps: &std::sync::Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    if method == Method::POST && pathname == "/api/userscript/ticket" {
        if let Err(resp) = reject_if_remote("签发本机油猴脚本一键安装链接") {
            return resp;
        }
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let mention = normalize_mention_name(body_map.get("mention").and_then(Value::as_str));
        let ticket = issue_ticket(mention.clone());
        let install_url = format!(
            "{HTTP_PREFIX}{PANEL_LISTEN_HOST}:{}{USERSCRIPT_INSTALL_PREFIX}{ticket}/{USERSCRIPT_INSTALL_FILENAME}",
            deps.panel_port
        );
        deps.logs.info(
            "panel.userscript_ticket",
            &[("mention", json!(mention)), ("ttlSec", json!(TICKET_TTL_SECS))],
        );
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "installUrl": install_url,
                "filename": USERSCRIPT_EXPORT_FILENAME,
                "mention": mention,
                "expiresInSec": TICKET_TTL_SECS,
            }),
        );
    }

    if method == Method::GET && pathname == "/api/userscript/source" {
        let params = parse_query_params(query);
        let mention = normalize_mention_name(get_query_param(&params, "mention"));
        let content = render_userscript(&mention);
        return panel_json(
            StatusCode::OK,
            &json!({
                "filename": USERSCRIPT_EXPORT_FILENAME,
                "mention": mention,
                "content": content,
            }),
        );
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个接口: {pathname}") }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_mention_and_render_userscript_are_safe() {
        assert_eq!(normalize_mention_name(None), "@Nexus MCP");
        assert_eq!(normalize_mention_name(Some("   ")), "@Nexus MCP");
        assert_eq!(normalize_mention_name(Some("@@@")), "@Nexus MCP");
        assert_eq!(normalize_mention_name(Some("My Local MCP")), "@My Local MCP");
        assert_eq!(normalize_mention_name(Some("@@Work MCP")), "@Work MCP");

        let rendered = render_userscript("My \"Quoted\" MCP");
        assert!(rendered.contains("var DEFAULT_NEXUS_MENTION = \"@My \\\"Quoted\\\" MCP\";"));
        assert!(rendered.contains("// ==UserScript=="));
    }

    #[test]
    fn ticket_lifecycle_and_path_parsing() {
        let ticket = issue_ticket("@Custom MCP".to_string());
        let path = format!("/api/userscript/install/{ticket}/nexus-mcp-gemini.user.js");
        assert_eq!(parse_install_ticket_path(&path), Some(ticket.as_str()));
        assert_eq!(parse_install_ticket_path("/api/userscript/install/abc/other.js"), None);

        for _ in 0..TICKET_MAX_USES {
            assert_eq!(consume_ticket(&ticket).as_deref(), Some("@Custom MCP"));
        }
        assert_eq!(consume_ticket(&ticket), None);
    }
}
