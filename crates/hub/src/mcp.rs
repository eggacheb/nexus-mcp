//! MCP Streamable HTTP（`POST / GET / DELETE /mcp`）与 `--stdio` 标准 JSON-RPC 2.0 协议引擎。

use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::RwLock;

use crate::approvals::ApprovalBroker;
use crate::config::{AppConfig, VERSION};
use crate::history_db::HistoryDb;
use crate::ingress::{json_rpc_error_response, server_icons};
use crate::log_store::LogStore;
use crate::media::MediaLinkStore;
use crate::router::ExecutorRouter;
use crate::sessions::{
    SessionRegistry, SessionWebMeta, WebSessionPatch, extract_rpc_meta_web_patch,
    merge_web_session_meta, synthesize_auto_web_title,
};
use crate::tool_calls::{ToolCallSource, ToolCallStore};
use crate::tools::{
    BuiltinToolsEnv, SessionBindingContext, builtin_tool_definitions, call_builtin_tool,
    is_builtin_tool,
};
use crate::upstreams::UpstreamManager;

pub const SESSION_HEADER: &str = "mcp-session-id";
pub const MCP_SERVER_INSTRUCTIONS: &str = "提供已授权沙箱根内的本机与多工作节点文件、命令、后台任务与跨机传输工具，高危命令会经审批小窗确认\n主会话若环境含 /working_dir/c_<hex>，首次调用 target_bind 时请传 web_chat_id 与简短 web_title 自动关联网页直达链接；后台子代理首次调用须传 is_subagent: true 与 agent_role（勿传 web_chat_id 或 web_url）";
const MAX_MCP_BODY_BYTES: usize = 4 * 1024 * 1024;

const RPC_PARSE_ERROR: i64 = -32700;
const RPC_INVALID_REQUEST: i64 = -32600;
const RPC_METHOD_NOT_FOUND: i64 = -32601;
const RPC_INVALID_PARAMS: i64 = -32602;
const RPC_SESSION_GONE: i64 = -32002;

struct HttpSessionBinding<'a> {
    sid: String,
    registry: &'a SessionRegistry,
}

impl SessionBindingContext for HttpSessionBinding<'_> {
    fn session_id(&self) -> Option<String> {
        Some(self.sid.clone())
    }

    fn get_target(&self) -> Option<String> {
        self.registry.get_session_target(&self.sid)
    }

    fn set_target(&self, target_id: Option<String>) {
        self.registry.set_session_target(&self.sid, target_id);
    }

    fn get_meta(&self) -> SessionWebMeta {
        self.registry.get_session_meta(&self.sid).unwrap_or_default()
    }

    fn set_meta(&self, patch: Option<&WebSessionPatch>) -> Result<(), String> {
        self.registry.set_session_meta(&self.sid, patch).map(|_| ())
    }
}

#[derive(Default)]
struct StdioSessionState {
    target_id: Option<String>,
    meta: SessionWebMeta,
}

struct StdioSessionBinding {
    state: Mutex<StdioSessionState>,
}

impl StdioSessionBinding {
    fn new() -> Self {
        Self {
            state: Mutex::new(StdioSessionState::default()),
        }
    }
}

impl SessionBindingContext for StdioSessionBinding {
    fn session_id(&self) -> Option<String> {
        None
    }

    fn get_target(&self) -> Option<String> {
        self.state.lock().ok().and_then(|g| g.target_id.clone())
    }

    fn set_target(&self, target_id: Option<String>) {
        if let Ok(mut g) = self.state.lock() {
            g.target_id = target_id;
        }
    }

    fn get_meta(&self) -> SessionWebMeta {
        self.state.lock().map(|g| g.meta.clone()).unwrap_or_default()
    }

    fn set_meta(&self, patch: Option<&WebSessionPatch>) -> Result<(), String> {
        let mut g = self.state.lock().map_err(|_| "stdio 会话锁异常".to_string())?;
        g.meta = merge_web_session_meta(&g.meta, patch)?;
        Ok(())
    }
}

pub struct McpDispatchDeps {
    pub config: Arc<RwLock<AppConfig>>,
    pub sessions: Arc<SessionRegistry>,
    pub router: Arc<ExecutorRouter>,
    pub upstreams: Arc<UpstreamManager>,
    pub media_store: Arc<MediaLinkStore>,
    pub tool_calls: Arc<ToolCallStore>,
    pub logs: Arc<LogStore>,
    pub approvals: Arc<ApprovalBroker>,
    pub history_db: Option<Arc<HistoryDb>>,
}

pub fn extract_session_id(headers: &HeaderMap) -> Option<String> {
    headers
        .get(SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn has_initialize_message(parsed: &Value) -> bool {
    match parsed {
        Value::Array(arr) => arr
            .iter()
            .any(|m| m.get("method").and_then(Value::as_str) == Some("initialize")),
        Value::Object(_) => parsed.get("method").and_then(Value::as_str) == Some("initialize"),
        _ => false,
    }
}

fn extract_initialize_client_name(parsed: &Value) -> Option<String> {
    let find_in = |m: &Value| -> Option<String> {
        if m.get("method").and_then(Value::as_str) == Some("initialize") {
            m.get("params")
                .and_then(|p| p.get("clientInfo"))
                .and_then(|c| c.get("name"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        } else {
            None
        }
    };
    match parsed {
        Value::Array(arr) => arr.iter().find_map(find_in),
        Value::Object(_) => find_in(parsed),
        _ => None,
    }
}

/// 处理通过鉴权后的 `/mcp` 请求（`POST` / `GET` / `DELETE`）。
pub async fn handle_authenticated_mcp(
    deps: &McpDispatchDeps,
    method: Method,
    headers: HeaderMap,
    body_bytes: Bytes,
    public_base_url: String,
    active_public_origin: Option<String>,
) -> Response {
    if method != Method::POST && method != Method::GET && method != Method::DELETE {
        return json_rpc_error_response(
            StatusCode::METHOD_NOT_ALLOWED,
            RPC_INVALID_REQUEST,
            &format!("MCP 端点不接受 {method}"),
            &[("Allow", "GET, POST, DELETE".to_string())],
        );
    }

    let req_sid = extract_session_id(&headers);

    if method == Method::GET {
        let Some(sid) = req_sid else {
            return json_rpc_error_response(
                StatusCode::BAD_REQUEST,
                RPC_INVALID_REQUEST,
                "缺少 mcp-session-id 头。",
                &[],
            );
        };
        match deps.sessions.subscribe_sse(&sid) {
            Ok(mut rx) => {
                let sid_short: String = sid.chars().take(8).collect();
                deps.logs.debug("sse.open", &[("sid", json!(sid_short))]);
                let stream = async_stream_from_broadcast(&mut rx);
                let sse = Sse::new(stream).keep_alive(
                    KeepAlive::new()
                        .interval(Duration::from_secs(20))
                        .text("keep-alive"),
                );
                let mut resp = sse.into_response();
                if let Ok(hv) = HeaderValue::from_str(&sid)
                    && let Ok(hn) = header::HeaderName::from_bytes(SESSION_HEADER.as_bytes())
                {
                    resp.headers_mut().insert(hn, hv);
                }
                return resp;
            }
            Err(true) => {
                return json_rpc_error_response(
                    StatusCode::METHOD_NOT_ALLOWED,
                    RPC_INVALID_REQUEST,
                    "已恢复的会话不支持 SSE 监听，请继续使用 POST。",
                    &[("Allow", "POST, DELETE".to_string())],
                );
            }
            Err(false) => {
                let short: String = sid.chars().take(8).collect();
                deps.logs
                    .warn("session.not_found", &[("sid", json!(short)), ("method", json!("GET"))]);
                return json_rpc_error_response(
                    StatusCode::NOT_FOUND,
                    RPC_SESSION_GONE,
                    "会话不存在或已结束，请重新 initialize。",
                    &[],
                );
            }
        }
    }

    if method == Method::DELETE {
        let Some(sid) = req_sid else {
            return json_rpc_error_response(
                StatusCode::BAD_REQUEST,
                RPC_INVALID_REQUEST,
                "缺少 mcp-session-id 头。",
                &[],
            );
        };
        let cfg = deps.config.read().await;
        let secrets = crate::panel::collect_effective_secrets(&cfg, &deps.logs);
        drop(cfg);

        if deps.sessions.close_session(&sid) {
            deps.tool_calls.abort_session(&sid, "会话已结束", &secrets);
            let short: String = sid.chars().take(8).collect();
            deps.logs.info(
                "session.close",
                &[
                    ("sid", json!(short)),
                    ("reason", json!("client")),
                    ("active", json!(deps.sessions.active_count())),
                ],
            );
            let mut resp = StatusCode::OK.into_response();
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            return resp;
        }
        let short: String = sid.chars().take(8).collect();
        deps.logs.warn(
            "session.not_found",
            &[("sid", json!(short)), ("method", json!("DELETE"))],
        );
        return json_rpc_error_response(
            StatusCode::NOT_FOUND,
            RPC_SESSION_GONE,
            "会话不存在或已结束，请重新 initialize。",
            &[],
        );
    }

    // POST /mcp
    if body_bytes.len() > MAX_MCP_BODY_BYTES {
        return json_rpc_error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            RPC_INVALID_REQUEST,
            "请求体超过 4 MiB 上限。",
            &[],
        );
    }

    let parsed: Value = match serde_json::from_slice(&body_bytes) {
        Ok(v) => v,
        Err(_) => {
            return json_rpc_error_response(
                StatusCode::BAD_REQUEST,
                RPC_PARSE_ERROR,
                "请求体不是合法 JSON。",
                &[],
            );
        }
    };

    let is_init = has_initialize_message(&parsed);
    let effective_sid = if is_init {
        let cname = extract_initialize_client_name(&parsed);
        let new_sid = deps.sessions.open_session(cname);
        let short: String = new_sid.chars().take(8).collect();
        deps.logs.info(
            "session.open",
            &[
                ("sid", json!(short)),
                ("active", json!(deps.sessions.active_count())),
            ],
        );
        new_sid
    } else if let Some(sid) = req_sid {
        match deps.sessions.check_and_touch_session(&sid) {
            Some((_is_active, first_resume)) => {
                if first_resume {
                    let short: String = sid.chars().take(8).collect();
                    deps.logs.info("session.resume", &[("sid", json!(short))]);
                }
                sid
            }
            None => {
                // 已通过 OAuth/Bearer 强鉴权的云端连接池若复用了旧 sid，原地无感自愈而非抛 404 中断工具调用
                if deps.sessions.rehydrate_authenticated_session(&sid) {
                    let short: String = sid.chars().take(8).collect();
                    deps.logs.info("session.rehydrate", &[("sid", json!(short))]);
                    sid
                } else {
                    let short: String = sid.chars().take(8).collect();
                    deps.logs.warn(
                        "session.not_found",
                        &[("sid", json!(short)), ("method", json!("POST"))],
                    );
                    return json_rpc_error_response(
                        StatusCode::NOT_FOUND,
                        RPC_SESSION_GONE,
                        "会话不存在或已结束，请重新 initialize。",
                        &[],
                    );
                }
            }
        }
    } else {
        return json_rpc_error_response(
            StatusCode::BAD_REQUEST,
            RPC_INVALID_REQUEST,
            "缺少 mcp-session-id 头，只有 initialize 请求可以不带头。",
            &[],
        );
    };

    let cfg = deps.config.read().await.clone();
    let binding = HttpSessionBinding {
        sid: effective_sid.clone(),
        registry: &deps.sessions,
    };

    let response_opt = process_rpc_payload(
        parsed,
        &cfg,
        &binding,
        Some(&deps.sessions),
        &deps.router,
        &deps.upstreams,
        &deps.media_store,
        &deps.tool_calls,
        &deps.logs,
        &deps.approvals,
        true,
        deps.history_db.as_ref(),
        &public_base_url,
        active_public_origin,
    )
    .await;

    let mut resp = match response_opt {
        Some(val) => {
            let bytes = serde_json::to_vec(&val).unwrap_or_default();
            let mut r = (StatusCode::OK, bytes).into_response();
            r.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json; charset=utf-8"),
            );
            r
        }
        None => StatusCode::ACCEPTED.into_response(),
    };

    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let (Ok(hn), Ok(hv)) = (
        header::HeaderName::from_bytes(SESSION_HEADER.as_bytes()),
        HeaderValue::from_str(&effective_sid),
    ) {
        h.insert(hn, hv);
    }
    resp
}

fn async_stream_from_broadcast(
    rx: &mut tokio::sync::broadcast::Receiver<String>,
) -> impl futures_util::Stream<Item = Result<Event, Infallible>> + Send + 'static {
    let owned_rx = rx.resubscribe();
    futures_util::stream::unfold(owned_rx, |mut r| async move {
        loop {
            match r.recv().await {
                Ok(data) => {
                    return Some((Ok(Event::default().event("message").data(data)), r));
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
async fn process_rpc_payload(
    parsed: Value,
    cfg: &AppConfig,
    session: &dyn SessionBindingContext,
    registry_opt: Option<&SessionRegistry>,
    router: &Arc<ExecutorRouter>,
    upstreams: &Arc<UpstreamManager>,
    media_store: &MediaLinkStore,
    tool_calls: &ToolCallStore,
    logs: &LogStore,
    approvals: &Arc<ApprovalBroker>,
    interactive_approvals: bool,
    history_db: Option<&Arc<HistoryDb>>,
    public_base_url: &str,
    active_public_origin: Option<String>,
) -> Option<Value> {
    match parsed {
        Value::Array(items) => {
            if items.is_empty() {
                return Some(json!({
                    "jsonrpc": "2.0",
                    "error": { "code": RPC_INVALID_REQUEST, "message": "空的批量 JSON-RPC 请求" },
                    "id": Value::Null
                }));
            }
            let mut results = Vec::new();
            for item in items {
                if let Some(res) = process_single_rpc(
                    item,
                    cfg,
                    session,
                    registry_opt,
                    router,
                    upstreams,
                    media_store,
                    tool_calls,
                    logs,
                    approvals,
                    interactive_approvals,
                    history_db,
                    public_base_url,
                    active_public_origin.clone(),
                )
                .await
                {
                    results.push(res);
                }
            }
            if results.is_empty() {
                None
            } else {
                Some(Value::Array(results))
            }
        }
        single => {
            process_single_rpc(
                single,
                cfg,
                session,
                registry_opt,
                router,
                upstreams,
                media_store,
                tool_calls,
                logs,
                approvals,
                interactive_approvals,
                history_db,
                public_base_url,
                active_public_origin,
            )
            .await
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn process_single_rpc(
    msg: Value,
    cfg: &AppConfig,
    session: &dyn SessionBindingContext,
    registry_opt: Option<&SessionRegistry>,
    router: &Arc<ExecutorRouter>,
    upstreams: &Arc<UpstreamManager>,
    media_store: &MediaLinkStore,
    tool_calls: &ToolCallStore,
    logs: &LogStore,
    approvals: &Arc<ApprovalBroker>,
    interactive_approvals: bool,
    history_db: Option<&Arc<HistoryDb>>,
    public_base_url: &str,
    active_public_origin: Option<String>,
) -> Option<Value> {
    let Some(obj) = msg.as_object() else {
        return Some(json!({
            "jsonrpc": "2.0",
            "error": { "code": RPC_INVALID_REQUEST, "message": "JSON-RPC 消息必须是对象" },
            "id": Value::Null
        }));
    };

    let has_id = obj.contains_key("id");
    let id_val = obj.get("id").cloned().unwrap_or(Value::Null);
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        if obj.contains_key("result") || obj.contains_key("error") {
            return None;
        }
        return if has_id {
            Some(json!({
                "jsonrpc": "2.0",
                "error": { "code": RPC_INVALID_REQUEST, "message": "缺少 method 字段" },
                "id": id_val
            }))
        } else {
            None
        };
    };

    let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
    if let Some(patch) = extract_rpc_meta_web_patch(&params) {
        let _ = session.set_meta(Some(&patch));
    }

    if !has_id {
        return None;
    }

    match method {
        "initialize" => {
            let client_proto = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2025-11-25");
            let negotiated = match client_proto {
                "2024-11-05" => "2024-11-05",
                "2025-03-26" => "2025-03-26",
                "2025-06-18" => "2025-06-18",
                "2025-11-25" => "2025-11-25",
                _ => "2025-11-25",
            };
            Some(json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "result": {
                    "protocolVersion": negotiated,
                    "capabilities": {
                        "tools": { "listChanged": true }
                    },
                    "serverInfo": {
                        "name": "nexus-mcp",
                        "title": "Nexus MCP Workspace Hub",
                        "version": VERSION,
                        "icons": server_icons(public_base_url),
                    },
                    "instructions": MCP_SERVER_INSTRUCTIONS
                }
            }))
        }
        "ping" => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": {}
        })),
        "tools/list" => {
            let mut tools = builtin_tool_definitions(cfg);
            tools.extend(upstreams.cached_tool_schemas());
            Some(json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "result": { "tools": tools }
            }))
        }
        "tools/call" => {
            let Some(tool_name) = params.get("name").and_then(Value::as_str) else {
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": id_val,
                    "error": { "code": RPC_INVALID_PARAMS, "message": "tools/call 缺少 name 参数" }
                }));
            };
            let arguments = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let secrets = crate::panel::collect_effective_secrets(cfg, logs);
            if let (Some(reg), Some(sid)) = (registry_opt, session.session_id()) {
                reg.increment_tool_calls(&sid);
            }

            if is_builtin_tool(tool_name) {
                let initial_tid = arguments
                    .get("target_id")
                    .and_then(Value::as_str)
                    .map(String::from)
                    .or_else(|| session.get_target());
                let call_id = tool_calls.start_call(
                    session.session_id().as_deref(),
                    tool_name,
                    ToolCallSource::Builtin,
                    None,
                    initial_tid,
                    &arguments,
                    &secrets,
                );

                let env = BuiltinToolsEnv {
                    config: cfg,
                    router,
                    media_store,
                    active_public_origin,
                    logs,
                    session,
                    approvals,
                    interactive_approvals,
                    history_db,
                };
                let (mut res_val, eff_tid) = call_builtin_tool(&env, tool_name, &arguments).await;
                tool_calls.finish_call(&call_id, Some(&res_val), None, eff_tid, &secrets);

                // 活通道 A：首条真实工具调用且无显式标题时，生成脱敏摘要标题落库
                if tool_name != "target_bind" {
                    let cur_meta = session.get_meta();
                    let is_sub = cur_meta.is_subagent == Some(true)
                        || cur_meta.parent_session_id.is_some()
                        || (cur_meta.is_subagent != Some(false) && cur_meta.agent_role.is_some());
                    if !is_sub
                        && cur_meta
                            .web_title
                            .as_deref()
                            .is_none_or(|s| s.trim().is_empty())
                        && let Some(auto_title) =
                            synthesize_auto_web_title(tool_name, &arguments, &secrets)
                    {
                        let _ = session.set_meta(Some(&WebSessionPatch {
                            web_title: Some(Some(auto_title)),
                            web_title_auto: Some(Some(true)),
                            ..Default::default()
                        }));
                    }
                }

                // 活通道 B：落库与日志完成后，对首次缺元信息的主会话纯文本成功结果附 1 行轻提示
                maybe_append_title_hint(
                    &mut res_val,
                    registry_opt,
                    session.session_id().as_deref(),
                );

                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": id_val,
                    "result": res_val
                }));
            }

            if let Some(route) = upstreams.lookup_route(tool_name) {
                let call_id = tool_calls.start_call(
                    session.session_id().as_deref(),
                    tool_name,
                    ToolCallSource::Upstream,
                    Some(route.upstream_id.clone()),
                    session.get_target(),
                    &arguments,
                    &secrets,
                );
                let res_val = upstreams
                    .call_upstream_tool(
                        cfg,
                        &route,
                        &arguments,
                        media_store,
                        active_public_origin.as_deref(),
                    )
                    .await;
                tool_calls.finish_call(&call_id, Some(&res_val), None, None, &secrets);
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": id_val,
                    "result": res_val
                }));
            }

            Some(json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "error": {
                    "code": RPC_INVALID_PARAMS,
                    "message": format!("未找到名为 \"{tool_name}\" 的工具（Tool not found; verify available tool names from tools/list）")
                }
            }))
        }
        "resources/list" => Some(json!({ "jsonrpc": "2.0", "id": id_val, "result": { "resources": [] } })),
        "resources/templates/list" => Some(json!({ "jsonrpc": "2.0", "id": id_val, "result": { "resourceTemplates": [] } })),
        "prompts/list" => Some(json!({ "jsonrpc": "2.0", "id": id_val, "result": { "prompts": [] } })),
        "logging/setLevel" => Some(json!({ "jsonrpc": "2.0", "id": id_val, "result": {} })),
        _ => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "error": {
                "code": RPC_METHOD_NOT_FOUND,
                "message": format!("不支持的 JSON-RPC 方法: {method}")
            }
        })),
    }
}

/// 运行 `--stdio` 单机标准输入输出 MCP 模式。
pub async fn run_stdio_mcp(
    config: AppConfig,
    router: Arc<ExecutorRouter>,
    upstreams: Arc<UpstreamManager>,
    logs: Arc<LogStore>,
) -> Result<(), String> {
    let media_store = MediaLinkStore::new(20 * 1024 * 1024, 128 * 1024 * 1024);
    let tool_calls = ToolCallStore::new();
    let approvals = ApprovalBroker::new();
    let session = StdioSessionBinding::new();
    let base_url = format!("{}{}", concat!("http:", "//127.0.0.1:"), config.port);

    let _ = upstreams.refresh_tools(&config, None).await;

    let stdin = BufReader::new(tokio::io::stdin());
    let mut lines = stdin.lines();
    let mut stdout = tokio::io::stdout();

    while let Ok(Some(line)) = lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => {
                let err_line = serde_json::to_string(&json!({
                    "jsonrpc": "2.0",
                    "error": { "code": RPC_PARSE_ERROR, "message": "请求不是合法 JSON" },
                    "id": Value::Null
                }))
                .unwrap_or_default();
                let _ = stdout.write_all(format!("{err_line}\n").as_bytes()).await;
                let _ = stdout.flush().await;
                continue;
            }
        };

        if let Some(resp) = process_rpc_payload(
            parsed,
            &config,
            &session,
            None,
            &router,
            &upstreams,
            &media_store,
            &tool_calls,
            &logs,
            &approvals,
            false,
            None,
            &base_url,
            None,
        )
        .await
            && let Ok(out_line) = serde_json::to_string(&resp)
        {
            if stdout.write_all(format!("{out_line}\n").as_bytes()).await.is_err() {
                break;
            }
            let _ = stdout.flush().await;
        }
    }

    nexus_executor::kill_all_running_jobs();
    Ok(())
}

const SESSION_TITLE_HINT_LINE: &str = "\n\n[提示] 方便时请调用一次 target_bind 传入简短 web_title（若环境含 /working_dir/c_<id> 一并传 web_chat_id）以便面板归类本会话";

fn is_eligible_for_title_hint(res_val: &Value) -> bool {
    if res_val.get("isError").and_then(Value::as_bool) == Some(true) {
        return false;
    }
    if let Some(sc) = res_val.get("structuredContent")
        && !sc.is_null()
    {
        return false;
    }
    let Some(content) = res_val.get("content").and_then(Value::as_array) else {
        return false;
    };
    if content.is_empty() {
        return false;
    }
    for item in content {
        if item.get("type").and_then(Value::as_str) != Some("text") {
            return false;
        }
        let Some(txt) = item.get("text").and_then(Value::as_str) else {
            return false;
        };
        if txt.starts_with("[媒体 ") || txt.contains("临时媒体链：") {
            return false;
        }
    }
    true
}

fn maybe_append_title_hint(
    res_val: &mut Value,
    registry_opt: Option<&SessionRegistry>,
    sid_opt: Option<&str>,
) {
    let (Some(reg), Some(sid)) = (registry_opt, sid_opt) else {
        return;
    };
    if !is_eligible_for_title_hint(res_val) {
        return;
    }
    if !reg.try_claim_title_hint(sid) {
        return;
    }
    if let Some(content) = res_val.get_mut("content").and_then(Value::as_array_mut)
        && let Some(last) = content.last_mut()
        && let Some(text_val) = last.get_mut("text")
        && let Some(s) = text_val.as_str()
    {
        let mut next = String::with_capacity(s.len() + SESSION_TITLE_HINT_LINE.len());
        next.push_str(s);
        next.push_str(SESSION_TITLE_HINT_LINE);
        *text_val = Value::String(next);
    }
}

#[cfg(test)]
mod title_hint_tests {
    use super::*;
    use crate::history_db::HistoryDb;
    use crate::sessions::{SessionRegistry, WebSessionPatch, synthesize_auto_web_title};
    use rusqlite::Connection;
    use std::time::Duration;

    #[test]
    fn channel_a_auto_title_redacts_secrets_before_truncation_and_persists_flag() {
        let dir = std::env::temp_dir().join(format!(
            "nexus-ch-a-{}-{}",
            std::process::id(),
            crate::oauth::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = HistoryDb::open(&dir, 7).unwrap().0;
        let custom_cfg_secret = "custom_cfg_secret_tok_888888";
        db.set_secrets(vec![custom_cfg_secret.to_string()]);
        let reg = SessionRegistry::with_history(Arc::clone(&db), &[], 7);
        let sid = reg.open_session(Some("gemini".to_string()));

        let secret = "sk-live-super-secret-99999999";
        let args = json!({
            "command": format!("curl -H 'Authorization: Bearer {secret}' https://example.com && echo done")
        });
        let auto_title =
            synthesize_auto_web_title("bash", &args, &[secret.to_string()]).expect("应生成自动标题");
        assert!(
            !auto_title.contains(secret) && !auto_title.contains("Authorization"),
            "自动标题绝不能包含明文凭据: {auto_title}"
        );
        assert!(auto_title.chars().count() <= 24, "自动标题长度应受限于 24 字");

        reg.set_session_meta(
            &sid,
            Some(&WebSessionPatch {
                web_title: Some(Some(auto_title.clone())),
                web_title_auto: Some(Some(true)),
                ..Default::default()
            }),
        )
        .unwrap();
        db.flush_sync(Duration::from_millis(500));

        // 直查 SQLite 原文确认无明文凭据且 web_title_auto = 1
        let conn = Connection::open(dir.join("history.db")).unwrap();
        let (db_title, db_auto): (Option<String>, Option<i64>) = conn
            .query_row(
                "SELECT web_title, web_title_auto FROM sessions WHERE session_id = ?1",
                [&sid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(db_title.as_deref(), Some(auto_title.as_str()));
        assert_eq!(db_auto, Some(1));
        assert!(!db_title.unwrap_or_default().contains(secret));

        // 传入空/空白 web_title 不得误覆写已有标题
        reg.set_session_meta(
            &sid,
            Some(&WebSessionPatch {
                web_title: Some(Some("   ".to_string())),
                ..Default::default()
            }),
        )
        .unwrap();
        let meta_after_blank = reg.get_session_meta(&sid).unwrap();
        assert_eq!(meta_after_blank.web_title.as_deref(), Some(auto_title.as_str()));
        assert_eq!(meta_after_blank.web_title_auto, Some(true));

        // 传入含配置密钥的显式 web_title 无条件覆盖并清除 web_title_auto，且 SQLite 原文必须脱敏
        reg.set_session_meta(
            &sid,
            Some(&WebSessionPatch {
                web_title: Some(Some(format!("人工命名 {custom_cfg_secret}"))),
                ..Default::default()
            }),
        )
        .unwrap();
        db.flush_sync(Duration::from_millis(500));
        let meta_after_explicit = reg.get_session_meta(&sid).unwrap();
        assert_eq!(meta_after_explicit.web_title_auto, None);

        let (db_title2, db_auto2): (Option<String>, Option<i64>) = conn
            .query_row(
                "SELECT web_title, web_title_auto FROM sessions WHERE session_id = ?1",
                [&sid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let db_title2_str = db_title2.unwrap_or_default();
        assert!(db_title2_str.contains("人工命名"));
        assert!(
            !db_title2_str.contains(custom_cfg_secret),
            "SQLite sessions.web_title 绝不能含未脱敏配置密钥: {db_title2_str}"
        );
        assert_eq!(db_auto2, None);

        drop(conn);
        drop(reg);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn channel_b_hint_emits_once_and_skips_subagents_errors_media_structured_and_complete_meta() {
        let dir = std::env::temp_dir().join(format!(
            "nexus-ch-b-{}-{}",
            std::process::id(),
            crate::oauth::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let reg = SessionRegistry::new(dir.join("sessions.json"));

        // 1. 缺元信息的主会话：报错、媒体链、结构化结果均跳过（不消耗一次性机会）
        let sid_main = reg.open_session(Some("gemini".to_string()));
        let mut err_res = json!({ "isError": true, "content": [{ "type": "text", "text": "boom" }] });
        maybe_append_title_hint(&mut err_res, Some(&reg), Some(&sid_main));
        assert!(!err_res["content"][0]["text"].as_str().unwrap().contains("[提示]"));

        let mut media_res = json!({
            "content": [{ "type": "text", "text": "[媒体 a.png | image/png | 1 KB]\n临时媒体链：https://x/media/1" }]
        });
        maybe_append_title_hint(&mut media_res, Some(&reg), Some(&sid_main));
        assert!(!media_res["content"][0]["text"].as_str().unwrap().contains("[提示]"));

        let mut structured_res = json!({
            "content": [{ "type": "text", "text": "ok" }],
            "structuredContent": { "kind": "media", "url": "https://x" }
        });
        maybe_append_title_hint(&mut structured_res, Some(&reg), Some(&sid_main));
        assert!(!structured_res["content"][0]["text"].as_str().unwrap().contains("[提示]"));

        // 首次纯文本成功结果触发 1 次，第二次不再触发
        let mut ok_res1 = json!({ "content": [{ "type": "text", "text": "hello" }] });
        maybe_append_title_hint(&mut ok_res1, Some(&reg), Some(&sid_main));
        assert!(ok_res1["content"][0]["text"].as_str().unwrap().contains("[提示]"));

        let mut ok_res2 = json!({ "content": [{ "type": "text", "text": "hello2" }] });
        maybe_append_title_hint(&mut ok_res2, Some(&reg), Some(&sid_main));
        assert!(!ok_res2["content"][0]["text"].as_str().unwrap().contains("[提示]"));

        // 2. 后台子代理绝不触发
        let sid_sub = reg.open_session(Some("gemini".to_string()));
        reg.set_session_meta(
            &sid_sub,
            Some(&WebSessionPatch {
                is_subagent: Some(Some(true)),
                agent_role: Some(Some("reviewer".to_string())),
                ..Default::default()
            }),
        )
        .unwrap();
        let mut sub_res = json!({ "content": [{ "type": "text", "text": "sub ok" }] });
        maybe_append_title_hint(&mut sub_res, Some(&reg), Some(&sid_sub));
        assert!(!sub_res["content"][0]["text"].as_str().unwrap().contains("[提示]"));

        // 3. 已有显式 web_title 且已有 web_chat_id 的主会话跳过
        let sid_full = reg.open_session(Some("gemini".to_string()));
        reg.set_session_meta(
            &sid_full,
            Some(&WebSessionPatch {
                web_title: Some(Some("完整会话".to_string())),
                web_chat_id: Some(Some("c_0123456789abcdef".to_string())),
                ..Default::default()
            }),
        )
        .unwrap();
        let mut full_res = json!({ "content": [{ "type": "text", "text": "full ok" }] });
        maybe_append_title_hint(&mut full_res, Some(&reg), Some(&sid_full));
        assert!(!full_res["content"][0]["text"].as_str().unwrap().contains("[提示]"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
