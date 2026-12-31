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
    HalfOpen { in_flight: bool },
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
                    self.phase = BreakerPhase::HalfOpen { in_flight: true };
                    true
                } else {
                    false
                }
            }
            BreakerPhase::HalfOpen { in_flight: false } => {
                self.phase = BreakerPhase::HalfOpen { in_flight: true };
                true
            }
            BreakerPhase::HalfOpen { in_flight: true } => false,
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
        if self.failures >= BREAKER_THRESHOLD || matches!(self.phase, BreakerPhase::HalfOpen { .. })
        {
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
            BreakerPhase::HalfOpen { .. } => "half-open",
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
    pub header_keys: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deny: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamsSnapshotView {
    pub upstreams: Vec<UpstreamItemView>,
    pub servers: Vec<UpstreamItemView>,
    pub media_limits: UpstreamMediaConfig,
}

struct CachedUpstreamClient {
    url: String,
    timeout_ms: u64,
    client: reqwest::Client,
}

struct UpstreamEntryState {
    breaker: CircuitBreaker,
    session_id: Option<String>,
    cached_tools: Vec<AggregatedToolRoute>,
    client: Option<CachedUpstreamClient>,
}

impl UpstreamEntryState {
    fn new() -> Self {
        Self {
            breaker: CircuitBreaker::default(),
            session_id: None,
            cached_tools: Vec::new(),
            client: None,
        }
    }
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
    let short_hash = &format!("{:x}", hasher.finalize())[..6];
    let keep = MAX_AGGREGATED_TOOL_NAME_LEN - 7;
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
        return nexus_executor::redact_command_summary(raw_url);
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        let _ = parsed.set_username("***");
        let _ = parsed.set_password(None);
    }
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

struct HalfOpenProbeGuard<'a> {
    states: &'a Mutex<HashMap<String, UpstreamEntryState>>,
    upstream_id: String,
    active: bool,
}

impl<'a> HalfOpenProbeGuard<'a> {
    fn new(
        states: &'a Mutex<HashMap<String, UpstreamEntryState>>,
        upstream_id: String,
        active: bool,
    ) -> Self {
        Self {
            states,
            upstream_id,
            active,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for HalfOpenProbeGuard<'_> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut guard = self.states.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(st) = guard.get_mut(&self.upstream_id)
            && matches!(st.breaker.phase, BreakerPhase::HalfOpen { in_flight: true })
        {
            st.breaker.phase = BreakerPhase::HalfOpen { in_flight: false };
        }
    }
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

    fn get_or_build_client(
        &self,
        upstream_id: &str,
        url_str: &str,
        timeout_ms: u64,
    ) -> Result<reqwest::Client, String> {
        let mut guard = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard
            .entry(upstream_id.to_string())
            .or_insert_with(UpstreamEntryState::new);
        if let Some(ref cached) = entry.client
            && cached.url == url_str
            && cached.timeout_ms == timeout_ms
        {
            return Ok(cached.client.clone());
        }
        let client = Self::build_client(url_str, timeout_ms)?;
        entry.client = Some(CachedUpstreamClient {
            url: url_str.to_string(),
            timeout_ms,
            client: client.clone(),
        });
        Ok(client)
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

            let header_keys = ucfg
                .headers
                .as_ref()
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default();

            items.push(UpstreamItemView {
                id: id.clone(),
                url: mask_upstream_url(&ucfg.url),
                enabled: ucfg.enabled,
                transport: ucfg.transport.as_str().to_string(),
                prefix,
                state: state_lbl,
                tool_count: count,
                error: err,
                header_keys,
                timeout_ms: ucfg.timeout_ms,
                allow: ucfg.allow.clone(),
                deny: ucfg.deny.clone(),
                description_hint: ucfg.description_hint.clone(),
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
            let (allow, entered_half_open) = {
                let mut guard = self.states.lock().unwrap_or_else(|e| e.into_inner());
                let entry = guard.entry(id.clone()).or_insert_with(UpstreamEntryState::new);
                // 手动指定 only_id 刷新时重置熔断器立即探测
                if only_id.is_some() {
                    entry.breaker = CircuitBreaker::default();
                }
                let allowed = entry.breaker.allow_request(now);
                let half_open = allowed
                    && matches!(entry.breaker.phase, BreakerPhase::HalfOpen { in_flight: true });
                (allowed, half_open)
            };
            if !allow {
                continue;
            }
            let mut probe_guard =
                HalfOpenProbeGuard::new(&self.states, id.clone(), entered_half_open);

            let timeout_ms = ucfg.timeout_ms.unwrap_or(config.default_timeout_ms);
            let res = match self.get_or_build_client(id, &ucfg.url, timeout_ms) {
                Ok(client) => fetch_upstream_tools_http(&client, id, ucfg).await,
                Err(e) => Err(e),
            };
            probe_guard.disarm();
            fetched_by_id.insert(id.clone(), res);
        }

        let mut new_routes = HashMap::new();
        let now = now_ms();
        {
            let mut guard = self.states.lock().unwrap_or_else(|e| e.into_inner());
            // 清理配置中已移除的上游状态
            guard.retain(|k, _| config.upstreams.contains_key(k));

            for (id, res) in fetched_by_id {
                let entry = guard.entry(id.clone()).or_insert_with(UpstreamEntryState::new);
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
        let (existing_sid, entered_half_open) = {
            let mut guard = self.states.lock().unwrap_or_else(|e| e.into_inner());
            let st = guard
                .entry(route.upstream_id.clone())
                .or_insert_with(UpstreamEntryState::new);
            if !st.breaker.allow_request(now) {
                return json!({
                    "content": [{
                        "type": "text",
                        "text": format!("上游 MCP \"{}\" 处于熔断冷却期（最近错误：{}）", route.upstream_id, st.breaker.last_error.as_deref().unwrap_or("连接失败"))
                    }],
                    "isError": true
                });
            }
            let half_open =
                matches!(st.breaker.phase, BreakerPhase::HalfOpen { in_flight: true });
            (st.session_id.clone(), half_open)
        };
        let mut probe_guard =
            HalfOpenProbeGuard::new(&self.states, route.upstream_id.clone(), entered_half_open);

        let timeout_ms = ucfg.timeout_ms.unwrap_or(config.default_timeout_ms);
        let raw_result = match self.get_or_build_client(&route.upstream_id, &ucfg.url, timeout_ms) {
            Ok(client) => {
                invoke_upstream_tool_http(
                    &client,
                    ucfg,
                    &route.original_name,
                    arguments,
                    existing_sid.as_deref(),
                )
                .await
            }
            Err(e) => Err(e),
        };

        match raw_result {
            Ok((next_sid, res_val)) => {
                {
                    let mut guard = self.states.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(st) = guard.get_mut(&route.upstream_id) {
                        st.breaker.record_success();
                        if next_sid.is_some() {
                            st.session_id = next_sid;
                        }
                    }
                }
                probe_guard.disarm();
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
                {
                    let mut guard = self.states.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(st) = guard.get_mut(&route.upstream_id) {
                        st.breaker.record_failure(err.clone(), now_ms());
                    }
                }
                probe_guard.disarm();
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
    client: &reqwest::Client,
    upstream_id: &str,
    ucfg: &UpstreamConfig,
) -> Result<(Option<String>, Vec<AggregatedToolRoute>), String> {
    let (sid, init_resp) = send_upstream_rpc(
        client,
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

    send_upstream_notification(client, ucfg, sid.as_deref(), "notifications/initialized").await;

    let (_, list_resp) = send_upstream_rpc(
        client,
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
    client: &reqwest::Client,
    ucfg: &UpstreamConfig,
    original_name: &str,
    arguments: &Value,
    existing_sid: Option<&str>,
) -> Result<(Option<String>, Value), String> {
    let mut sid = existing_sid.map(String::from);
    if sid.is_none() {
        let (new_sid, _) = send_upstream_rpc(
            client,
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
        send_upstream_notification(client, ucfg, new_sid.as_deref(), "notifications/initialized")
            .await;
        sid = new_sid;
    }

    let (returned_sid, rpc_resp) = send_upstream_rpc(
        client,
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

/// 4 阶段转换上游工具结果：
/// 1. 内联 base64 光栅图像（PNG/JPEG/GIF/WebP）经魔数嗅探转为内存型 `/media/:token` 短链；
/// 2. 超大文本截断保护上下文；
/// 3. 返回 `structuredContent` 但 `content` 无文本时自动序列化双写进 `TextContent`；
/// 4. 存在活跃公网隧道时将相邻 `TextContent` 块以双换行合并（兼容云端 AI 单文本渲染）。
pub fn transform_upstream_tool_result(
    mut result: Value,
    active_public_origin: Option<&str>,
    max_image_bytes: usize,
    max_text_bytes: usize,
    media_store: &MediaLinkStore,
) -> Value {
    let structured_clone = result
        .get("structuredContent")
        .filter(|v| !v.is_null())
        .cloned();

    if result.get("content").and_then(Value::as_array).is_none() {
        if let Some(sc) = structured_clone
            && let Some(obj) = result.as_object_mut()
        {
            let serialized = serde_json::to_string(&sc).unwrap_or_default();
            let capped = if serialized.len() > max_text_bytes {
                truncate_middle_utf8(&serialized, max_text_bytes)
            } else {
                serialized
            };
            obj.insert(
                "content".to_string(),
                json!([{ "type": "text", "text": capped }]),
            );
        }
        return result;
    }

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

    // 阶段 3：若存在 structuredContent 但 content 中无非空文本块，自动序列化双写进 TextContent
    if let Some(sc) = structured_clone {
        let has_text = transformed.iter().any(|item| {
            item.get("type").and_then(Value::as_str) == Some("text")
                && item
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|t| !t.trim().is_empty())
        });
        if !has_text {
            let serialized = serde_json::to_string(&sc).unwrap_or_default();
            let capped = if serialized.len() > max_text_bytes {
                truncate_middle_utf8(&serialized, max_text_bytes)
            } else {
                serialized
            };
            transformed.push(json!({
                "type": "text",
                "text": capped
            }));
        }
    }

    // 阶段 4：存在活跃公网隧道时，将相邻 TextContent 块以双换行合并
    if active_public_origin.is_some() {
        let mut merged: Vec<Value> = Vec::with_capacity(transformed.len());
        for item in transformed {
            let is_text = item.get("type").and_then(Value::as_str) == Some("text");
            if is_text
                && let Some(next_txt) = item.get("text").and_then(Value::as_str)
                && let Some(last) = merged.last_mut()
                && last.get("type").and_then(Value::as_str) == Some("text")
                && let Some(prev_txt) = last.get("text").and_then(Value::as_str).map(String::from)
            {
                let combined = if prev_txt.is_empty() {
                    next_txt.to_string()
                } else if next_txt.is_empty() {
                    prev_txt
                } else {
                    format!("{prev_txt}\n\n{next_txt}")
                };
                if let Some(obj) = last.as_object_mut() {
                    obj.insert("text".to_string(), json!(combined));
                }
                continue;
            }
            merged.push(item);
        }
        *content_arr = merged;
    } else {
        *content_arr = transformed;
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::AtomicUsize;

    use axum::Router;
    use axum::extract::Json;
    use axum::routing::post;

    use crate::config::{
        UpstreamTransport, load_config_from_path, validate_upstream_headers,
        validate_upstream_media, validate_upstream_url,
    };

    #[test]
    fn format_aggregated_tool_name_uses_6_char_hash_and_48_char_limit() {
        let short = format_aggregated_tool_name("gh", "list_issues");
        assert_eq!(short, "gh__list_issues");

        let no_prefix = format_aggregated_tool_name("", "list_issues");
        assert_eq!(no_prefix, "list_issues");

        let long_name = format_aggregated_tool_name(
            "very_long_upstream_prefix_name",
            "extremely_verbose_remote_tool_identifier_name",
        );
        assert_eq!(long_name.len(), MAX_AGGREGATED_TOOL_NAME_LEN);
        let parts: Vec<&str> = long_name.rsplitn(2, '_').collect();
        assert_eq!(parts[0].len(), 6, "短哈希必须是 6 位十六进制: {long_name}");
        assert!(parts[0].chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(parts[1].len(), MAX_AGGREGATED_TOOL_NAME_LEN - 7);
    }

    #[test]
    fn upstream_shared_validators_enforce_adr0017_rules_and_skip_legacy_sse() {
        // URL 校验
        assert!(validate_upstream_url("https://mcp.example.com/mcp").is_ok());
        assert!(validate_upstream_url("http://127.0.0.1:9000/mcp").is_ok());
        assert!(validate_upstream_url("http://localhost:9000/mcp").is_ok());
        assert!(validate_upstream_url("http://[::1]:9000/mcp").is_ok());
        assert!(validate_upstream_url("http://example.com/mcp").is_err());
        assert!(validate_upstream_url("https://user:pass@mcp.example.com/mcp").is_err());
        assert!(validate_upstream_url("ftp://mcp.example.com/mcp").is_err());

        // Header 校验
        let mut ok_hdrs = BTreeMap::new();
        ok_hdrs.insert("Authorization".to_string(), "Bearer tok".to_string());
        assert!(validate_upstream_headers(&ok_hdrs).is_ok());

        for reserved in [
            "Host",
            "Content-Length",
            "Transfer-Encoding",
            "Connection",
            "Content-Type",
        ] {
            let mut bad = BTreeMap::new();
            bad.insert(reserved.to_string(), "override".to_string());
            assert!(
                validate_upstream_headers(&bad).is_err(),
                "应拒绝协议保留头 {reserved}"
            );
        }
        let mut ctrl = BTreeMap::new();
        ctrl.insert("X-Test".to_string(), "line1\r\nInjected: 1".to_string());
        assert!(validate_upstream_headers(&ctrl).is_err());

        // Media 预算区间校验
        assert!(validate_upstream_media(&UpstreamMediaConfig {
            max_image_mb: 20,
            max_total_mb: 128,
            max_text_kb: Some(64),
        })
        .is_ok());
        assert!(validate_upstream_media(&UpstreamMediaConfig {
            max_image_mb: 41,
            max_total_mb: 128,
            max_text_kb: Some(64),
        })
        .is_err());
        assert!(validate_upstream_media(&UpstreamMediaConfig {
            max_image_mb: 30,
            max_total_mb: 20,
            max_text_kb: Some(64),
        })
        .is_err());
        assert!(validate_upstream_media(&UpstreamMediaConfig {
            max_image_mb: 10,
            max_total_mb: 64,
            max_text_kb: Some(2),
        })
        .is_err());

        // 旧配置含 sse 上游时跳过而不阻断启动
        let tmp_dir = std::env::temp_dir().join(format!("nexus-up-sse-{}", now_ms()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let cfg_path = tmp_dir.join("config.json");
        std::fs::write(
            &cfg_path,
            serde_json::to_string_pretty(&json!({
                "root": tmp_dir.to_string_lossy(),
                "port": 18910,
                "panelPort": 18911,
                "token": "tok_test",
                "upstreams": {
                    "legacy_sse": {
                        "url": "https://old.example.com/sse",
                        "transport": "sse",
                        "enabled": true
                    },
                    "modern_http": {
                        "url": "https://new.example.com/mcp",
                        "transport": "streamable-http",
                        "prefix": ""
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let loaded = load_config_from_path(&cfg_path).expect("旧版 sse 上游不应阻断加载");
        assert!(!loaded.upstreams.contains_key("legacy_sse"));
        assert_eq!(
            loaded.upstreams.get("modern_http").and_then(|u| u.prefix.as_deref()),
            Some("")
        );
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn circuit_breaker_half_open_allows_only_single_probe_at_a_time() {
        let mut cb = CircuitBreaker::default();
        let t0 = 1_000_000;
        cb.record_failure("e1".into(), t0);
        cb.record_failure("e2".into(), t0 + 1);
        cb.record_failure("e3".into(), t0 + 2);
        assert_eq!(cb.state_label(true), "open");
        assert!(!cb.allow_request(t0 + 10_000));

        // 冷却期满：只放行第 1 个探测请求，第 2 个并发请求被拦
        let t_probe = t0 + BREAKER_COOLDOWN_MS + 10;
        assert!(cb.allow_request(t_probe));
        assert_eq!(cb.state_label(true), "half-open");
        assert!(!cb.allow_request(t_probe + 1), "HalfOpen 探测期间严禁放行第二个请求");

        // 探测失败立即退回 Open
        cb.record_failure("probe_err".into(), t_probe + 2);
        assert_eq!(cb.state_label(true), "open");

        // 再次冷却期满且探测成功 -> 恢复 Closed
        let t_probe2 = t_probe + BREAKER_COOLDOWN_MS + 10;
        assert!(cb.allow_request(t_probe2));
        cb.record_success();
        assert_eq!(cb.state_label(true), "ready");
        assert!(cb.allow_request(t_probe2 + 1));

        // 验证 HalfOpenProbeGuard 在异步取消/drop 时自动释放 in_flight 槽位，避免永久卡死
        let states = Mutex::new(HashMap::new());
        {
            let mut st = UpstreamEntryState::new();
            st.breaker.phase = BreakerPhase::HalfOpen { in_flight: true };
            states.lock().unwrap().insert("u1".to_string(), st);
        }
        {
            let _guard = HalfOpenProbeGuard::new(&states, "u1".to_string(), true);
            assert!(!states.lock().unwrap().get_mut("u1").unwrap().breaker.allow_request(t_probe2 + 2));
        }
        assert!(
            states.lock().unwrap().get_mut("u1").unwrap().breaker.allow_request(t_probe2 + 3),
            "Guard drop 后应允许下一次 HalfOpen 单探针"
        );
    }

    #[test]
    fn transform_upstream_result_dual_writes_structured_and_merges_adjacent_text() {
        let store = MediaLinkStore::new(4 * 1024 * 1024, 16 * 1024 * 1024);
        // structuredContent 无文本时自动双写进 content
        let raw = json!({
            "content": [],
            "structuredContent": { "status": "ok", "count": 42 }
        });
        let out = transform_upstream_tool_result(raw, None, 1024 * 1024, 65536, &store);
        let text = out["content"][0]["text"].as_str().unwrap_or("");
        assert!(text.contains("\"status\":\"ok\""));
        assert!(text.contains("42"));

        // 活跃公网隧道下相邻 TextContent 合并为双换行；无公网隧道保持拆分
        let multi = json!({
            "content": [
                { "type": "text", "text": "段落一" },
                { "type": "text", "text": "段落二" }
            ]
        });
        let local_out = transform_upstream_tool_result(multi.clone(), None, 1024 * 1024, 65536, &store);
        assert_eq!(local_out["content"].as_array().unwrap().len(), 2);

        let public_out = transform_upstream_tool_result(
            multi,
            Some("https://demo.trycloudflare.com"),
            1024 * 1024,
            65536,
            &store,
        );
        let arr = public_out["content"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["text"].as_str(), Some("段落一\n\n段落二"));
    }

    #[tokio::test]
    async fn mock_http_upstream_integration_covers_no_prefix_client_reuse_and_dual_write() {
        let call_hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = call_hits.clone();
        let app = Router::new().route(
            "/mcp",
            post(move |Json(payload): Json<Value>| {
                let hits = hits_clone.clone();
                async move {
                    let method = payload.get("method").and_then(Value::as_str).unwrap_or("");
                    let id = payload.get("id").cloned().unwrap_or(json!(1));
                    let body = match method {
                        "initialize" => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "protocolVersion": "2025-03-26",
                                "capabilities": {},
                                "serverInfo": { "name": "mock-up", "version": "1.0.0" }
                            }
                        }),
                        "tools/list" => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "tools": [
                                    { "name": "ping_upstream", "description": "Mock ping", "inputSchema": { "type": "object" } },
                                    { "name": "read", "description": "Builtin collision test", "inputSchema": { "type": "object" } }
                                ]
                            }
                        }),
                        "tools/call" => {
                            hits.fetch_add(1, Ordering::Relaxed);
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "content": [],
                                    "structuredContent": { "pong": true }
                                }
                            })
                        }
                        _ => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                    };
                    (
                        [(http::header::HeaderName::from_static("mcp-session-id"), "mock-sid-1")],
                        Json(body),
                    )
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let logs = Arc::new(LogStore::new(crate::config::LogLevel::Warn, None, Vec::new()));
        let mgr = UpstreamManager::new(logs);
        let mut cfg = AppConfig {
            root: std::env::temp_dir().to_string_lossy().into_owned(),
            transport: "http".to_string(),
            port: 18920,
            panel_port: 18921,
            token: "tok".to_string(),
            remote_admin_token: None,
            admin_username: None,
            admin_password_hash: None,
            shell: "auto".to_string(),
            max_output_bytes: 65536,
            default_timeout_ms: 5000,
            log_level: crate::config::LogLevel::Warn,
            ingress_mode: crate::config::IngressMode::Any,
            tool_annotation_mode: crate::config::ToolAnnotationMode::Balanced,
            command_policy: nexus_executor::CommandPolicySpec::default(),
            history_retention_days: Some(7),
            log_retention_days: Some(7),
            auto_archive_idle_hours: Some(24),
            tunnel_url: None,
            tailscale_url: None,
            tunnel_mode: None,
            tunnel: None,
            relay: None,
            upstreams: BTreeMap::new(),
            upstream_media: None,
            targets: BTreeMap::new(),
            allowed_paths: Vec::new(),
            require_target_binding: None,
            disable_local_executor: None,
            disable_node_dist: None,
            trusted_proxies: Vec::new(),
            lan_discovery: None,
            public_url: None,
            local_auto_allow_non_sensitive: true,
            nodes: BTreeMap::new(),
        };
        cfg.upstreams.insert(
            "demo".to_string(),
            UpstreamConfig {
                url: format!("http://{addr}/mcp"),
                enabled: true,
                transport: UpstreamTransport::StreamableHttp,
                headers: None,
                timeout_ms: Some(3000),
                prefix: Some(String::new()),
                description_hint: None,
                allow: None,
                deny: None,
            },
        );

        let changed = mgr.refresh_tools(&cfg, None).await;
        assert!(changed);
        // 免前缀暴露 ping_upstream，同时保护内置工具 read 不被遮蔽
        let route = mgr
            .lookup_route("ping_upstream")
            .expect("prefix=\"\" 应直接暴露 ping_upstream");
        assert!(mgr.lookup_route("read").is_none(), "免前缀不得遮蔽内置工具 read");

        // 复用单一 reqwest::Client 实例并触发 structuredContent 双写
        let store = MediaLinkStore::new(4 * 1024 * 1024, 16 * 1024 * 1024);
        let res1 = mgr
            .call_upstream_tool(&cfg, &route, &json!({}), &store, Some("https://pub.example.com"))
            .await;
        let res2 = mgr
            .call_upstream_tool(&cfg, &route, &json!({}), &store, None)
            .await;
        assert_eq!(call_hits.load(Ordering::Relaxed), 2);
        assert!(res1["content"][0]["text"].as_str().unwrap_or("").contains("\"pong\":true"));
        assert!(res2["content"][0]["text"].as_str().unwrap_or("").contains("\"pong\":true"));

        // 确认 states 中已缓存 client 实例
        let has_cached_client = mgr
            .states
            .lock()
            .unwrap()
            .get("demo")
            .and_then(|s| s.client.as_ref())
            .is_some();
        assert!(has_cached_client);

        server_task.abort();
    }
}
