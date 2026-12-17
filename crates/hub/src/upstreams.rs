//! 上游 HTTP MCP 聚合管理、三态熔断器（`Closed` / `Open` / `HalfOpen`）、工具名 `<prefix>__<tool>` 哈希截断与
//! 上游位图魔数嗅探转内存型 `/media/:token` 临时链接。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use bytes::Bytes;
use nexus_executor::{sniff_media_mime, truncate_middle_utf8};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::config::{AppConfig, UpstreamConfig, UpstreamMediaConfig};
use crate::log_store::LogStore;
use crate::media::{MEDIA_LINK_TTL_SECONDS, MediaLinkStore};
use crate::oauth::now_ms;

const BREAKER_THRESHOLD: usize = 3;
const BREAKER_COOLDOWN_MS: u64 = 30_000;
const MAX_AGGREGATED_TOOL_NAME_LEN: usize = 48;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BreakerPhase {
    Closed,
    Open { opened_at: u64 },
    HalfOpen,
}

#[derive(Debug, Clone)]
struct CircuitBreaker {
    failures: usize,
    phase: BreakerPhase,
    last_error: Option<String>,
}

impl Default for CircuitBreaker {
    fn default() -> Self {
        Self {
            failures: 0,
            phase: BreakerPhase::Closed,
            last_error: None,
        }
    }
}

impl CircuitBreaker {
    fn allow_request(&mut self, now: u64) -> bool {
        match self.phase {
            BreakerPhase::Closed => true,
            BreakerPhase::Open { opened_at } => {
                if now.saturating_sub(opened_at) >= BREAKER_COOLDOWN_MS {
                    self.phase = BreakerPhase::HalfOpen;
                    true
                } else {
                    false
                }
            }
            BreakerPhase::HalfOpen => true,
        }
    }

    fn record_success(&mut self) {
        self.failures = 0;
        self.phase = BreakerPhase::Closed;
        self.last_error = None;
    }

    fn record_failure(&mut self, err: String, now: u64) {
        self.failures += 1;
        self.last_error = Some(err);
        if self.failures >= BREAKER_THRESHOLD || matches!(self.phase, BreakerPhase::HalfOpen) {
            self.phase = BreakerPhase::Open { opened_at: now };
        }
    }

    fn state_label(&self, enabled: bool) -> &'static str {
        if !enabled {
            return "disabled";
        }
        match self.phase {
            BreakerPhase::Closed => "ready",
            BreakerPhase::Open { .. } => "open",
            BreakerPhase::HalfOpen => "half-open",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AggregatedToolRoute {
    pub exposed_name: String,
    pub upstream_id: String,
    pub original_name: String,
    pub schema: Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamItemView {
    pub id: String,
    pub url: String,
    pub enabled: bool,
    pub transport: String,
    pub prefix: String,
    pub state: String,
    pub tool_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamsSnapshotView {
    pub upstreams: Vec<UpstreamItemView>,
    pub servers: Vec<UpstreamItemView>,
    pub media_limits: UpstreamMediaConfig,
}

struct UpstreamEntryState {
    breaker: CircuitBreaker,
    session_id: Option<String>,
    cached_tools: Vec<AggregatedToolRoute>,
}

fn sanitize_tool_identifier(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "tool".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn format_aggregated_tool_name(prefix: &str, raw_tool: &str) -> String {
    let clean_prefix = if prefix.trim().is_empty() {
        String::new()
    } else {
        sanitize_tool_identifier(prefix.trim())
    };
    let clean_tool = sanitize_tool_identifier(raw_tool.trim());
    let combined = if clean_prefix.is_empty() {
        clean_tool
    } else {
        format!("{clean_prefix}__{clean_tool}")
    };
    if combined.len() <= MAX_AGGREGATED_TOOL_NAME_LEN {
        return combined;
    }
    let mut hasher = Sha256::new();
    hasher.update(format!("{prefix}__{raw_tool}").as_bytes());
    let short_hash = &format!("{:x}", hasher.finalize())[..8];
    let keep = MAX_AGGREGATED_TOOL_NAME_LEN - 9;
    let head: String = combined.chars().take(keep).collect();
    format!("{head}_{short_hash}")
}

fn wildcard_matches(pattern: &str, text: &str) -> bool {
    let Ok(glob) = globset::GlobBuilder::new(pattern)
        .literal_separator(false)
        .build()
    else {
        return pattern == text;
    };
    glob.compile_matcher().is_match(text)
}

fn is_tool_allowed(cfg: &UpstreamConfig, raw_name: &str) -> bool {
    if let Some(ref deny_list) = cfg.deny
        && deny_list.iter().any(|pat| wildcard_matches(pat, raw_name))
    {
        return false;
    }
    if let Some(ref allow_list) = cfg.allow
        && !allow_list.is_empty()
    {
        return allow_list.iter().any(|pat| wildcard_matches(pat, raw_name));
    }
    true
}

pub fn mask_upstream_url(raw_url: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(raw_url) else {
        return raw_url.to_string();
    };
    if parsed.query().is_some() {
        parsed.set_query(Some("***"));
    }
    parsed.to_string()
}

pub struct UpstreamManager {
    states: Mutex<HashMap<String, UpstreamEntryState>>,
    routes: Mutex<HashMap<String, AggregatedToolRoute>>,
    generation: AtomicU64,
    logs: Arc<LogStore>,
}

impl UpstreamManager {
    pub fn new(logs: Arc<LogStore>) -> Arc<Self> {
        Arc::new(Self {
            states: Mutex::new(HashMap::new()),
            routes: Mutex::new(HashMap::new()),
            generation: AtomicU64::new(1),
            logs,
        })
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    fn build_client(url_str: &str, timeout_ms: u64) -> Result<reqwest::Client, String> {
        let is_loopback = url::Url::parse(url_str)
            .ok()
            .and_then(|u| u.host_str().map(String::from))
            .is_some_and(|h| {
                matches!(
                    h.to_ascii_lowercase().as_str(),
                    "127.0.0.1" | "localhost" | "[::1]" | "::1"
                )
            });

        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_millis(timeout_ms.max(1_000)));
        if is_loopback {
            builder = builder.no_proxy();
        }
        builder.build().map_err(|e| format!("创建上游 HTTP 客户端失败: {e}"))
    }

    pub fn snapshot(&self, config: &AppConfig) -> UpstreamsSnapshotView {
        let states_guard = self.states.lock().ok();
        let mut items = Vec::with_capacity(config.upstreams.len());

        for (id, ucfg) in &config.upstreams {
            let prefix = ucfg.prefix.clone().unwrap_or_else(|| id.clone());
            let (state_lbl, count, err) = if let Some(st) = states_guard.as_ref().and_then(|m| m.get(id)) {
                (
                    st.breaker.state_label(ucfg.enabled).to_string(),
                    if ucfg.enabled { st.cached_tools.len() } else { 0 },
                    st.breaker.last_error.clone(),
                )
            } else {
                (
                    if ucfg.enabled { "idle" } else { "disabled" }.to_string(),
                    0,
                    None,
                )
            };

            items.push(UpstreamItemView {
                id: id.clone(),
                url: mask_upstream_url(&ucfg.url),
                enabled: ucfg.enabled,
                transport: ucfg.transport.as_str().to_string(),
                prefix,
                state: state_lbl,
                tool_count: count,
                error: err,
            });
        }

        UpstreamsSnapshotView {
            servers: items.clone(),
            upstreams: items,
            media_limits: config.resolved_upstream_media(),
        }
    }

    pub fn cached_tool_schemas(&self) -> Vec<Value> {
        let Ok(guard) = self.routes.lock() else {
            return Vec::new();
        };
        let mut list: Vec<Value> = guard.values().map(|r| r.schema.clone()).collect();
        list.sort_by(|a, b| {
            let na = a.get("name").and_then(Value::as_str).unwrap_or("");
            let nb = b.get("name").and_then(Value::as_str).unwrap_or("");
            na.cmp(nb)
        });
        list
    }

    pub fn lookup_route(&self, tool_name: &str) -> Option<AggregatedToolRoute> {
        self.routes
            .lock()
            .ok()
            .and_then(|m| m.get(tool_name).cloned())
    }

    /// 刷新指定（或全部已启用）上游 MCP 的工具目录，返回工具列表是否发生变更。
    pub async fn refresh_tools(&self, config: &AppConfig, only_id: Option<&str>) -> bool {
        type UpstreamFetchResult = Result<(Option<String>, Vec<AggregatedToolRoute>), String>;
        self.generation.fetch_add(1, Ordering::Relaxed);
        let mut fetched_by_id: HashMap<String, UpstreamFetchResult> = HashMap::new();

        for (id, ucfg) in &config.upstreams {
            if let Some(filter) = only_id
                && id != filter
            {
                continue;
            }
            if !ucfg.enabled {
                continue;
            }
            let now = now_ms();
            let allow = {
                let mut guard = self.states.lock().unwrap_or_else(|e| e.into_inner());
                let entry = guard.entry(id.clone()).or_insert_with(|| UpstreamEntryState {
                    breaker: CircuitBreaker::default(),
                    session_id: None,
                    cached_tools: Vec::new(),
                });
                // 手动指定 only_id 刷新时重置熔断器立即探测
                if only_id.is_some() {
                    entry.breaker = CircuitBreaker::default();
                }
                entry.breaker.allow_request(now)
            };
            if !allow {
                continue;
            }

            let res = fetch_upstream_tools_http(id, ucfg, config.default_timeout_ms).await;
            fetched_by_id.insert(id.clone(), res);
        }

        let mut new_routes = HashMap::new();
        let now = now_ms();
        if let Ok(mut guard) = self.states.lock() {
            // 清理配置中已移除的上游状态
            guard.retain(|k, _| config.upstreams.contains_key(k));

            for (id, res) in fetched_by_id {
                let entry = guard.entry(id.clone()).or_insert_with(|| UpstreamEntryState {
                    breaker: CircuitBreaker::default(),
                    session_id: None,
                    cached_tools: Vec::new(),
                });
                match res {
                    Ok((sid, tools)) => {
                        entry.breaker.record_success();
                        entry.session_id = sid;
                        entry.cached_tools = tools;
                    }
                    Err(err) => {
                        self.logs.warn(
                            "upstream.refresh_err",
                            &[("id", json!(id)), ("err", json!(err))],
                        );
                        entry.breaker.record_failure(err, now);
                    }
                }
            }

            for (id, ucfg) in &config.upstreams {
                if !ucfg.enabled {
                    continue;
                }
                if let Some(st) = guard.get(id) {
                    for route in &st.cached_tools {
                        new_routes.insert(route.exposed_name.clone(), route.clone());
                    }
                }
            }
        }

        if let Ok(mut rguard) = self.routes.lock() {
            let mut prev_keys: Vec<String> = rguard.keys().cloned().collect();
            let mut next_keys: Vec<String> = new_routes.keys().cloned().collect();
            prev_keys.sort();
            next_keys.sort();
            let diff = prev_keys != next_keys;
            *rguard = new_routes;
            diff
        } else {
            false
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn call_upstream_tool(
        &self,
        config: &AppConfig,
        route: &AggregatedToolRoute,
        arguments: &Value,
        media_store: &MediaLinkStore,
        active_public_origin: Option<&str>,
    ) -> Value {
        let Some(ucfg) = config.upstreams.get(&route.upstream_id) else {
            return json!({
                "content": [{ "type": "text", "text": format!("上游 MCP \"{}\" 未配置", route.upstream_id) }],
                "isError": true
            });
        };
        if !ucfg.enabled {
            return json!({
                "content": [{ "type": "text", "text": format!("上游 MCP \"{}\" 已停用", route.upstream_id) }],
                "isError": true
            });
        }

        let now = now_ms();
        let existing_sid = {
            let mut guard = self.states.lock().unwrap_or_else(|e| e.into_inner());
            let st = guard
                .entry(route.upstream_id.clone())
                .or_insert_with(|| UpstreamEntryState {
                    breaker: CircuitBreaker::default(),
                    session_id: None,
                    cached_tools: Vec::new(),
                });
            if !st.breaker.allow_request(now) {
                return json!({
                    "content": [{
                        "type": "text",
                        "text": format!("上游 MCP \"{}\" 处于熔断冷却期（最近错误：{}）", route.upstream_id, st.breaker.last_error.as_deref().unwrap_or("连接失败"))
                    }],
                    "isError": true
                });
            }
            st.session_id.clone()
        };

        let timeout_ms = ucfg.timeout_ms.unwrap_or(config.default_timeout_ms);
        let raw_result = invoke_upstream_tool_http(
            ucfg,
            &route.original_name,
            arguments,
            existing_sid.as_deref(),
            timeout_ms,
        )
        .await;

        match raw_result {
            Ok((next_sid, res_val)) => {
                if let Ok(mut guard) = self.states.lock()
                    && let Some(st) = guard.get_mut(&route.upstream_id)
                {
                    st.breaker.record_success();
                    if next_sid.is_some() {
                        st.session_id = next_sid;
                    }
                }
                let limits = config.resolved_upstream_media();
                transform_upstream_tool_result(
                    res_val,
                    active_public_origin,
                    limits.resolved_max_image_bytes(),
                    limits.resolved_max_text_bytes(),
                    media_store,
                )
            }
            Err(err) => {
                if let Ok(mut guard) = self.states.lock()
                    && let Some(st) = guard.get_mut(&route.upstream_id)
                {
                    st.breaker.record_failure(err.clone(), now_ms());
                }
                json!({
                    "content": [{ "type": "text", "text": format!("调用上游工具 {} 失败: {err}", route.exposed_name) }],
                    "isError": true
                })
            }
        }
    }
}

async fn send_upstream_rpc(
    client: &reqwest::Client,
    ucfg: &UpstreamConfig,
    session_id: Option<&str>,
    body: &Value,
) -> Result<(Option<String>, Value), String> {
    let mut req = client
        .post(&ucfg.url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream");
    if let Some(sid) = session_id {
        req = req.header("Mcp-Session-Id", sid);
    }
    if let Some(ref hdrs) = ucfg.headers {
        for (k, v) in hdrs {
            req = req.header(k, v);
        }
    }
    let resp = req
        .json(body)
        .send()
        .await
        .map_err(|e| format!("上游请求失败: {e}"))?;

    if !resp.status().is_success() {
        let st = resp.status();
        let txt = resp.text().await.unwrap_or_default();
        return Err(format!("上游返回 HTTP {st}: {}", truncate_middle_utf8(&txt, 400)));
    }

    let returned_sid = resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let ctype = resp
        .headers()
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    let raw_text = resp
        .text()
        .await
        .map_err(|e| format!("读取上游响应失败: {e}"))?;

    if ctype.contains("text/event-stream") {
        // 解析 SSE 中的最后一个 JSON-RPC result/error data 帧
        let mut last_json: Option<Value> = None;
        for line in raw_text.lines() {
            if let Some(data) = line.strip_prefix("data:") {
                let trimmed = data.trim();
                if let Ok(v) = serde_json::from_str::<Value>(trimmed)
                    && (v.get("result").is_some() || v.get("error").is_some())
                {
                    last_json = Some(v);
                }
            }
        }
        let parsed = last_json.ok_or_else(|| "上游 SSE 响应中未找到有效的 JSON-RPC 消息".to_string())?;
        return Ok((returned_sid, parsed));
    }

    let parsed: Value = serde_json::from_str(&raw_text)
        .map_err(|e| format!("解析上游 JSON 失败: {e}"))?;
    Ok((returned_sid, parsed))
}

async fn send_upstream_notification(
    client: &reqwest::Client,
    ucfg: &UpstreamConfig,
    session_id: Option<&str>,
    method: &str,
) {
    let mut req = client
        .post(&ucfg.url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream");
    if let Some(sid) = session_id {
        req = req.header("Mcp-Session-Id", sid);
    }
    if let Some(ref hdrs) = ucfg.headers {
        for (k, v) in hdrs {
            req = req.header(k, v);
        }
    }
    let _ = req
        .json(&json!({
            "jsonrpc": "2.0",
            "method": method,
        }))
        .send()
        .await;
}

async fn fetch_upstream_tools_http(
    upstream_id: &str,
    ucfg: &UpstreamConfig,
    default_timeout_ms: u64,
) -> Result<(Option<String>, Vec<AggregatedToolRoute>), String> {
    let timeout_ms = ucfg.timeout_ms.unwrap_or(default_timeout_ms);
    let client = UpstreamManager::build_client(&ucfg.url, timeout_ms)?;

    let (sid, init_resp) = send_upstream_rpc(
        &client,
        ucfg,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "nexus-mcp-hub", "version": crate::config::VERSION }
            }
        }),
    )
    .await?;

    if let Some(err) = init_resp.get("error") {
        return Err(format!("initialize 报错: {err}"));
    }

    send_upstream_notification(&client, ucfg, sid.as_deref(), "notifications/initialized").await;

    let (_, list_resp) = send_upstream_rpc(
        &client,
        ucfg,
        sid.as_deref(),
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }),
    )
    .await?;

    let tools_arr = list_resp
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(Value::as_array)
        .ok_or_else(|| "上游 tools/list 未返回 tools 数组".to_string())?;

    let prefix = ucfg.prefix.clone().unwrap_or_else(|| upstream_id.to_string());
    let mut routes = Vec::new();
    for item in tools_arr {
        let Some(raw_name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        if !is_tool_allowed(ucfg, raw_name) {
            continue;
        }
        let exposed = format_aggregated_tool_name(&prefix, raw_name);
        // 严防上游空前缀工具遮蔽内置 11 工具
        if crate::tools::is_builtin_tool(&exposed) {
            continue;
        }
        let mut schema = item.clone();
        if let Some(obj) = schema.as_object_mut() {
            obj.insert("name".to_string(), json!(exposed));
            if let Some(ref hint) = ucfg.description_hint {
                let desc = obj
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                obj.insert(
                    "description".to_string(),
                    json!(format!("{desc} [{hint}]").trim()),
                );
            }
        }
        routes.push(AggregatedToolRoute {
            exposed_name: exposed,
            upstream_id: upstream_id.to_string(),
            original_name: raw_name.to_string(),
            schema,
        });
    }
    Ok((sid, routes))
}

async fn invoke_upstream_tool_http(
    ucfg: &UpstreamConfig,
    original_name: &str,
    arguments: &Value,
    existing_sid: Option<&str>,
    timeout_ms: u64,
) -> Result<(Option<String>, Value), String> {
    let client = UpstreamManager::build_client(&ucfg.url, timeout_ms)?;
    let mut sid = existing_sid.map(String::from);
    if sid.is_none() {
        let (new_sid, _) = send_upstream_rpc(
            &client,
            ucfg,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": { "name": "nexus-mcp-hub", "version": crate::config::VERSION }
                }
            }),
        )
        .await?;
        send_upstream_notification(&client, ucfg, new_sid.as_deref(), "notifications/initialized")
            .await;
        sid = new_sid;
    }

    let (returned_sid, rpc_resp) = send_upstream_rpc(
        &client,
        ucfg,
        sid.as_deref(),
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": original_name,
                "arguments": arguments
            }
        }),
    )
    .await?;

    if let Some(err) = rpc_resp.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("上游工具执行错误");
        return Err(msg.to_string());
    }
    let result = rpc_resp.get("result").cloned().unwrap_or_else(|| json!({}));
    Ok((returned_sid.or(sid), result))
}

/// 4 阶段转换上游工具结果：将内联 base64 光栅图像（PNG/JPEG/GIF/WebP）经魔数嗅探转为内存型 `/media/:token` 短链，并对超大文本截断保护上下文。
pub fn transform_upstream_tool_result(
    mut result: Value,
    active_public_origin: Option<&str>,
    max_image_bytes: usize,
    max_text_bytes: usize,
    media_store: &MediaLinkStore,
) -> Value {
    let Some(content_arr) = result.get_mut("content").and_then(Value::as_array_mut) else {
        return result;
    };

    let mut transformed = Vec::with_capacity(content_arr.len());
    for item in content_arr.drain(..) {
        let btype = item.get("type").and_then(Value::as_str).unwrap_or("");
        if btype == "image"
            && let Some(b64_data) = item.get("data").and_then(Value::as_str)
        {
            let clean_b64: String = b64_data.chars().filter(|c| !c.is_whitespace()).collect();
            if let Ok(raw_bytes) = base64::engine::general_purpose::STANDARD.decode(&clean_b64)
                && let Some(mime) = sniff_media_mime(&raw_bytes)
                && mime.starts_with("image/")
            {
                let size = raw_bytes.len();
                if size > max_image_bytes {
                    transformed.push(json!({
                        "type": "text",
                        "text": format!("[上游图片 {mime} ({size} 字节) 超出单图内存上限 ({max_image_bytes} 字节)，已省略]")
                    }));
                    continue;
                }
                if let Some(origin) = active_public_origin {
                    if let Some((tok, _)) = media_store.issue_buffer(Bytes::from(raw_bytes), mime.to_string()) {
                        let url = format!("{}/media/{tok}", origin.trim_end_matches('/'));
                        transformed.push(json!({
                            "type": "text",
                            "text": format!(
                                "[上游媒体 | {mime} | {size} B；临时媒体链 {MEDIA_LINK_TTL_SECONDS} 秒内有效，单次拉取即焚]\n临时媒体链：{url}\n请使用包含 Google-Agent 的合规 User-Agent 直接下载查看。"
                            )
                        }));
                        continue;
                    }
                    transformed.push(json!({
                        "type": "text",
                        "text": format!("[上游图片 | {mime} | {size} B] 临时媒体内存池已满，已省略内联图像。")
                    }));
                    continue;
                }
                // 本机直连 / stdio 模式（无公网入口）：保留在大小限制内的原生 image 内容块供本地客户端直接渲染
                transformed.push(item);
                continue;
            }
        }

        if btype == "text"
            && let Some(txt) = item.get("text").and_then(Value::as_str)
            && txt.len() > max_text_bytes
        {
            let capped = truncate_middle_utf8(txt, max_text_bytes);
            transformed.push(json!({
                "type": "text",
                "text": capped
            }));
            continue;
        }

        transformed.push(item);
    }

    *content_arr = transformed;
    result
}
