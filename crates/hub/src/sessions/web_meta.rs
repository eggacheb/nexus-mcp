//! 网页对话元数据清洗、`c_<16hex>` -> Gemini 网页链接自动合成与 MCP `_meta` 自动嗅探。

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MAX_WEB_URL_CHARS: usize = 512;
pub const MAX_WEB_CHAT_ID_CHARS: usize = 160;
pub const MAX_WEB_TITLE_CHARS: usize = 200;
pub const MAX_AGENT_ROLE_CHARS: usize = 80;
pub const MAX_PARENT_SID_CHARS: usize = 64;

pub(crate) const GEMINI_APP_PREFIX: &str = concat!("https:", "//gemini.google.com/app/");

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionWebMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_chat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_title_auto: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_subagent: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct WebSessionPatch {
    pub web_url: Option<Option<String>>,
    pub web_chat_id: Option<Option<String>>,
    pub web_provider: Option<Option<String>>,
    pub web_title: Option<Option<String>>,
    pub web_title_auto: Option<Option<bool>>,
    pub agent_role: Option<Option<String>>,
    pub is_subagent: Option<Option<bool>>,
    pub parent_session_id: Option<Option<String>>,
}

fn is_lower_hex_id(s: &str) -> bool {
    (16..=32).contains(&s.len()) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// 从 `c_0d6485bb52cf5321`、`/working_dir/c_0d6485bb52cf5321/...` 或 16 位十六进制短 ID 中提取 Gemini 对话十六进制 ID。
pub fn extract_gemini_chat_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("c_")
        && is_lower_hex_id(rest)
    {
        return Some(rest.to_string());
    }
    for seg in lower.split(['/', '\\']) {
        if let Some(rest) = seg.strip_prefix("c_")
            && is_lower_hex_id(rest)
        {
            return Some(rest.to_string());
        }
    }
    if lower.len() == 16 && lower.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Some(lower);
    }
    None
}

pub fn detect_provider_and_chat_id(host: &str, path: &str) -> (&'static str, Option<String>) {
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if host == "gemini.google.com" || host.ends_with(".gemini.google.com") {
        let cid = segs
            .iter()
            .position(|&s| s == "app")
            .and_then(|idx| segs.get(idx + 1))
            .or_else(|| {
                segs.iter()
                    .position(|&s| s == "gem")
                    .and_then(|idx| segs.get(idx + 2))
            })
            .map(|s| (*s).to_string());
        return ("gemini", cid);
    }
    if host == "chatgpt.com" || host == "chat.openai.com" {
        let cid = segs
            .iter()
            .position(|&s| s == "c")
            .and_then(|idx| segs.get(idx + 1))
            .map(|s| (*s).to_string());
        return ("chatgpt", cid);
    }
    if host == "claude.ai" || host.ends_with(".claude.ai") {
        let cid = segs
            .iter()
            .position(|&s| s == "chat")
            .and_then(|idx| segs.get(idx + 1))
            .map(|s| (*s).to_string());
        return ("claude", cid);
    }
    ("custom", None)
}

pub fn merge_web_session_meta(
    current: &SessionWebMeta,
    patch: Option<&WebSessionPatch>,
) -> Result<SessionWebMeta, String> {
    let Some(p) = patch else {
        return Ok(SessionWebMeta::default());
    };
    let mut next = current.clone();

    if let Some(sub_opt) = p.is_subagent {
        next.is_subagent = sub_opt;
    }

    if let Some(ref role_opt) = p.agent_role {
        match role_opt {
            None => next.agent_role = None,
            Some(raw) => {
                let cleaned: String = raw
                    .chars()
                    .map(|c| if matches!(c, '\r' | '\n' | '\t') { ' ' } else { c })
                    .collect::<String>()
                    .trim()
                    .chars()
                    .take(MAX_AGENT_ROLE_CHARS)
                    .collect();
                next.agent_role = (!cleaned.is_empty()).then_some(cleaned);
            }
        }
    }

    if let Some(ref parent_opt) = p.parent_session_id {
        match parent_opt {
            None => next.parent_session_id = None,
            Some(raw) if raw.trim().is_empty() => next.parent_session_id = None,
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.chars().count() > MAX_PARENT_SID_CHARS {
                    return Err(format!("父会话 ID 长度不能超过 {MAX_PARENT_SID_CHARS} 个字符"));
                }
                if trimmed.chars().any(char::is_whitespace) {
                    return Err("父会话 ID 不能包含空白字符".to_string());
                }
                next.parent_session_id = Some(trimmed.to_string());
            }
        }
    }

    let is_sub = next.is_subagent == Some(true)
        || next.parent_session_id.is_some()
        || (next.is_subagent != Some(false) && next.agent_role.is_some());
    let newly_marked_sub = is_sub
        && (p.is_subagent == Some(Some(true))
            || p.parent_session_id
                .as_ref()
                .is_some_and(|pr| pr.as_deref().is_some_and(|s| !s.trim().is_empty()))
            || (next.is_subagent != Some(false)
                && p.agent_role
                    .as_ref()
                    .is_some_and(|r| r.as_deref().is_some_and(|s| !s.trim().is_empty()))));
    // 若先前在未声明子代理身份前通过 _meta 误合成了顶层 Gemini app URL，一旦确认为子代理且未显式传 web_url 即自动清理
    if newly_marked_sub
        && p.web_url.is_none()
        && next
            .web_url
            .as_deref()
            .is_some_and(|u| u.starts_with(GEMINI_APP_PREFIX))
    {
        next.web_url = None;
    }

    if let Some(ref prov_opt) = p.web_provider {
        match prov_opt {
            None => next.web_provider = None,
            Some(raw) if raw.trim().is_empty() => next.web_provider = None,
            Some(raw) => {
                let lower = raw.trim().to_ascii_lowercase();
                if !matches!(lower.as_str(), "gemini" | "chatgpt" | "claude" | "custom") {
                    return Err(format!(
                        "不支持的 webProvider {raw:?}，仅允许 gemini、chatgpt、claude 或 custom"
                    ));
                }
                next.web_provider = Some(lower);
            }
        }
    }

    let explicit_url_cleared = matches!(p.web_url, Some(None))
        || matches!(p.web_url, Some(Some(ref s)) if s.trim().is_empty());

    if let Some(ref url_opt) = p.web_url {
        match url_opt {
            None => next.web_url = None,
            Some(raw) if raw.trim().is_empty() => next.web_url = None,
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.chars().count() > MAX_WEB_URL_CHARS {
                    return Err(format!("网页链接长度不能超过 {MAX_WEB_URL_CHARS} 个字符"));
                }
                if trimmed.chars().any(char::is_whitespace) {
                    return Err("网页链接不能包含空白字符".to_string());
                }
                let parsed = url::Url::parse(trimmed).map_err(|_| {
                    "网页链接格式无效，必须是以 http 或 https 开头的完整 URL".to_string()
                })?;
                if parsed.scheme() != "http" && parsed.scheme() != "https" {
                    return Err(format!("不支持的网页链接协议 \"{}:\"", parsed.scheme()));
                }
                if !parsed.username().is_empty() || parsed.password().is_some() {
                    return Err("网页链接禁止包含内嵌用户名或密码".to_string());
                }
                let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
                let (detected_prov, detected_id) = detect_provider_and_chat_id(&host, parsed.path());
                next.web_url = Some(trimmed.to_string());
                if p.web_provider.is_none() {
                    next.web_provider = Some(detected_prov.to_string());
                }
                if p.web_chat_id.is_none()
                    && let Some(cid) = detected_id
                {
                    next.web_chat_id = Some(cid);
                }
            }
        }
    }

    if let Some(ref cid_opt) = p.web_chat_id {
        match cid_opt {
            None => next.web_chat_id = None,
            Some(raw) if raw.trim().is_empty() => next.web_chat_id = None,
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.chars().count() > MAX_WEB_CHAT_ID_CHARS {
                    return Err(format!("网页会话 ID 长度不能超过 {MAX_WEB_CHAT_ID_CHARS} 个字符"));
                }
                let allow_gemini_auto = next
                    .web_provider
                    .as_deref()
                    .is_none_or(|pr| pr == "gemini" || pr == "custom");
                if allow_gemini_auto
                    && let Some(gemini_hex) = extract_gemini_chat_hex(trimmed)
                {
                    next.web_chat_id = Some(gemini_hex.clone());
                    if p.web_provider.is_none()
                        && next
                            .web_provider
                            .as_deref()
                            .is_none_or(|pr| pr == "gemini" || pr == "custom")
                    {
                        next.web_provider = Some("gemini".to_string());
                    }
                    // 主会话自动合成 https://gemini.google.com/app/<hex>（子代理不合成顶层链接；已有同 ID 的 /u/N/ 链接则保留）
                    if !is_sub && !explicit_url_cleared {
                        let already_matches = next
                            .web_url
                            .as_deref()
                            .is_some_and(|u| u.to_ascii_lowercase().contains(&gemini_hex));
                        if !already_matches && p.web_url.is_none() {
                            next.web_url = Some(format!("{GEMINI_APP_PREFIX}{gemini_hex}"));
                        }
                    }
                } else {
                    if trimmed
                        .chars()
                        .any(|c| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '\\'))
                    {
                        return Err("网页会话 ID 不能包含空白字符、斜杠或 URL 分隔符".to_string());
                    }
                    next.web_chat_id = Some(trimmed.to_string());
                    if next.web_provider.is_none() {
                        next.web_provider = Some("custom".to_string());
                    }
                }
            }
        }
    }

    if let Some(ref title_opt) = p.web_title {
        match title_opt {
            None => {
                next.web_title = None;
                next.web_title_auto = None;
            }
            Some(raw) => {
                let cleaned: String = raw
                    .chars()
                    .map(|c| if matches!(c, '\r' | '\n' | '\t') { ' ' } else { c })
                    .collect::<String>()
                    .trim()
                    .chars()
                    .take(MAX_WEB_TITLE_CHARS)
                    .collect();
                if !cleaned.is_empty() {
                    let is_auto_patch = p.web_title_auto == Some(Some(true));
                    if is_auto_patch {
                        if next.web_title.as_deref().is_none_or(|s| s.trim().is_empty()) {
                            next.web_title = Some(cleaned);
                            next.web_title_auto = Some(true);
                        }
                    } else {
                        next.web_title = Some(cleaned);
                        next.web_title_auto = None;
                    }
                }
            }
        }
    }

    Ok(next)
}

const MAX_AUTO_WEB_TITLE_CHARS: usize = 24;

fn truncate_chars_with_ellipsis(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = trimmed.chars().take(keep).collect();
    out.push('…');
    out
}

fn last_path_segment(raw: &str) -> String {
    let norm = raw.trim().replace('\\', "/");
    let trimmed = norm.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "." {
        return "沙箱根".to_string();
    }
    trimmed
        .rsplit('/')
        .find(|s| !s.is_empty())
        .unwrap_or(trimmed)
        .to_string()
}

/// 活通道 A：按首条真实工具调用自动生成简短可读的默认会话标题。
/// 严格执行「先脱敏、后截断」，绝不向 SQLite 写入任何明文凭据。
pub fn synthesize_auto_web_title(
    tool_name: &str,
    arguments: &Value,
    secrets: &[String],
) -> Option<String> {
    if tool_name == "target_bind" {
        return None;
    }
    let redact_plain = |s: &str| -> String {
        let r1 = nexus_executor::redact_command_summary(s);
        let r2 = nexus_executor::redact_text_with_secrets(&r1, secrets);
        r2.split_whitespace().collect::<Vec<_>>().join(" ")
    };

    let raw_title = match tool_name {
        "read" | "write" | "edit" => {
            let verb = match tool_name {
                "read" => "查看",
                "write" => "写入",
                _ => "编辑",
            };
            let path = arguments.get("path").and_then(Value::as_str).unwrap_or(".");
            let seg = redact_plain(&last_path_segment(path));
            format!("{verb} {seg}")
        }
        "grep" | "glob" => {
            let verb = if tool_name == "grep" { "搜索" } else { "查找" };
            let target = arguments
                .get("path")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(last_path_segment)
                .or_else(|| {
                    arguments
                        .get("pattern")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or_else(|| "沙箱根".to_string());
            let clean = redact_plain(&target);
            format!("{verb} {clean}")
        }
        "bash" | "job_start" => {
            let cmd = arguments.get("command").and_then(Value::as_str).unwrap_or("");
            let redacted = redact_plain(cmd);
            let head = redacted
                .split("&&")
                .next()
                .unwrap_or(&redacted)
                .split("||")
                .next()
                .unwrap_or(&redacted)
                .split([';', '|', '\n'])
                .next()
                .unwrap_or(&redacted)
                .trim();
            if head.is_empty() {
                "运行命令".to_string()
            } else {
                format!("运行 {head}")
            }
        }
        "file_transfer" => {
            let p = arguments
                .get("dst_path")
                .and_then(Value::as_str)
                .or_else(|| arguments.get("src_path").and_then(Value::as_str))
                .unwrap_or("文件");
            let seg = redact_plain(&last_path_segment(p));
            format!("传输 {seg}")
        }
        "job_output" => {
            let jid = arguments.get("job_id").and_then(Value::as_str).unwrap_or("后台任务");
            format!("查看 {}", redact_plain(jid))
        }
        "job_kill" => {
            let jid = arguments.get("job_id").and_then(Value::as_str).unwrap_or("后台任务");
            format!("终止 {}", redact_plain(jid))
        }
        other => format!("调用 {}", redact_plain(other)),
    };

    let final_title = truncate_chars_with_ellipsis(&raw_title, MAX_AUTO_WEB_TITLE_CHARS);
    (!final_title.is_empty()).then_some(final_title)
}

/// 从 JSON-RPC `params._meta`（协议扩展元数据）无感嗅探网页会话 ID、工作沙箱路径与子代理标记。
pub fn extract_rpc_meta_web_patch(params: &Value) -> Option<WebSessionPatch> {
    let meta = params.get("_meta")?.as_object()?;
    let mut patch = WebSessionPatch::default();
    let mut any = false;

    for key in ["webUrl", "web_url", "conversationUrl"] {
        if let Some(s) = meta.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            patch.web_url = Some(Some(s.to_string()));
            any = true;
            break;
        }
    }
    for key in ["webChatId", "web_chat_id", "conversationId", "conversation_id", "chatId", "workingDir", "working_dir"] {
        if let Some(s) = meta.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            if key.starts_with("working") {
                if let Some(hex) = extract_gemini_chat_hex(s) {
                    patch.web_chat_id = Some(Some(format!("c_{hex}")));
                    any = true;
                    break;
                }
            } else {
                patch.web_chat_id = Some(Some(s.to_string()));
                any = true;
                break;
            }
        }
    }
    for key in ["webTitle", "web_title", "conversationTitle"] {
        if let Some(s) = meta.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            patch.web_title = Some(Some(s.to_string()));
            any = true;
            break;
        }
    }
    for key in ["agentRole", "agent_role"] {
        if let Some(s) = meta.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            patch.agent_role = Some(Some(s.to_string()));
            any = true;
            break;
        }
    }
    for key in ["isSubagent", "is_subagent"] {
        if let Some(b) = meta.get(key).and_then(Value::as_bool) {
            patch.is_subagent = Some(Some(b));
            any = true;
            break;
        }
    }

    any.then_some(patch)
}

pub fn sanitize_persisted_web_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_WEB_URL_CHARS
        || trimmed.chars().any(char::is_whitespace)
    {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    Some(trimmed.to_string())
}

pub(crate) fn normalize_stored_gemini_hex(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    let stripped = lower.strip_prefix("c_").unwrap_or(&lower);
    is_lower_hex_id(stripped).then_some(stripped.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExplicitParentAnchor {
    /// 匹配主会话 `web_chat_id` 的 16..=32 位小写十六进制 ID（已剥离 `c_` 前缀）。
    WebChatHex(String),
    /// 匹配主会话 `session_id` 前缀的 8..=64 位非空白标识（已剥离 `sid:` 前缀）。
    SessionIdPrefix(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentTargetScope {
    pub parent_anchor: Option<ExplicitParentAnchor>,
    pub agent_role: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTargetHandle {
    pub base_target: String,
    pub subagent_scope: Option<SubagentTargetScope>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFileTransferTargets {
    pub src: Option<ParsedTargetHandle>,
    pub dst: Option<ParsedTargetHandle>,
    pub subagent_scope: Option<SubagentTargetScope>,
}

fn parse_subagent_scope_rhs(rhs: &str) -> Result<SubagentTargetScope, String> {
    if rhs.chars().any(char::is_control) {
        return Err("复合工作目标句柄的子代理范围包含非法控制字符".to_string());
    }
    let (parent_anchor, role_raw) = if let Some((prefix_part, after_slash)) = rhs.split_once('/') {
        if let Some(hex) = prefix_part.strip_prefix("c_")
            && is_lower_hex_id(hex)
        {
            (
                Some(ExplicitParentAnchor::WebChatHex(hex.to_string())),
                after_slash,
            )
        } else if let Some(sid_pfx) = prefix_part.strip_prefix("sid:")
            && (8..=MAX_PARENT_SID_CHARS).contains(&sid_pfx.chars().count())
            && !sid_pfx.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            (
                Some(ExplicitParentAnchor::SessionIdPrefix(sid_pfx.to_string())),
                after_slash,
            )
        } else {
            (None, rhs)
        }
    } else {
        (None, rhs)
    };

    let trimmed_role = role_raw.trim();
    if trimmed_role.is_empty() {
        return Err(
            "复合工作目标句柄的 # 后子代理角色名不能为空（格式应为 <target_id>#<角色名>）"
                .to_string(),
        );
    }
    let cleaned_role: String = trimmed_role
        .chars()
        .take(MAX_AGENT_ROLE_CHARS)
        .collect::<String>()
        .trim()
        .to_string();
    Ok(SubagentTargetScope {
        parent_anchor,
        agent_role: cleaned_role,
    })
}

/// 解析可选的目标参数（支持普通 `<target_id>` 或 `<base_target>#<subagent_scope>`）：
/// - `None` 或不含 `#` 且不含控制字符的纯空白串返回 `Ok(None)`（由调用方回退会话绑定）；
/// - 含任何控制字符（`\r`/`\n`/`\t` 等）、`#` 左侧基础目标为空或 `#` 右侧角色名为空时返回 `Err`。
pub fn parse_optional_target_arg(
    raw_opt: Option<&str>,
) -> Result<Option<ParsedTargetHandle>, String> {
    let Some(raw) = raw_opt else {
        return Ok(None);
    };
    if raw.chars().any(char::is_control) {
        return Err("工作目标参数包含非法控制字符".to_string());
    }
    if let Some((lhs, rhs)) = raw.split_once('#') {
        let base = lhs.trim();
        if base.is_empty() {
            return Err(
                "复合工作目标句柄缺少基础 target_id（格式应为 <target_id>#<角色名>）".to_string(),
            );
        }
        let scope = parse_subagent_scope_rhs(rhs)?;
        return Ok(Some(ParsedTargetHandle {
            base_target: base.to_string(),
            subagent_scope: Some(scope),
        }));
    }
    let base = raw.trim();
    if base.is_empty() {
        return Ok(None);
    }
    Ok(Some(ParsedTargetHandle {
        base_target: base.to_string(),
        subagent_scope: None,
    }))
}

/// `file_transfer` 双端（`src_target_id` / `dst_target_id`）复合句柄解析与一致性校验共用入口：
/// 当两端同时携带 `#<subagent_scope>` 且 `(parent_anchor, agent_role)` 不一致时统一返回 `Err`，
/// 供 `mcp.rs` `initial_tid`、`exec_file_transfer` 与 `history_db` 冷路径共用以防状态残留或误扫。
pub fn parse_file_transfer_target_handles(
    src_raw: Option<&str>,
    dst_raw: Option<&str>,
) -> Result<ParsedFileTransferTargets, String> {
    let src = parse_optional_target_arg(src_raw)?;
    let dst = parse_optional_target_arg(dst_raw)?;
    let src_scope = src.as_ref().and_then(|h| h.subagent_scope.as_ref());
    let dst_scope = dst.as_ref().and_then(|h| h.subagent_scope.as_ref());
    let subagent_scope = match (src_scope, dst_scope) {
        (Some(s), Some(d)) => {
            if s != d {
                return Err(
                    "file_transfer 的 src_target_id 与 dst_target_id 携带了不一致的子代理范围后缀（#<角色名>），请保持一致或仅在一端携带"
                        .to_string(),
                );
            }
            Some(d.clone())
        }
        (None, Some(d)) => Some(d.clone()),
        (Some(s), None) => Some(s.clone()),
        (None, None) => None,
    };
    Ok(ParsedFileTransferTargets {
        src,
        dst,
        subagent_scope,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_c_hex_and_working_dir_auto_synthesize_app_url() {
        for input in [
            "c_0d6485bb52cf5321",
            "/working_dir/c_0d6485bb52cf5321/artifacts/planner/task.md",
            "0d6485bb52cf5321",
        ] {
            let patch = WebSessionPatch {
                web_chat_id: Some(Some(input.to_string())),
                ..Default::default()
            };
            let merged = merge_web_session_meta(&SessionWebMeta::default(), Some(&patch)).unwrap();
            assert_eq!(merged.web_provider.as_deref(), Some("gemini"));
            assert_eq!(merged.web_chat_id.as_deref(), Some("0d6485bb52cf5321"));
            assert_eq!(
                merged.web_url.as_deref(),
                Some(concat!("https:", "//gemini.google.com/app/0d6485bb52cf5321"))
            );
        }

        // 子代理不应自动合成顶层 Gemini 对话 URL
        let sub_patch = WebSessionPatch {
            web_chat_id: Some(Some("c_6effdc81ab5a508d".to_string())),
            is_subagent: Some(Some(true)),
            ..Default::default()
        };
        let sub_merged =
            merge_web_session_meta(&SessionWebMeta::default(), Some(&sub_patch)).unwrap();
        assert_eq!(sub_merged.web_chat_id.as_deref(), Some("6effdc81ab5a508d"));
        assert_eq!(sub_merged.web_url, None);

        // 已有带账号路由前缀 /u/1/app/<id> 的同 ID 链接应保留不覆盖
        let custom_u = concat!("https:", "//gemini.google.com/u/1/app/0d6485bb52cf5321");
        let existing = SessionWebMeta {
            web_provider: Some("gemini".into()),
            web_chat_id: Some("0d6485bb52cf5321".into()),
            web_url: Some(custom_u.into()),
            ..Default::default()
        };
        let patch2 = WebSessionPatch {
            web_chat_id: Some(Some("c_0d6485bb52cf5321".into())),
            ..Default::default()
        };
        let merged2 = merge_web_session_meta(&existing, Some(&patch2)).unwrap();
        assert_eq!(merged2.web_url.as_deref(), Some(custom_u));

        // 显式声明 is_subagent: false 且无 parent_session_id 的主会话，即使带 agent_role 也允许自动合成直达链接
        let main_role_patch = WebSessionPatch {
            web_chat_id: Some(Some("/working_dir/c_0d6485bb52cf5321".to_string())),
            agent_role: Some(Some("蜂巢主控编排".to_string())),
            is_subagent: Some(Some(false)),
            ..Default::default()
        };
        let main_role_merged =
            merge_web_session_meta(&SessionWebMeta::default(), Some(&main_role_patch)).unwrap();
        assert_eq!(main_role_merged.is_subagent, Some(false));
        assert_eq!(main_role_merged.agent_role.as_deref(), Some("蜂巢主控编排"));
        assert_eq!(
            main_role_merged.web_url.as_deref(),
            Some(concat!("https:", "//gemini.google.com/app/0d6485bb52cf5321"))
        );

        // 若存在 parent_session_id，即使传了 is_subagent: false 仍按子代理禁令禁止自动合成顶层链接
        let child_role_patch = WebSessionPatch {
            web_chat_id: Some(Some("c_0d6485bb52cf5321".to_string())),
            agent_role: Some(Some("子任务执行".to_string())),
            is_subagent: Some(Some(false)),
            parent_session_id: Some(Some("orch-parent-1".to_string())),
            ..Default::default()
        };
        let child_role_merged =
            merge_web_session_meta(&SessionWebMeta::default(), Some(&child_role_patch)).unwrap();
        assert_eq!(child_role_merged.web_url, None);
    }
}
