//! MCP 内置工具集（10 个既有核心工具 + `file_transfer` 跨节点零落盘流式对拷工具）。
//! 严格保持与既有工具 JSON Schema、未知参数拦截、`allowedPaths` 外部授权与中文输出话术 100% 字符级一致。

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use nexus_executor::{PathGrant, truncate_middle_utf8};
use serde_json::{Map, Value, json};

use crate::config::{
    AppConfig, configured_shell_label, get_runtime_identity, host_os_label, resolve_shell_spec,
};
use crate::log_store::LogStore;
use crate::media::{MEDIA_LINK_TTL_SECONDS, MediaLinkStore};
use crate::router::{ExecutorRouter, FileTransferSpec, split_namespaced_job_id};
use crate::sessions::{SessionWebMeta, WebSessionPatch, merge_web_session_meta};

const DEFAULT_READ_FILE_LIMIT: u64 = 2_000;
const DEFAULT_READ_DIR_LIMIT: u64 = 200;
const MAX_READ_LIMIT: u64 = 2_000;
const MIN_BASH_TIMEOUT_MS: u64 = 1_000;
const MAX_BASH_TIMEOUT_MS: u64 = 600_000;
const MAX_GREP_CONTEXT: u64 = 10;
const DEFAULT_SEARCH_LIMIT: u64 = 100;
const MAX_SEARCH_LIMIT: u64 = 1_000;
const MAX_JOB_WAIT_MS: u64 = 30_000;
const DEFAULT_JOB_WAIT_MS: u64 = 5_000;

pub const TOOL_SUMMARY: &[(&str, &str)] = &[
    ("read", "读文本、位图/PDF 或列目录"),
    ("write", "覆盖写文件，自动建父目录"),
    ("edit", "按上下文替换文件片段"),
    ("bash", "在沙箱里跑命令"),
    ("glob", "按通配符找文件"),
    ("grep", "按正则搜内容"),
    ("job_start", "起后台长任务"),
    ("job_output", "读后台任务输出"),
    ("job_kill", "结束后台任务"),
    ("target_bind", "查看、切换或清除当前会话的工作目标"),
    ("file_transfer", "跨节点或跨项目流式复制文件并校验 SHA-256"),
];

pub trait SessionBindingContext: Send + Sync {
    fn session_id(&self) -> Option<String>;
    fn get_target(&self) -> Option<String>;
    fn set_target(&self, target_id: Option<String>);
    fn get_meta(&self) -> SessionWebMeta;
    fn set_meta(&self, patch: Option<&WebSessionPatch>) -> Result<(), String>;
}

pub struct BuiltinToolsEnv<'a> {
    pub config: &'a AppConfig,
    pub router: &'a Arc<ExecutorRouter>,
    pub media_store: &'a MediaLinkStore,
    pub active_public_origin: Option<String>,
    pub logs: &'a LogStore,
    pub session: &'a dyn SessionBindingContext,
}

#[derive(Debug, Clone)]
struct ResolvedTarget {
    root: String,
    target_id: Option<String>,
    node_id: String,
    scope: String,
}

fn ok_result(text: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": text.into() }]
    })
}

fn fail_result(message: impl Into<String>) -> Value {
    let raw = message.into();
    let bounded = truncate_middle_utf8(&raw, 4_096);
    json!({
        "content": [{ "type": "text", "text": bounded }],
        "isError": true
    })
}

fn format_elapsed_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1_000.0)
    }
}

fn format_binary_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let kib = bytes as f64 / 1024.0;
    if kib < 1024.0 {
        let rounded = if kib < 10.0 {
            (kib * 10.0).round() / 10.0
        } else {
            kib.round()
        };
        if rounded < 1024.0 {
            return if kib < 10.0 {
                format!("{rounded:.1} KiB")
            } else {
                format!("{} KiB", rounded as u64)
            };
        }
    }
    let mib = bytes as f64 / (1024.0 * 1024.0);
    if mib < 10.0 {
        format!("{mib:.2} MiB")
    } else {
        format!("{mib:.1} MiB")
    }
}

fn has_regex_meta(pat: &str) -> bool {
    pat.chars().any(|c| {
        matches!(
            c,
            '(' | ')' | '[' | ']' | '{' | '}' | '.' | '$' | '^' | '+' | '*' | '?' | '\\' | '|'
        )
    })
}

fn strip_win_verbatim_prefix(raw: &str) -> String {
    let t = raw.trim();
    if let Some(unc) = t
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| t.strip_prefix("//?/UNC/"))
    {
        return format!(r"\\{unc}");
    }
    if let Some(rest) = t.strip_prefix(r"\\?\").or_else(|| t.strip_prefix("//?/")) {
        return rest.to_string();
    }
    t.to_string()
}

/// 校验工具入参路径：拒绝空路径与易引发歧义的 Windows 盘符相对路径（如 `C:foo`）。
fn validate_tool_path_input(raw: &str) -> Result<String, String> {
    let cleaned = strip_win_verbatim_prefix(raw);
    if cleaned.is_empty() {
        return Err("路径参数不能为空（若指代当前工作目标根目录请传 \".\"）".to_string());
    }
    let b = cleaned.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        if b.len() == 2 {
            return Ok(format!("{cleaned}/"));
        }
        if b[2] != b'/' && b[2] != b'\\' {
            return Err(format!(
                "不支持 Windows 盘符相对路径 {raw:?}，请改用完整绝对路径（如 \"{}:/{}\"）",
                cleaned[..1].to_ascii_uppercase(),
                &cleaned[2..]
            ));
        }
    }
    Ok(cleaned)
}

fn is_cross_os_absolute(p: &str) -> bool {
    let trimmed = p.trim();
    if trimmed.starts_with('/') || trimmed.starts_with("\\\\") || trimmed.starts_with("//") {
        return true;
    }
    let b = trimmed.as_bytes();
    b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b[2] == b'/' || b[2] == b'\\')
}

fn is_windows_style_root(root: &str) -> bool {
    let b = root.trim().as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
        || root.starts_with("\\\\")
        || root.starts_with("//")
}

/// 跨操作系统词法路径归一化（兼容 Windows 主控调度 Linux/macOS 节点，或 Linux 主控调度 Windows 节点）。
fn lexical_resolve_cross_os(base_root: &str, input: &str) -> String {
    let clean_base = strip_win_verbatim_prefix(base_root);
    let clean_input = strip_win_verbatim_prefix(input);
    let win_style = is_windows_style_root(&clean_base) || is_windows_style_root(&clean_input);
    let combined = if is_cross_os_absolute(&clean_input) {
        clean_input.replace('\\', "/")
    } else {
        let r = clean_base.replace('\\', "/");
        let r_clean = r.trim_end_matches('/');
        let i_clean = clean_input.replace('\\', "/");
        if i_clean.is_empty() || i_clean == "." {
            if r_clean.is_empty() {
                "/".to_string()
            } else if win_style && r_clean.len() == 2 && r_clean.ends_with(':') {
                format!("{r_clean}/")
            } else {
                r_clean.to_string()
            }
        } else {
            format!("{r_clean}/{i_clean}")
        }
    };

    let (prefix, rest) = if win_style {
        let b = combined.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            (combined[..2].to_string(), combined[2..].trim_start_matches('/'))
        } else if let Some(unc) = combined.strip_prefix("//") {
            ("//".to_string(), unc)
        } else {
            (String::new(), combined.as_str())
        }
    } else if let Some(unix_rest) = combined.strip_prefix('/') {
        ("/".to_string(), unix_rest)
    } else {
        (String::new(), combined.as_str())
    };

    let mut stack: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if stack.pop().is_none() {
                // 越过根的 `..` 保留在尾部交由节点侧 Rust 沙箱权威报错
                stack.push("..");
            }
        } else {
            stack.push(seg);
        }
    }

    let joined = stack.join("/");
    let slash_out = if prefix == "/" {
        format!("/{joined}")
    } else if prefix.ends_with(':') {
        if joined.is_empty() {
            format!("{prefix}/")
        } else {
            format!("{prefix}/{joined}")
        }
    } else if prefix == "//" {
        format!("//{joined}")
    } else {
        joined
    };

    if win_style && base_root.contains('\\') {
        slash_out.replace('/', "\\")
    } else {
        slash_out
    }
}

fn is_lexically_within(root: &str, target: &str, case_insensitive: bool) -> bool {
    let norm = |s: &str| {
        let slash = s.trim().replace('\\', "/");
        let trimmed = if slash.len() > 1 {
            slash.trim_end_matches('/').to_string()
        } else {
            slash
        };
        if case_insensitive {
            trimmed.to_lowercase()
        } else {
            trimmed
        }
    };
    let r = norm(root);
    let t = norm(target);
    if r.is_empty() || t.is_empty() {
        return false;
    }
    if r == "/" {
        return t.starts_with('/');
    }
    t == r || (t.starts_with(&r) && t[r.len()..].starts_with('/'))
}

fn display_rel_path(root: &str, target: &str) -> String {
    let fold = is_windows_style_root(root) || cfg!(target_os = "macos");
    let r_slash = strip_win_verbatim_prefix(root).replace('\\', "/");
    let t_slash = strip_win_verbatim_prefix(target).replace('\\', "/");

    let r_is_abs = r_slash.starts_with('/');
    let t_is_abs = t_slash.starts_with('/');
    if r_is_abs != t_is_abs {
        return t_slash;
    }

    let r_segs: Vec<&str> = r_slash.split('/').filter(|s| !s.is_empty()).collect();
    let t_segs: Vec<&str> = t_slash.split('/').filter(|s| !s.is_empty()).collect();

    if t_segs.len() < r_segs.len() {
        return t_slash;
    }

    let seg_eq = |a: &str, b: &str| -> bool {
        if fold {
            a.to_lowercase() == b.to_lowercase()
        } else {
            a == b
        }
    };

    if !r_segs.iter().zip(t_segs.iter()).all(|(a, b)| seg_eq(a, b)) {
        return t_slash;
    }

    if t_segs.len() == r_segs.len() {
        ".".to_string()
    } else {
        t_segs[r_segs.len()..].join("/")
    }
}

fn resolve_access_root(
    base_root: &str,
    abs_path: &str,
    node_id: &str,
    allowed_paths: &[PathGrant],
    write_required: bool,
) -> Result<String, String> {
    let fold = is_windows_style_root(base_root) || cfg!(target_os = "macos");
    if is_lexically_within(base_root, abs_path, fold) {
        return Ok(base_root.to_string());
    }
    // config.allowedPaths 是本机主控外部授权目录白名单
    if node_id == "local" {
        let mut best: Option<&PathGrant> = None;
        for grant in allowed_paths {
            if is_lexically_within(&grant.path, abs_path, fold)
                && best.is_none_or(|b| grant.path.len() > b.path.len())
            {
                best = Some(grant);
            }
        }
        if let Some(matched) = best {
            if write_required && matched.readonly {
                return Err(format!(
                    "外部授权目录 \"{}\" 为只读模式，禁止写入或执行命令；如需修改请在面板取消只读勾选。",
                    matched.path
                ));
            }
            return Ok(matched.path.clone());
        }
    }
    Ok(base_root.to_string())
}

fn resolve_execution_target(
    config: &AppConfig,
    session: &dyn SessionBindingContext,
    explicit_target_id: Option<&str>,
) -> Result<ResolvedTarget, String> {
    let explicit = explicit_target_id.map(str::trim).filter(|s| !s.is_empty());
    let bound = session.get_target();
    let bound_ref = bound.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let chosen = explicit.or(bound_ref);

    if let Some(tid) = chosen {
        let Some(target) = config.targets.get(tid) else {
            let avail: Vec<String> = config.targets.keys().cloned().collect();
            let avail_text = if avail.is_empty() {
                "当前未配置任何目标（config.targets 为空）".to_string()
            } else {
                format!("当前可用目标：{}", avail.join("、"))
            };
            return Err(format!(
                "工作目标 \"{tid}\" 不存在。{avail_text}；请使用 target_bind 切换或清除绑定，或检查 target_id 参数。"
            ));
        };
        return Ok(ResolvedTarget {
            root: target.path.clone(),
            target_id: Some(target.id.clone()),
            node_id: target.node_id.clone(),
            scope: target.id.clone(),
        });
    }

    if config.require_target_binding == Some(true) {
        let avail: Vec<String> = config.targets.keys().cloned().collect();
        let avail_text = if avail.is_empty() {
            "当前尚未配置任何目标，请先在面板或 config.json 中添加目标。".to_string()
        } else {
            format!("当前可用目标：{}。", avail.join("、"))
        };
        return Err(format!(
            "当前服务已开启强制目标绑定（requireTargetBinding），请先调用 target_bind 绑定工作目标，或在工具参数中显式传入 target_id。{avail_text}"
        ));
    }

    Ok(ResolvedTarget {
        root: config.root.clone(),
        target_id: None,
        node_id: "local".to_string(),
        scope: config.root.clone(),
    })
}

fn format_targets_list(config: &AppConfig) -> String {
    if config.targets.is_empty() {
        return "可用目标：无（尚未在 config.json 或面板中配置 targets）".to_string();
    }
    let lines: Vec<String> = config
        .targets
        .values()
        .map(|t| {
            let label_part = t
                .label
                .as_ref()
                .map(|l| format!(" ({l})"))
                .unwrap_or_default();
            let node_part = if t.node_id != "local" {
                format!(" [节点: {}]", t.node_id)
            } else {
                String::new()
            };
            format!("- {}{label_part}: {}{node_part}", t.id, t.path)
        })
        .collect();
    format!("可用目标（共 {} 个）：\n{}", lines.len(), lines.join("\n"))
}

fn format_web_meta_lines(meta: &SessionWebMeta) -> Vec<String> {
    let mut lines = Vec::new();
    if meta.agent_role.is_some() || meta.is_subagent == Some(true) {
        let role = meta.agent_role.as_deref().unwrap_or("子代理");
        let kind_tag = if meta.is_subagent == Some(true) && meta.agent_role.is_some() {
            "（子代理）"
        } else {
            ""
        };
        lines.push(format!("代理角色：{role}{kind_tag}"));
    }
    let mut parts = Vec::new();
    if let Some(ref p) = meta.web_provider {
        parts.push(p.as_str());
    }
    if let Some(ref c) = meta.web_chat_id {
        parts.push(c.as_str());
    }
    if let Some(ref t) = meta.web_title {
        parts.push(t.as_str());
    }
    if !parts.is_empty() {
        lines.push(format!("网页对话：{}", parts.join(" · ")));
    }
    if let Some(ref u) = meta.web_url {
        lines.push(format!("直达链接：{u}"));
    }
    lines
}

fn check_allowed_keys(args: &Map<String, Value>, allowed: &[&str]) -> Result<(), String> {
    let mut unknown = Vec::new();
    for k in args.keys() {
        if !allowed.contains(&k.as_str()) {
            unknown.push(k.as_str());
        }
    }
    if unknown.is_empty() {
        Ok(())
    } else {
        Err(format!("包含未识别的参数键名：{}", unknown.join(", ")))
    }
}

fn req_str<'a>(args: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("缺少必填字符串参数: {key}"))
}

fn opt_str<'a>(args: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(format!("参数 {key} 必须是字符串")),
    }
}

fn opt_bool(args: &Map<String, Value>, key: &str) -> Result<Option<bool>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(format!("参数 {key} 必须是布尔值")),
    }
}

fn opt_i64(args: &Map<String, Value>, key: &str) -> Result<Option<i64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .ok_or_else(|| format!("参数 {key} 必须是整数"))
            .map(Some),
    }
}

fn opt_u64_range(
    args: &Map<String, Value>,
    key: &str,
    min: u64,
    max: u64,
) -> Result<Option<u64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v
                .as_u64()
                .ok_or_else(|| format!("参数 {key} 必须是 {min}-{max} 的整数"))?;
            if n < min || n > max {
                return Err(format!("参数 {key} 超出范围（允许 {min}-{max}，收到 {n}）"));
            }
            Ok(Some(n))
        }
    }
}

/// 生成全部 11 个内置工具的 MCP `tools/list` 描述清单。
pub fn builtin_tool_definitions(config: &AppConfig) -> Vec<Value> {
    let shell_label = configured_shell_label(&config.shell);
    let os_label = host_os_label();
    let env_suffix = format!("（沙箱根：{}｜系统：{os_label}｜Shell：{shell_label}）", config.root);
    let default_timeout_sec = (config.default_timeout_ms as f64 / 1000.0).round() as u64;

    let read_only_ann = json!({
        "readOnlyHint": true,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false
    });
    let write_ann = json!({
        "readOnlyHint": false,
        "destructiveHint": true,
        "idempotentHint": false,
        "openWorldHint": false
    });
    let edit_ann = json!({
        "readOnlyHint": false,
        "destructiveHint": false,
        "idempotentHint": false,
        "openWorldHint": false
    });
    let exec_ann = json!({
        "readOnlyHint": false,
        "destructiveHint": true,
        "idempotentHint": false,
        "openWorldHint": true
    });
    let kill_ann = json!({
        "readOnlyHint": false,
        "destructiveHint": true,
        "idempotentHint": true,
        "openWorldHint": false
    });
    let bind_ann = json!({
        "readOnlyHint": false,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false
    });
    let target_id_prop = json!({
        "type": "string",
        "description": "可选工作目标 ID（临时覆盖当前会话绑定，省略则沿用会话绑定或默认沙箱根）"
    });

    vec![
        json!({
            "name": "read",
            "title": "Read file or directory",
            "description": format!("读取文本文件（带行号，行号前缀非文件内容）、常见位图或 PDF（PNG / JPEG / WebP / GIF / PDF，通过临时媒体链下载）或列出目录直属子项（目录优先带 /，包含隐藏与 gitignore 条目）；大文件建议先用 grep 定位，支持 offset 与 limit 分页，列沙箱根传当前目录{env_suffix}。"),
            "annotations": read_only_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "description": "文件或目录路径，可传相对沙箱根路径或绝对路径（列沙箱根传 \".\"）" },
                    "offset": { "type": "integer", "description": "起始行号或目录项序号（省略则从第 1 项开始；仅文件支持负数从末尾倒数，如 -50）" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_READ_LIMIT, "description": format!("最多读取多少行或目录项（省略则文件默认 {DEFAULT_READ_FILE_LIMIT}、目录默认 {DEFAULT_READ_DIR_LIMIT}，上限 {MAX_READ_LIMIT}）") },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "write",
            "title": "Write file",
            "description": "把内容整体写入文件并覆盖原文件（沙箱内缺失的父目录会自动创建），仅用于新建或整文件重写，局部修改请改用 edit。",
            "annotations": write_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["path", "content"],
                "properties": {
                    "path": { "type": "string", "description": "文件路径，可传相对沙箱根路径或绝对路径" },
                    "content": { "type": "string", "description": "完整文件内容" },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "edit",
            "title": "Edit file",
            "description": "按上下文精确替换文件片段，old_string 必须在文件内唯一（否则失败并返回 isError: true），这是修改代码的默认方式；old_string 与 new_string 勿带 read 行号前缀，换行统一写 \\n（自动保留原文件行尾）。",
            "annotations": edit_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["path", "old_string", "new_string"],
                "properties": {
                    "path": { "type": "string", "description": "文件路径，可传相对沙箱根路径或绝对路径" },
                    "old_string": { "type": "string", "description": "要被替换的原文，必须唯一且勿包含 read 行号前缀" },
                    "new_string": { "type": "string", "description": "替换后的内容，勿包含 read 行号前缀，换行统一写 \\n" },
                    "replace_all": { "type": "boolean", "description": "为 true 时替换全部匹配（省略则默认 false，仅允许唯一匹配）" },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "bash",
            "title": "Run command",
            "description": format!("在沙箱内执行命令并返回输出与退出码，命令提前结束会立刻返回；普通命令省略 timeout_ms 即可（默认 {default_timeout_sec} 秒超时自动转入后台任务并返回 job_id，传 kill_on_timeout: true 改为超时直接终止），输出已自动截断与落盘，不必手写 | head 或 | tail，长任务也可直接用 job_start{env_suffix}。"),
            "annotations": exec_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["command"],
                "properties": {
                    "command": { "type": "string", "description": "要执行的命令" },
                    "cwd": { "type": "string", "description": "执行目录（省略则默认沙箱根）" },
                    "timeout_ms": { "type": "integer", "minimum": MIN_BASH_TIMEOUT_MS, "maximum": MAX_BASH_TIMEOUT_MS, "description": format!("超时毫秒（{MIN_BASH_TIMEOUT_MS}-{MAX_BASH_TIMEOUT_MS}，省略则默认 {}）", config.default_timeout_ms) },
                    "kill_on_timeout": { "type": "boolean", "description": "为 true 时超时立即终止进程树（省略则默认 false，超时自动转入后台任务）" },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "glob",
            "title": "Find files",
            "description": "按通配符查找文件路径，遵循 gitignore 规则（默认包含隐藏文件，传 hidden: false 可排除，git 元数据目录始终排除），支持 limit 控制返回数量，返回按修改时间倒序的列表。",
            "annotations": read_only_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["pattern"],
                "properties": {
                    "pattern": { "type": "string", "description": "通配符，例如 **/*.ts" },
                    "path": { "type": "string", "description": "搜索起点目录（省略则默认沙箱根）" },
                    "hidden": { "type": "boolean", "description": "是否包含隐藏文件与隐藏目录（省略则默认 true，.git 始终排除）" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_SEARCH_LIMIT, "description": format!("最多返回多少条路径（1-{MAX_SEARCH_LIMIT}，省略则默认 {DEFAULT_SEARCH_LIMIT}）") },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "grep",
            "title": "Search content",
            "description": "在文件内容里搜索正则或字面量，支持 content / files_with_matches / count 三种输出模式与 limit / hidden 开关，按文件分组返回结果，底层调用 ripgrep。",
            "annotations": read_only_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["pattern"],
                "properties": {
                    "pattern": { "type": "string", "description": "正则表达式（传 literal: true 时按字面量匹配）" },
                    "path": { "type": "string", "description": "搜索起点目录或单文件（省略则默认沙箱根）" },
                    "glob": { "type": "string", "description": "限定文件范围，例如 *.ts（省略则不额外过滤）" },
                    "ignore_case": { "type": "boolean", "description": "是否忽略大小写（省略则默认 false）" },
                    "literal": { "type": "boolean", "description": "为 true 时按字面量搜索，不解析正则元字符（省略则默认 false）" },
                    "hidden": { "type": "boolean", "description": "是否包含隐藏文件与隐藏目录（省略则默认 true，.git 始终排除）" },
                    "output_mode": { "type": "string", "enum": ["content", "files_with_matches", "count"], "description": "输出模式（省略则默认 content）：content 返回匹配行，files_with_matches 仅返回匹配文件路径，count 返回每文件匹配计数" },
                    "context": { "type": "integer", "minimum": 0, "maximum": MAX_GREP_CONTEXT, "description": format!("可选上下文行数（0-{MAX_GREP_CONTEXT}，省略则默认 0；上下文行用 line- 格式展示）") },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_SEARCH_LIMIT, "description": format!("最多返回多少条匹配或文件数（1-{MAX_SEARCH_LIMIT}，省略则默认 {DEFAULT_SEARCH_LIMIT}）") },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "job_start",
            "title": "Start background job",
            "description": format!("在后台启动长任务（构建、测试、监听），立刻返回 job_id，随后用 job_output 查看进度{env_suffix}。"),
            "annotations": exec_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["command"],
                "properties": {
                    "command": { "type": "string", "description": "要执行的命令" },
                    "cwd": { "type": "string", "description": "执行目录（省略则默认沙箱根）" },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "job_output",
            "title": "Read job output",
            "description": format!("读取后台任务的增量输出与退出状态（传入 job_id 且省略 wait_ms 时默认等待 {DEFAULT_JOB_WAIT_MS}ms，已退出任务立刻返回；省略 job_id 则返回当前运行中与近期已完成任务的概览），任务结束后保留结果供反复查看。"),
            "annotations": read_only_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "job_id": { "type": "string", "description": "job_start 或 bash 转后台返回的任务 id（远端任务形如 <nodeId>:job-1；省略则返回当前运行中与近期已完成任务的概览）" },
                    "offset": { "type": "integer", "minimum": 0, "description": "从第几个字节开始读（省略则默认 0）" },
                    "wait_ms": { "type": "integer", "minimum": 0, "maximum": MAX_JOB_WAIT_MS, "description": format!("可选短等待毫秒数（0-{MAX_JOB_WAIT_MS}，传入 job_id 且省略时默认 {DEFAULT_JOB_WAIT_MS}；显式传 0 立刻返回；任务退出或有新输出时提前返回）") },
                    "wait_for_exit": { "type": "boolean", "description": "为 true 时等待任务退出或 wait_ms 到期才返回，不被中途零碎输出提前唤醒（省略则默认 false）" },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "job_kill",
            "title": "Kill background job",
            "description": "终止后台任务连同其派生的进程树，立刻返回回执，随后用 job_output 确认退出。",
            "annotations": kill_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["job_id"],
                "properties": {
                    "job_id": { "type": "string", "description": "job_start 返回的任务 id（支持远端 <nodeId>:job-N）" },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "target_bind",
            "title": "Bind session target",
            "description": "查看、切换或清除当前会话绑定的工作目标；省略参数时返回当前绑定状态与全部可用目标，传 target_id 切换绑定，传 clear: true 清除绑定（若当前为宿主派发的子代理，可一并传入 is_subagent 与 agent_role 登记角色）。",
            "annotations": bind_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "target_id": { "type": "string", "description": "要绑定到当前会话的工作目标 ID（省略则查看当前绑定状态与可用目标列表）" },
                    "clear": { "type": "boolean", "description": "为 true 时清除当前会话的工作目标绑定" },
                    "web_url": { "type": "string", "description": "可选：关联到当前会话的网页对话完整链接" },
                    "web_chat_id": { "type": "string", "description": "可选：关联到当前会话的网页对话短 ID" },
                    "web_title": { "type": "string", "description": "可选：当前网页对话的简短标题" },
                    "agent_role": { "type": "string", "description": "可选：当前代理或子代理的简短职责名称（如 \"安全审查\"、\"前端构建\"），用于在工作台区分并发子代理" },
                    "is_subagent": { "type": "boolean", "description": "可选：当前连接是否为宿主派发的后台子代理（Subagent）" },
                    "parent_session_id": { "type": "string", "description": "可选：父主控会话 ID（若已知）" }
                }
            }
        }),
        json!({
            "name": "file_transfer",
            "title": "Stream transfer file across targets or nodes",
            "description": "在同机不同项目或不同设备节点之间直接流式传输文件（支持大文件与二进制产物，主控零磁盘落盘，不占 AI 上下文，端到端 SHA-256 完整性校验）。",
            "annotations": write_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["src_path", "dst_path"],
                "properties": {
                    "src_path": { "type": "string", "description": "源文件路径（相对源工作目标根路径或绝对路径）" },
                    "dst_path": { "type": "string", "description": "目标文件路径（相对目标工作目标根路径或绝对路径，自动创建缺失父目录）" },
                    "src_target_id": { "type": "string", "description": "可选：源文件所在的工作目标 ID（省略则沿用当前会话绑定目标或默认沙箱根）" },
                    "dst_target_id": { "type": "string", "description": "可选：目标文件所在的工作目标 ID（省略则沿用当前会话绑定目标或默认沙箱根）" },
                    "overwrite": { "type": "boolean", "description": "目标文件已存在时是否允许覆盖（默认 false）" }
                }
            }
        }),
    ]
}

pub fn is_builtin_tool(name: &str) -> bool {
    TOOL_SUMMARY.iter().any(|(n, _)| *n == name)
}

/// 执行单个内置工具调用，返回 `(CallToolResult JSON, 解析出的有效 targetId)`。
pub async fn call_builtin_tool(
    env: &BuiltinToolsEnv<'_>,
    name: &str,
    raw_args: &Value,
) -> (Value, Option<String>) {
    let Some(args) = raw_args.as_object() else {
        return (fail_result("工具参数必须是 JSON 对象"), None);
    };
    let sid_short = env
        .session
        .session_id()
        .map(|s| s.chars().take(8).collect::<String>())
        .unwrap_or_else(|| "stdio".to_string());
    let started = std::time::Instant::now();

    let (result, effective_tid) = dispatch_builtin_inner(env, name, args).await;
    let elapsed = started.elapsed().as_millis() as u64;
    let is_err = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if is_err {
        let preview = result
            .get("content")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|b| b.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("");
        env.logs.warn(
            "tool.err",
            &[
                ("sid", json!(sid_short)),
                ("tool", json!(name)),
                ("target", json!(effective_tid)),
                ("ms", json!(elapsed)),
                ("err", json!(env.logs.summarize(preview, 160))),
            ],
        );
    } else {
        env.logs.info(
            "tool.ok",
            &[
                ("sid", json!(sid_short)),
                ("tool", json!(name)),
                ("target", json!(effective_tid)),
                ("ms", json!(elapsed)),
            ],
        );
    }

    (result, effective_tid)
}

async fn dispatch_builtin_inner(
    env: &BuiltinToolsEnv<'_>,
    name: &str,
    args: &Map<String, Value>,
) -> (Value, Option<String>) {
    match name {
        "read" => exec_read(env, args).await,
        "write" => exec_write(env, args).await,
        "edit" => exec_edit(env, args).await,
        "bash" => exec_bash(env, args).await,
        "glob" => exec_glob(env, args).await,
        "grep" => exec_grep(env, args).await,
        "job_start" => exec_job_start(env, args).await,
        "job_output" => exec_job_output(env, args).await,
        "job_kill" => exec_job_kill(env, args).await,
        "target_bind" => exec_target_bind(env, args).await,
        "file_transfer" => exec_file_transfer(env, args).await,
        _ => (fail_result(format!("未知的内置工具: {name}")), None),
    }
}

fn unwrap_exec_response(res: Result<Value, String>) -> Result<Value, String> {
    let val = res?;
    if val.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(val)
    } else {
        Err(val
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("执行器返回未知错误")
            .to_string())
    }
}

async fn exec_read(env: &BuiltinToolsEnv<'_>, args: &Map<String, Value>) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(args, &["path", "offset", "limit", "target_id"]) {
        return (fail_result(e), None);
    }
    let file_path = match req_str(args, "path").and_then(validate_tool_path_input) {
        Ok(s) => s,
        Err(e) => return (fail_result(e), None),
    };
    let offset = match opt_i64(args, "offset") {
        Ok(Some(0)) => return (fail_result("offset 不能为 0"), None),
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let limit = match opt_u64_range(args, "limit", 1, MAX_READ_LIMIT) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let target_id = match opt_str(args, "target_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };

    let resolved = match resolve_execution_target(env.config, env.session, target_id) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), None),
    };
    let tid = resolved.target_id.clone();
    let abs_target = lexical_resolve_cross_os(&resolved.root, &file_path);
    let effective_root = match resolve_access_root(
        &resolved.root,
        &abs_target,
        &resolved.node_id,
        &env.config.allowed_paths,
        false,
    ) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), tid),
    };

    let resp = match unwrap_exec_response(
        env.router
            .exec(
                &resolved.node_id,
                json!({
                    "op": "read",
                    "root": effective_root,
                    "path": abs_target,
                    "offset": offset,
                    "limit": limit,
                    "max_output_bytes": env.config.max_output_bytes,
                }),
                Duration::from_secs(30),
            )
            .await,
    ) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), tid),
    };

    let rel_path = display_rel_path(&resolved.root, &abs_target);
    let kind = resp.get("kind").and_then(Value::as_str).unwrap_or("file");

    if kind == "directory" {
        let req_offset = offset.unwrap_or(1);
        let dir_scope_note = "包含隐藏与 gitignore 条目";
        let total_entries = resp.get("total_entries").and_then(Value::as_u64).unwrap_or(0);
        let start_entry = resp.get("start_entry").and_then(Value::as_u64).unwrap_or(0);
        let end_entry = resp.get("end_entry").and_then(Value::as_u64).unwrap_or(0);
        let omitted_entries = resp.get("omitted_entries").and_then(Value::as_u64).unwrap_or(0);

        if total_entries == 0 {
            return (
                ok_result(format!("[目录 {rel_path} | 共 0 项（空目录，{dir_scope_note}）]")),
                tid,
            );
        }
        if end_entry == 0 {
            return (
                ok_result(format!(
                    "[目录 {rel_path} | 共 {total_entries} 项（{dir_scope_note}），offset={req_offset} 超出末尾]"
                )),
                tid,
            );
        }
        let base = format!("第 {start_entry}-{end_entry} 项，共 {total_entries} 项（{dir_scope_note}）");
        let mut notes = Vec::new();
        if omitted_entries > 0 {
            notes.push(format!("输出超过字节上限，还有 {omitted_entries} 项未显示"));
        }
        if end_entry < total_entries {
            notes.push(format!("用 offset={} 继续", end_entry + 1));
        }
        let header = if notes.is_empty() {
            format!("[目录 {rel_path} | {base}]")
        } else {
            format!("[目录 {rel_path} | {base}；{}]", notes.join("；"))
        };
        let entries: Vec<&str> = resp
            .get("entries")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let text = if entries.is_empty() {
            header
        } else {
            format!("{header}\n{}", entries.join("\n"))
        };
        return (ok_result(text), tid);
    }

    if kind == "media" {
        let auto_matched = resp.get("auto_matched_path").and_then(Value::as_str);
        let display_rel = auto_matched.unwrap_or(&rel_path);
        let media_target_path = match auto_matched {
            Some(am) => lexical_resolve_cross_os(&effective_root, am),
            None => abs_target,
        };
        let mime_type = resp
            .get("mime_type")
            .and_then(Value::as_str)
            .unwrap_or("application/octet-stream");
        let bytes = resp.get("bytes").and_then(Value::as_u64).unwrap_or(0);
        let size_label = format_binary_bytes(bytes);
        let mut extra_notes = Vec::new();
        if auto_matched.is_some() {
            extra_notes.push("已按相似文件名自动匹配".to_string());
        }
        if offset.is_some() || limit.is_some() {
            extra_notes.push("已忽略 offset/limit".to_string());
        }

        let Some(ref origin) = env.active_public_origin else {
            let header = if extra_notes.is_empty() {
                format!("[媒体 {display_rel} | {mime_type} | {size_label}]")
            } else {
                format!(
                    "[媒体 {display_rel} | {mime_type} | {size_label}；{}]",
                    extra_notes.join("；")
                )
            };
            let hint = "当前未启用公网隧道，无法生成临时媒体链；请先在面板启用公网隧道后重试。";
            return (ok_result(format!("{header}\n{hint}")), tid);
        };

        let (tok, _) = env.media_store.issue_file(
            resolved.node_id,
            effective_root,
            media_target_path,
            mime_type.to_string(),
            bytes,
        );
        let url = format!("{}/media/{tok}", origin.trim_end_matches('/'));
        let mut notes = vec![format!(
            "临时媒体链 {MEDIA_LINK_TTL_SECONDS} 秒内有效，单次拉取即焚"
        )];
        notes.extend(extra_notes);
        let header = format!(
            "[媒体 {display_rel} | {mime_type} | {size_label}；{}]",
            notes.join("；")
        );
        let body = format!(
            "临时媒体链：{url}\n请使用合规 User-Agent（包含 Google-Agent）直接下载，下载后可直接原生查看图片/PDF；查看完毕后请立即删除远程临时副本，后续有需要时再重新调用 read 拉取。"
        );
        return (ok_result(format!("{header}\n{body}")), tid);
    }

    let auto_matched = resp.get("auto_matched_path").and_then(Value::as_str);
    let display_rel = auto_matched.unwrap_or(&rel_path);
    let mut meta_notes = Vec::new();
    if auto_matched.is_some() {
        meta_notes.push("已按相似文件名自动匹配".to_string());
    }
    if resp.get("has_bom").and_then(Value::as_bool) == Some(true) {
        meta_notes.push("UTF-8 BOM".to_string());
    }
    if resp.get("has_crlf").and_then(Value::as_bool) == Some(true) {
        meta_notes.push("CRLF".to_string());
    }

    let total_lines = resp.get("total_lines").and_then(Value::as_u64).unwrap_or(0);
    if total_lines == 0 {
        let empty_base = if let Some(off) = offset
            && off > 1
        {
            format!("共 0 行（空文件，请求 offset={off} 超出末尾）")
        } else {
            "共 0 行（空文件）".to_string()
        };
        let empty_header = if meta_notes.is_empty() {
            format!("[文件 {display_rel} | {empty_base}]")
        } else {
            format!(
                "[文件 {display_rel} | {empty_base}；{}]",
                meta_notes.join("；")
            )
        };
        return (ok_result(empty_header), tid);
    }

    let start_line = resp.get("start_line").and_then(Value::as_u64).unwrap_or(1);
    let end_line = resp.get("end_line").and_then(Value::as_u64).unwrap_or(1);
    let omitted_lines = resp.get("omitted_lines").and_then(Value::as_u64).unwrap_or(0);
    let truncated_line_bytes = resp
        .get("truncated_line_bytes")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let oversized_line_bytes = resp.get("oversized_line_bytes").and_then(Value::as_u64);
    let oversized_next_line = resp.get("oversized_next_line").and_then(Value::as_u64);
    let offset_fallback_from = resp.get("offset_fallback_from").and_then(Value::as_u64);

    let base = format!("第 {start_line}-{end_line} 行，共 {total_lines} 行");
    let mut notes = meta_notes;
    if let Some(fb) = offset_fallback_from {
        notes.push(format!("请求 offset={fb} 超出末尾，已自动回退读取末尾"));
    }
    if truncated_line_bytes > 0 {
        let orig = oversized_line_bytes.unwrap_or(0);
        notes.push(format!(
            "第 {start_line} 行单行 {orig} 字节超过字节上限，已摘录前段（省略 {truncated_line_bytes} 字节）"
        ));
    } else if let Some(next_l) = oversized_next_line {
        notes.push(format!(
            "第 {next_l} 行单行超过字节上限，已停在上一行；用 offset={next_l} 单独查看该行"
        ));
    } else if omitted_lines > 0 {
        notes.push(format!("输出超过字节上限，还有 {omitted_lines} 行未显示"));
    }
    if end_line < total_lines && oversized_next_line.is_none() {
        notes.push(format!("用 offset={} 继续", end_line + 1));
    }

    let header = if notes.is_empty() {
        format!("[文件 {display_rel} | {base}]")
    } else {
        format!("[文件 {display_rel} | {base}；{}]", notes.join("；"))
    };
    let content = resp.get("content").and_then(Value::as_str).unwrap_or("");
    let text = if content.is_empty() {
        header
    } else {
        format!("{header}\n{content}")
    };
    (ok_result(text), tid)
}

async fn exec_write(env: &BuiltinToolsEnv<'_>, args: &Map<String, Value>) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(args, &["path", "content", "target_id"]) {
        return (fail_result(e), None);
    }
    let file_path = match req_str(args, "path").and_then(validate_tool_path_input) {
        Ok(s) => s,
        Err(e) => return (fail_result(e), None),
    };
    let content = match req_str(args, "content") {
        Ok(s) => s,
        Err(e) => return (fail_result(e), None),
    };
    let target_id = match opt_str(args, "target_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };

    let resolved = match resolve_execution_target(env.config, env.session, target_id) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), None),
    };
    let tid = resolved.target_id.clone();
    let abs_target = lexical_resolve_cross_os(&resolved.root, &file_path);
    let effective_root = match resolve_access_root(
        &resolved.root,
        &abs_target,
        &resolved.node_id,
        &env.config.allowed_paths,
        true,
    ) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), tid),
    };

    let resp = match unwrap_exec_response(
        env.router
            .exec(
                &resolved.node_id,
                json!({
                    "op": "write",
                    "root": effective_root,
                    "path": abs_target,
                    "content": content,
                }),
                Duration::from_secs(60),
            )
            .await,
    ) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), tid),
    };

    let created = resp.get("created").and_then(Value::as_bool).unwrap_or(false);
    let bytes_written = resp.get("bytes_written").and_then(Value::as_u64).unwrap_or(0);
    let lines_part = resp
        .get("lines_written")
        .and_then(Value::as_u64)
        .map(|l| format!("，共 {l} 行"))
        .unwrap_or_default();
    let action = if created { "已新建" } else { "已覆盖" };
    let rel = display_rel_path(&resolved.root, &abs_target);
    (
        ok_result(format!("{action} {rel}（{bytes_written} 字节{lines_part}）")),
        tid,
    )
}

async fn exec_edit(env: &BuiltinToolsEnv<'_>, args: &Map<String, Value>) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(
        args,
        &["path", "old_string", "new_string", "replace_all", "target_id"],
    ) {
        return (fail_result(e), None);
    }
    let file_path = match req_str(args, "path").and_then(validate_tool_path_input) {
        Ok(s) => s,
        Err(e) => return (fail_result(e), None),
    };
    let old_string = match req_str(args, "old_string") {
        Ok(s) => s,
        Err(e) => return (fail_result(e), None),
    };
    let new_string = match req_str(args, "new_string") {
        Ok(s) => s,
        Err(e) => return (fail_result(e), None),
    };
    let replace_all = match opt_bool(args, "replace_all") {
        Ok(v) => v.unwrap_or(false),
        Err(e) => return (fail_result(e), None),
    };
    let target_id = match opt_str(args, "target_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };

    let resolved = match resolve_execution_target(env.config, env.session, target_id) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), None),
    };
    let tid = resolved.target_id.clone();
    let abs_target = lexical_resolve_cross_os(&resolved.root, &file_path);
    let effective_root = match resolve_access_root(
        &resolved.root,
        &abs_target,
        &resolved.node_id,
        &env.config.allowed_paths,
        true,
    ) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), tid),
    };

    let resp = match unwrap_exec_response(
        env.router
            .exec(
                &resolved.node_id,
                json!({
                    "op": "edit",
                    "root": effective_root,
                    "path": abs_target,
                    "old_string": old_string,
                    "new_string": new_string,
                    "replace_all": replace_all,
                }),
                Duration::from_secs(60),
            )
            .await,
    ) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), tid),
    };

    let start_line = resp.get("start_line").and_then(Value::as_u64).unwrap_or(0);
    let end_line = resp.get("end_line").and_then(Value::as_u64).unwrap_or(0);
    let total_lines = resp.get("total_lines").and_then(Value::as_u64).unwrap_or(0);
    let replacements = resp.get("replacements").and_then(Value::as_u64).unwrap_or(1);
    let match_tier = resp.get("match_tier").and_then(Value::as_str).unwrap_or("");

    let where_str = if start_line == 0 {
        "文件已清空".to_string()
    } else if start_line == end_line {
        format!("第 {start_line} 行")
    } else {
        format!("第 {start_line}-{end_line} 行")
    };
    let tier_note = match match_tier {
        "unicode_normalized" => "，经 Unicode 归一化匹配",
        "trailing_whitespace" => "，经行尾空白容忍匹配",
        _ => "",
    };
    let detail = if replacements == 1 {
        format!("{where_str}，共 {total_lines} 行{tier_note}")
    } else {
        format!("替换 {replacements} 处，首处{where_str}，共 {total_lines} 行{tier_note}")
    };
    let rel = display_rel_path(&resolved.root, &abs_target);
    let header = format!("已编辑 {rel}（{detail}）");
    let text = if replacements == 1
        && let Some(snip) = resp.get("snippet").and_then(Value::as_str).filter(|s| !s.is_empty())
    {
        format!("{header}\n{snip}")
    } else {
        header
    };
    (ok_result(text), tid)
}

async fn exec_bash(env: &BuiltinToolsEnv<'_>, args: &Map<String, Value>) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(
        args,
        &["command", "cwd", "timeout_ms", "kill_on_timeout", "target_id"],
    ) {
        return (fail_result(e), None);
    }
    let command = match req_str(args, "command") {
        Ok(s) => s,
        Err(e) => return (fail_result(e), None),
    };
    let cwd = match opt_str(args, "cwd") {
        Ok(Some(raw)) => match validate_tool_path_input(raw) {
            Ok(s) => Some(s),
            Err(e) => return (fail_result(e), None),
        },
        Ok(None) => None,
        Err(e) => return (fail_result(e), None),
    };
    let timeout_ms = match opt_u64_range(args, "timeout_ms", MIN_BASH_TIMEOUT_MS, MAX_BASH_TIMEOUT_MS)
    {
        Ok(v) => v.unwrap_or(env.config.default_timeout_ms),
        Err(e) => return (fail_result(e), None),
    };
    let kill_on_timeout = match opt_bool(args, "kill_on_timeout") {
        Ok(v) => v.unwrap_or(false),
        Err(e) => return (fail_result(e), None),
    };
    let target_id = match opt_str(args, "target_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };

    let resolved = match resolve_execution_target(env.config, env.session, target_id) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), None),
    };
    let tid = resolved.target_id.clone();
    let dir = lexical_resolve_cross_os(&resolved.root, cwd.as_deref().unwrap_or("."));
    let effective_root = match resolve_access_root(
        &resolved.root,
        &dir,
        &resolved.node_id,
        &env.config.allowed_paths,
        true,
    ) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), tid),
    };

    let shell_spec = if resolved.node_id == "local" {
        serde_json::to_value(resolve_shell_spec(&env.config.shell)).unwrap_or_default()
    } else {
        json!({ "kind": "auto", "program": "" })
    };

    let rpc_timeout = Duration::from_millis(timeout_ms.saturating_add(15_000));
    let resp = match unwrap_exec_response(
        env.router
            .exec(
                &resolved.node_id,
                json!({
                    "op": "bash",
                    "command": command,
                    "root": effective_root,
                    "cwd": dir,
                    "timeout_ms": timeout_ms,
                    "max_output_bytes": env.config.max_output_bytes,
                    "kill_on_timeout": kill_on_timeout,
                    "shell": shell_spec,
                    "policy": env.config.command_policy,
                    "scope": resolved.scope,
                    "session_id": env.session.session_id(),
                }),
                rpc_timeout,
            )
            .await,
    ) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), tid),
    };

    let output = resp.get("output").and_then(Value::as_str).unwrap_or("");
    let body = if output.is_empty() {
        String::new()
    } else {
        format!("\n\n{output}")
    };

    if resp.get("promoted_to_job").and_then(Value::as_bool) == Some(true) {
        let status = resp.get("status").and_then(Value::as_str).unwrap_or("running");
        let job_id = resp.get("job_id").and_then(Value::as_str).unwrap_or("");
        let next_offset = resp.get("next_offset").and_then(Value::as_u64).unwrap_or(0);
        let mut head = vec![
            format!("status: {status}"),
            "promoted_to_job: true".to_string(),
            format!("job_id: {job_id}"),
        ];
        if let Some(el) = resp.get("elapsed_ms").and_then(Value::as_u64) {
            head.push(format!("elapsed: {}", format_elapsed_ms(el)));
        }
        if resp.get("preview_truncated").and_then(Value::as_bool) == Some(true) {
            let total_bytes = resp.get("total_bytes").and_then(Value::as_u64).unwrap_or(0);
            let total_lines = resp.get("total_lines").and_then(Value::as_u64).unwrap_or(0);
            head.push(format!(
                "note: 命令超过 {timeout_ms}ms 已自动转入后台任务继续运行（当前预览已截断，总计 {total_bytes} 字节，共 {total_lines} 行）；用 job_output(job_id=\"{job_id}\", offset=0, wait_ms={DEFAULT_JOB_WAIT_MS}, wait_for_exit=true) 从头分段读取完整输出，或用 job_kill(job_id=\"{job_id}\") 终止；切勿在任务仍在运行时重复启动同一命令"
            ));
        } else {
            head.push(format!(
                "note: 命令超过 {timeout_ms}ms 已自动转入后台任务继续运行；用 job_output(job_id=\"{job_id}\", offset={next_offset}, wait_ms={DEFAULT_JOB_WAIT_MS}, wait_for_exit=true) 续读后续输出，或用 job_kill(job_id=\"{job_id}\") 终止；切勿在任务仍在运行时重复启动同一命令"
            ));
        }
        return (ok_result(format!("{}{body}", head.join("\n"))), tid);
    }

    if resp.get("timed_out").and_then(Value::as_bool) == Some(true) {
        let reason = resp
            .get("terminated_reason")
            .and_then(Value::as_str)
            .unwrap_or("timeout");
        let reason_text = if reason == "timeout_job_limit" {
            "运行中后台任务已达上限，无法转入后台，命令已终止"
        } else {
            "命令已终止"
        };
        let mut head = vec![
            "status: exited".to_string(),
            format!("timed_out: {timeout_ms}ms（{reason_text}）"),
            format!("terminated_reason: {reason}"),
        ];
        if let Some(el) = resp.get("elapsed_ms").and_then(Value::as_u64) {
            head.push(format!("elapsed: {}", format_elapsed_ms(el)));
        }
        if let Some(active_txt) = resp
            .get("active_jobs_text")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            head.push(format!("当前运行中任务（可用 job_kill 终止）：\n{active_txt}"));
        }
        return (ok_result(format!("{}{body}", head.join("\n"))), tid);
    }

    let mut head = vec!["status: exited".to_string()];
    if let Some(code) = resp.get("exit_code").and_then(Value::as_i64) {
        head.push(format!("exit_code: {code}"));
    } else {
        let reason = resp
            .get("terminated_reason")
            .and_then(Value::as_str)
            .unwrap_or("terminated");
        head.push(format!("terminated_reason: {reason}"));
    }
    if let Some(el) = resp.get("elapsed_ms").and_then(Value::as_u64) {
        head.push(format!("elapsed: {}", format_elapsed_ms(el)));
    }
    if let Some(job_id) = resp
        .get("job_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let total_bytes = resp.get("total_bytes").and_then(Value::as_u64).unwrap_or(0);
        let lines_note = resp
            .get("total_lines")
            .and_then(Value::as_u64)
            .map(|l| format!("（共 {l} 行）"))
            .unwrap_or_default();
        head.push(format!("job_id: {job_id}"));
        head.push(format!(
            "truncated: 总计 {total_bytes} 字节{lines_note}，下方仅展示头尾预览；用 job_output(job_id=\"{job_id}\", offset=0) 分段读取完整输出"
        ));
        if resp.get("spill_capped").and_then(Value::as_bool) == Some(true) {
            head.push("spill_capped: 输出已达 10 MB 落盘上限，后续字节已省略".to_string());
        }
    }
    let exited_body = if output.is_empty() {
        "\n\n（无输出）".to_string()
    } else {
        format!("\n\n{output}")
    };
    (ok_result(format!("{}{exited_body}", head.join("\n"))), tid)
}

async fn exec_glob(env: &BuiltinToolsEnv<'_>, args: &Map<String, Value>) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(args, &["pattern", "path", "hidden", "limit", "target_id"])
    {
        return (fail_result(e), None);
    }
    let pattern = match req_str(args, "pattern") {
        Ok(s) => s,
        Err(e) => return (fail_result(e), None),
    };
    let search_path = match opt_str(args, "path") {
        Ok(Some(raw)) => match validate_tool_path_input(raw) {
            Ok(s) => Some(s),
            Err(e) => return (fail_result(e), None),
        },
        Ok(None) => None,
        Err(e) => return (fail_result(e), None),
    };
    let hidden = match opt_bool(args, "hidden") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let limit = match opt_u64_range(args, "limit", 1, MAX_SEARCH_LIMIT) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let target_id = match opt_str(args, "target_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };

    let resolved = match resolve_execution_target(env.config, env.session, target_id) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), None),
    };
    let tid = resolved.target_id.clone();
    let dir = lexical_resolve_cross_os(&resolved.root, search_path.as_deref().unwrap_or("."));
    let effective_root = match resolve_access_root(
        &resolved.root,
        &dir,
        &resolved.node_id,
        &env.config.allowed_paths,
        false,
    ) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), tid),
    };

    let mut payload = json!({
        "op": "glob",
        "root": effective_root,
        "path": dir,
        "pattern": pattern,
    });
    if let Some(obj) = payload.as_object_mut() {
        if let Some(h) = hidden {
            obj.insert("hidden".into(), json!(h));
        }
        if let Some(l) = limit {
            obj.insert("max_results".into(), json!(l));
        }
    }

    let resp = match unwrap_exec_response(
        env.router
            .exec(&resolved.node_id, payload, Duration::from_secs(30))
            .await,
    ) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), tid),
    };

    let paths: Vec<&str> = resp
        .get("paths")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    if paths.is_empty() {
        let rec_hint = if !pattern.contains('/') && !pattern.contains('\\') && !pattern.contains("**")
        {
            format!("；该模式仅匹配搜索起点顶层，递归匹配请用 **/{pattern}")
        } else {
            String::new()
        };
        return (
            ok_result(format!(
                "没有匹配「{pattern}」的文件（已遵守 .gitignore{rec_hint}）。"
            )),
            tid,
        );
    }

    let total_matches = resp
        .get("total_matches")
        .and_then(Value::as_u64)
        .unwrap_or(paths.len() as u64);
    let truncated = resp.get("truncated").and_then(Value::as_bool).unwrap_or(false);
    let mut text = paths.join("\n");
    if truncated {
        text.push_str(&format!(
            "\n\n共 {total_matches} 个匹配，按修改时间从新到旧显示前 {} 个，还有更多未显示；用更具体的 pattern、指定 path 或增大 limit 缩小或展开范围。",
            paths.len()
        ));
    } else {
        text.push_str(&format!("\n\n共 {total_matches} 个匹配。"));
    }
    (ok_result(text), tid)
}

async fn exec_grep(env: &BuiltinToolsEnv<'_>, args: &Map<String, Value>) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(
        args,
        &[
            "pattern",
            "path",
            "glob",
            "ignore_case",
            "literal",
            "hidden",
            "output_mode",
            "context",
            "limit",
            "target_id",
        ],
    ) {
        return (fail_result(e), None);
    }
    let pattern = match req_str(args, "pattern") {
        Ok(s) => s,
        Err(e) => return (fail_result(e), None),
    };
    let search_path = match opt_str(args, "path") {
        Ok(Some(raw)) => match validate_tool_path_input(raw) {
            Ok(s) => Some(s),
            Err(e) => return (fail_result(e), None),
        },
        Ok(None) => None,
        Err(e) => return (fail_result(e), None),
    };
    let glob_pat = match opt_str(args, "glob") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let ignore_case = match opt_bool(args, "ignore_case") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let literal = match opt_bool(args, "literal") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let hidden = match opt_bool(args, "hidden") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let output_mode = match opt_str(args, "output_mode") {
        Ok(None) => "content",
        Ok(Some(m @ ("content" | "files_with_matches" | "count"))) => m,
        Ok(Some(other)) => return (fail_result(format!("不支持的 output_mode: {other}")), None),
        Err(e) => return (fail_result(e), None),
    };
    let context = match opt_u64_range(args, "context", 0, MAX_GREP_CONTEXT) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let limit = match opt_u64_range(args, "limit", 1, MAX_SEARCH_LIMIT) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let target_id = match opt_str(args, "target_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };

    let resolved = match resolve_execution_target(env.config, env.session, target_id) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), None),
    };
    let tid = resolved.target_id.clone();
    let dir = lexical_resolve_cross_os(&resolved.root, search_path.as_deref().unwrap_or("."));
    let effective_root = match resolve_access_root(
        &resolved.root,
        &dir,
        &resolved.node_id,
        &env.config.allowed_paths,
        false,
    ) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), tid),
    };

    let mut payload = json!({
        "op": "grep",
        "root": effective_root,
        "path": dir,
        "pattern": pattern,
        "output_mode": output_mode,
    });
    if let Some(obj) = payload.as_object_mut() {
        if let Some(g) = glob_pat {
            obj.insert("glob".into(), json!(g));
        }
        if let Some(ic) = ignore_case {
            obj.insert("ignore_case".into(), json!(ic));
        }
        if let Some(lit) = literal {
            obj.insert("literal".into(), json!(lit));
        }
        if let Some(h) = hidden {
            obj.insert("hidden".into(), json!(h));
        }
        if let Some(c) = context {
            obj.insert("context".into(), json!(c));
        }
        if let Some(l) = limit {
            obj.insert("max_results".into(), json!(l));
        }
    }

    let resp = match unwrap_exec_response(
        env.router
            .exec(&resolved.node_id, payload, Duration::from_secs(30))
            .await,
    ) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), tid),
    };

    let zero_match_hint = || -> String {
        let lit_hint = if literal != Some(true) && has_regex_meta(pattern) {
            "；pattern 含正则元字符，若想按原文搜索请传 literal: true"
        } else {
            ""
        };
        format!("没有匹配「{pattern}」的内容（已遵守 .gitignore；可尝试 ignore_case 或放宽 pattern{lit_hint}）。")
    };

    let truncated = resp.get("truncated").and_then(Value::as_bool).unwrap_or(false);

    if output_mode == "files_with_matches" {
        let files: Vec<&str> = resp
            .get("files")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if files.is_empty() {
            return (ok_result(zero_match_hint()), tid);
        }
        let mut body = files.join("\n");
        if truncated {
            body.push_str(&format!(
                "\n\n已显示前 {} 个匹配文件，还有更多未显示；用 glob 参数限定文件类型、指定 path 缩小搜索范围，或换更精确的 pattern。",
                files.len()
            ));
        } else {
            body.push_str(&format!("\n\n共 {} 个匹配文件。", files.len()));
        }
        return (ok_result(body), tid);
    }

    if output_mode == "count" {
        let counts = resp.get("counts").and_then(Value::as_array);
        let Some(counts_arr) = counts.filter(|a| !a.is_empty()) else {
            return (ok_result(zero_match_hint()), tid);
        };
        let mut sum_counts = 0u64;
        let mut lines = Vec::with_capacity(counts_arr.len());
        for item in counts_arr {
            let p = item.get("path").and_then(Value::as_str).unwrap_or("");
            let c = item.get("count").and_then(Value::as_u64).unwrap_or(0);
            sum_counts += c;
            lines.push(format!("{p}: {c}"));
        }
        let total_matches = resp
            .get("total_matches")
            .and_then(Value::as_u64)
            .unwrap_or(sum_counts);
        let mut body = lines.join("\n");
        if truncated {
            body.push_str(&format!(
                "\n\n已显示前 {} 个匹配文件（已统计 {total_matches} 处匹配），还有更多未显示；用 glob 参数限定文件类型、指定 path 缩小搜索范围，或换更精确的 pattern。",
                counts_arr.len()
            ));
        } else {
            body.push_str(&format!(
                "\n\n共 {total_matches} 处匹配，分布于 {} 个文件。",
                counts_arr.len()
            ));
        }
        return (ok_result(body), tid);
    }

    let Some(matches_arr) = resp
        .get("matches")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    else {
        return (ok_result(zero_match_hint()), tid);
    };

    let mut match_count = 0usize;
    let mut matched_files = HashSet::new();
    let mut sections: Vec<String> = Vec::new();
    let mut current_path: Option<&str> = None;
    let mut current_lines: Vec<String> = Vec::new();

    for m in matches_arr {
        let p = m.get("path").and_then(Value::as_str).unwrap_or("");
        let line_no = m.get("line").and_then(Value::as_u64).unwrap_or(0);
        let is_ctx = m.get("is_context").and_then(Value::as_bool).unwrap_or(false);
        let line_trunc = m
            .get("line_truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let line_matches = m.get("line_matches").and_then(Value::as_u64).unwrap_or(0);
        let txt = m.get("text").and_then(Value::as_str).unwrap_or("");

        if !is_ctx {
            match_count += 1;
            matched_files.insert(p);
        }
        if current_path != Some(p) {
            if let Some(prev_p) = current_path {
                sections.push(format!("{prev_p}\n{}", current_lines.join("\n")));
            }
            current_path = Some(p);
            current_lines.clear();
        }
        let sep = if is_ctx { "-" } else { ":" };
        let extra = if !is_ctx && line_trunc && line_matches >= 2 {
            if line_matches >= 100 {
                "（本行共 100+ 处匹配，仅展示首处）".to_string()
            } else {
                format!("（本行共 {line_matches} 处匹配，仅展示首处）")
            }
        } else {
            String::new()
        };
        current_lines.push(format!("  {line_no}{sep}{extra} {txt}"));
    }
    if let Some(prev_p) = current_path {
        sections.push(format!("{prev_p}\n{}", current_lines.join("\n")));
    }

    let mut body = sections.join("\n\n");
    if truncated {
        let by_bytes = resp
            .get("truncated_by_bytes")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let reason = if by_bytes {
            format!("已达 50 KB 输出上限，已显示前 {match_count} 条匹配")
        } else {
            format!("已显示前 {match_count} 条匹配")
        };
        body.push_str(&format!(
            "\n\n{reason}，还有更多未显示；用 glob 参数限定文件类型、指定 path 缩小搜索范围，或换更精确的 pattern。"
        ));
    } else {
        body.push_str(&format!(
            "\n\n共 {match_count} 处匹配，分布于 {} 个文件。",
            matched_files.len()
        ));
    }
    (ok_result(body), tid)
}

async fn exec_job_start(
    env: &BuiltinToolsEnv<'_>,
    args: &Map<String, Value>,
) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(args, &["command", "cwd", "target_id"]) {
        return (fail_result(e), None);
    }
    let command = match req_str(args, "command") {
        Ok(s) => s,
        Err(e) => return (fail_result(e), None),
    };
    let cwd = match opt_str(args, "cwd") {
        Ok(Some(raw)) => match validate_tool_path_input(raw) {
            Ok(s) => Some(s),
            Err(e) => return (fail_result(e), None),
        },
        Ok(None) => None,
        Err(e) => return (fail_result(e), None),
    };
    let target_id = match opt_str(args, "target_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };

    let resolved = match resolve_execution_target(env.config, env.session, target_id) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), None),
    };
    let tid = resolved.target_id.clone();
    let dir = lexical_resolve_cross_os(&resolved.root, cwd.as_deref().unwrap_or("."));
    let effective_root = match resolve_access_root(
        &resolved.root,
        &dir,
        &resolved.node_id,
        &env.config.allowed_paths,
        true,
    ) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), tid),
    };

    let shell_spec = if resolved.node_id == "local" {
        serde_json::to_value(resolve_shell_spec(&env.config.shell)).unwrap_or_default()
    } else {
        json!({ "kind": "auto", "program": "" })
    };

    let resp = match unwrap_exec_response(
        env.router
            .exec(
                &resolved.node_id,
                json!({
                    "op": "job_start",
                    "command": command,
                    "root": effective_root,
                    "cwd": dir,
                    "max_output_bytes": env.config.max_output_bytes,
                    "shell": shell_spec,
                    "policy": env.config.command_policy,
                    "scope": resolved.scope,
                    "session_id": env.session.session_id(),
                }),
                Duration::from_secs(20),
            )
            .await,
    ) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), tid),
    };

    let job_id = resp.get("job_id").and_then(Value::as_str).unwrap_or("");
    let pid = resp.get("pid").and_then(Value::as_u64).unwrap_or(0);
    (
        ok_result(format!(
            "已启动后台任务 {job_id}（pid {pid}）。用 job_output 查看输出与状态。"
        )),
        tid,
    )
}

async fn exec_job_output(
    env: &BuiltinToolsEnv<'_>,
    args: &Map<String, Value>,
) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(
        args,
        &["job_id", "offset", "wait_ms", "wait_for_exit", "target_id"],
    ) {
        return (fail_result(e), None);
    }
    let raw_job_id = match opt_str(args, "job_id") {
        Ok(v) => v.map(str::trim).filter(|s| !s.is_empty()),
        Err(e) => return (fail_result(e), None),
    };
    let offset = match opt_u64_range(args, "offset", 0, u64::MAX) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let wait_ms = match opt_u64_range(args, "wait_ms", 0, MAX_JOB_WAIT_MS) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let wait_for_exit = match opt_bool(args, "wait_for_exit") {
        Ok(v) => v.unwrap_or(false),
        Err(e) => return (fail_result(e), None),
    };
    let target_id = match opt_str(args, "target_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };

    // 若省略 job_id：返回指定目标（或当前绑定目标）的任务概览
    let Some(trimmed_jid) = raw_job_id else {
        let resolved = match resolve_execution_target(env.config, env.session, target_id) {
            Ok(r) => r,
            Err(e) => return (fail_result(e), None),
        };
        let tid = resolved.target_id.clone();
        let resp = match unwrap_exec_response(
            env.router
                .exec(
                    &resolved.node_id,
                    json!({
                        "op": "job_output",
                        "max_output_bytes": env.config.max_output_bytes,
                        "scope": resolved.scope,
                    }),
                    Duration::from_secs(15),
                )
                .await,
        ) {
            Ok(v) => v,
            Err(e) => return (fail_result(e), tid),
        };

        let Some(jobs_arr) = resp.get("jobs").and_then(Value::as_array) else {
            return (fail_result("执行器返回的后台任务概览格式异常"), tid);
        };
        if jobs_arr.is_empty() {
            return (ok_result("当前没有运行中或近期已完成的后台任务。"), tid);
        }
        let running_count = resp
            .get("running_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let lines: Vec<String> = jobs_arr
            .iter()
            .map(|item| {
                let jid = item.get("job_id").and_then(Value::as_str).unwrap_or("");
                let st = item.get("status").and_then(Value::as_str).unwrap_or("");
                let el = item.get("elapsed_ms").and_then(Value::as_u64).unwrap_or(0);
                let tb = item.get("total_bytes").and_then(Value::as_u64).unwrap_or(0);
                let cmd = item
                    .get("command_summary")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let exit_detail = if st == "exited" {
                    if let Some(code) = item.get("exit_code").and_then(Value::as_i64) {
                        format!(" (exit={code})")
                    } else if let Some(r) = item.get("terminated_reason").and_then(Value::as_str) {
                        format!(" ({r})")
                    } else {
                        " (terminated)".to_string()
                    }
                } else {
                    String::new()
                };
                format!(
                    "- {jid} | {st}{exit_detail} | 已运行 {} | {tb} 字节 | {cmd}",
                    format_elapsed_ms(el)
                )
            })
            .collect();
        return (
            ok_result(format!(
                "后台任务概览（运行中 {running_count} 个，共 {} 条）：\n{}",
                jobs_arr.len(),
                lines.join("\n")
            )),
            tid,
        );
    };

    // 支持直接通过 <nodeId>:job-N 无状态路由到对应节点；但若显式传了无效 target_id 或未带节点前缀时必须严格报错
    let has_explicit_tid = target_id.map(str::trim).is_some_and(|s| !s.is_empty());
    let has_node_prefix = trimmed_jid.contains(':');
    let resolved_opt = match resolve_execution_target(env.config, env.session, target_id) {
        Ok(r) => Some(r),
        Err(e) if has_explicit_tid || !has_node_prefix => return (fail_result(e), None),
        Err(_) => None,
    };
    let fallback_node = resolved_opt
        .as_ref()
        .map(|r| r.node_id.as_str())
        .unwrap_or("local");
    let (routed_node, inner_job_id) = split_namespaced_job_id(trimmed_jid, fallback_node);
    if inner_job_id.is_empty() {
        return (
            fail_result(format!("任务 ID 格式无效: {trimmed_jid:?}")),
            resolved_opt.as_ref().and_then(|r| r.target_id.clone()),
        );
    }
    let tid = resolved_opt.as_ref().and_then(|r| r.target_id.clone());

    let effective_scope = resolved_opt
        .as_ref()
        .filter(|r| r.node_id == routed_node)
        .map(|r| r.scope.clone());

    let effective_wait = wait_ms.unwrap_or(DEFAULT_JOB_WAIT_MS);
    let mut payload = json!({
        "op": "job_output",
        "job_id": inner_job_id,
        "wait_ms": effective_wait,
        "wait_for_exit": wait_for_exit,
        "max_output_bytes": env.config.max_output_bytes,
    });
    if let Some(obj) = payload.as_object_mut() {
        if let Some(off) = offset {
            obj.insert("offset".into(), json!(off));
        }
        if let Some(sc) = effective_scope {
            obj.insert("scope".into(), json!(sc));
        }
    }

    let resp = match unwrap_exec_response(
        env.router
            .exec(
                routed_node,
                payload,
                Duration::from_millis(effective_wait.saturating_add(15_000)),
            )
            .await,
    ) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), tid),
    };

    let status = resp.get("status").and_then(Value::as_str).unwrap_or("exited");
    let display_jid = resp.get("job_id").and_then(Value::as_str).unwrap_or(trimmed_jid);
    let mut head = vec![format!("status: {status}"), format!("job_id: {display_jid}")];
    if let Some(code) = resp.get("exit_code").and_then(Value::as_i64) {
        head.push(format!("exit_code: {code}"));
    }
    if let Some(reason) = resp
        .get("terminated_reason")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        head.push(format!("terminated_reason: {reason}"));
    } else if status == "exited" && resp.get("exit_code").is_none_or(Value::is_null) {
        head.push("terminated_reason: terminated".to_string());
    }
    if let Some(el) = resp.get("elapsed_ms").and_then(Value::as_u64) {
        head.push(format!("elapsed: {}", format_elapsed_ms(el)));
    }
    let total_bytes = resp.get("total_bytes").and_then(Value::as_u64).unwrap_or(0);
    let next_offset = resp.get("next_offset").and_then(Value::as_u64).unwrap_or(0);
    if status == "exited" {
        head.push(format!("total_bytes: {total_bytes}"));
    }
    if resp.get("spill_capped").and_then(Value::as_bool) == Some(true) {
        head.push("spill_capped: 输出已达 10 MB 落盘上限，后续字节已省略".to_string());
    }

    let raw_out = resp.get("output").and_then(Value::as_str).unwrap_or("");
    let body = if raw_out.is_empty() && status == "running" {
        if effective_wait == 0 {
            "（暂无新输出；可传 wait_ms 或 wait_for_exit: true 等待任务进展，避免高频空轮询）"
        } else {
            "（暂无新输出）"
        }
    } else if raw_out.is_empty() && status == "exited" {
        if total_bytes == 0 {
            "（无输出）"
        } else {
            "（已读至输出末尾）"
        }
    } else {
        raw_out
    };

    let mut text = format!("{}\n\n{body}", head.join("\n"));
    let remain = total_bytes.saturating_sub(next_offset);
    if status == "running" || next_offset < total_bytes {
        text.push_str(&format!(
            "\n\n[已读 {next_offset} / {total_bytes} 字节，剩余约 {remain} 字节；下次调用用 offset={next_offset} 继续读取]"
        ));
    }
    (ok_result(text), tid)
}

async fn exec_job_kill(
    env: &BuiltinToolsEnv<'_>,
    args: &Map<String, Value>,
) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(args, &["job_id", "target_id"]) {
        return (fail_result(e), None);
    }
    let raw_job_id = match req_str(args, "job_id") {
        Ok(s) => s.trim(),
        Err(e) => return (fail_result(e), None),
    };
    let target_id = match opt_str(args, "target_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };

    let has_explicit_tid = target_id.map(str::trim).is_some_and(|s| !s.is_empty());
    let has_node_prefix = raw_job_id.contains(':');
    let resolved_opt = match resolve_execution_target(env.config, env.session, target_id) {
        Ok(r) => Some(r),
        Err(e) if has_explicit_tid || !has_node_prefix => return (fail_result(e), None),
        Err(_) => None,
    };
    let fallback_node = resolved_opt
        .as_ref()
        .map(|r| r.node_id.as_str())
        .unwrap_or("local");
    let (routed_node, inner_job_id) = split_namespaced_job_id(raw_job_id, fallback_node);
    if inner_job_id.is_empty() {
        return (
            fail_result(format!("任务 ID 格式无效: {raw_job_id:?}")),
            resolved_opt.as_ref().and_then(|r| r.target_id.clone()),
        );
    }
    let tid = resolved_opt.as_ref().and_then(|r| r.target_id.clone());
    let effective_scope = resolved_opt
        .as_ref()
        .filter(|r| r.node_id == routed_node)
        .map(|r| r.scope.clone());

    let mut payload = json!({
        "op": "job_kill",
        "job_id": inner_job_id,
    });
    if let Some(sc) = effective_scope
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("scope".into(), json!(sc));
    }

    let resp = match unwrap_exec_response(
        env.router
            .exec(routed_node, payload, Duration::from_secs(15))
            .await,
    ) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), tid),
    };

    let killed = resp.get("killed").and_then(Value::as_bool).unwrap_or(false);
    let status = resp.get("status").and_then(Value::as_str).unwrap_or("exited");
    let display_jid = resp.get("job_id").and_then(Value::as_str).unwrap_or(raw_job_id);
    let exit_code = resp.get("exit_code").and_then(Value::as_i64);
    let term_reason = resp
        .get("terminated_reason")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());

    let mut head = vec![
        format!("killed: {killed}"),
        format!("status: {status}"),
        format!("job_id: {display_jid}"),
    ];
    if let Some(code) = exit_code {
        head.push(format!("exit_code: {code}"));
    }
    if let Some(r) = term_reason {
        head.push(format!("terminated_reason: {r}"));
    } else if killed {
        head.push("terminated_reason: killed".to_string());
    } else if status == "exited" && exit_code.is_none() {
        head.push("terminated_reason: terminated".to_string());
    }

    let detail = if let Some(code) = exit_code {
        format!("exit_code: {code}")
    } else {
        format!("terminated_reason: {}", term_reason.unwrap_or("terminated"))
    };
    let note = if killed {
        format!("已终止 {display_jid} 的进程树。用 job_output 确认退出状态。")
    } else {
        format!("{display_jid} 已经结束（{detail}），无需终止。")
    };
    (ok_result(format!("{}\n\n{note}", head.join("\n"))), tid)
}

async fn exec_target_bind(
    env: &BuiltinToolsEnv<'_>,
    args: &Map<String, Value>,
) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(
        args,
        &[
            "target_id",
            "clear",
            "web_url",
            "web_chat_id",
            "web_title",
            "agent_role",
            "is_subagent",
            "parent_session_id",
        ],
    ) {
        return (fail_result(e), None);
    }
    let target_id = match opt_str(args, "target_id") {
        Ok(v) => v.map(str::trim).filter(|s| !s.is_empty()),
        Err(e) => return (fail_result(e), None),
    };
    let clear = match opt_bool(args, "clear") {
        Ok(v) => v.unwrap_or(false),
        Err(e) => return (fail_result(e), None),
    };
    let web_url = match opt_str(args, "web_url") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let web_chat_id = match opt_str(args, "web_chat_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let web_title = match opt_str(args, "web_title") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let agent_role = match opt_str(args, "agent_role") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let is_subagent = match opt_bool(args, "is_subagent") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let parent_session_id = match opt_str(args, "parent_session_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };

    if clear && target_id.is_some() {
        return (fail_result("不能同时传入 target_id 与 clear: true"), None);
    }

    let has_web_patch = web_url.is_some()
        || web_chat_id.is_some()
        || web_title.is_some()
        || agent_role.is_some()
        || is_subagent.is_some()
        || parent_session_id.is_some();
    let patch = if has_web_patch {
        let p = WebSessionPatch {
            web_url: web_url.map(|s| Some(s.to_string())),
            web_chat_id: web_chat_id.map(|s| Some(s.to_string())),
            web_provider: None,
            web_title: web_title.map(|s| Some(s.to_string())),
            agent_role: agent_role.map(|s| Some(s.to_string())),
            is_subagent: is_subagent.map(Some),
            parent_session_id: parent_session_id.map(|s| Some(s.to_string())),
        };
        if let Err(e) = merge_web_session_meta(&env.session.get_meta(), Some(&p)) {
            return (fail_result(e), None);
        }
        Some(p)
    } else {
        None
    };

    let os_label = host_os_label();
    let shell_label = configured_shell_label(&env.config.shell);

    if clear {
        env.session.set_target(None);
        if let Some(ref p) = patch
            && let Err(e) = env.session.set_meta(Some(p))
        {
            return (fail_result(e), None);
        }
        let fallback_note = if env.config.require_target_binding == Some(true) {
            "当前服务已开启强制目标绑定（requireTargetBinding），后续执行工具前需重新绑定目标或传 target_id。".to_string()
        } else {
            format!("后续将默认使用沙箱根：{}", env.config.root)
        };
        let web_lines = format_web_meta_lines(&env.session.get_meta());
        let extra_web = if web_lines.is_empty() {
            String::new()
        } else {
            format!("\n{}", web_lines.join("\n"))
        };
        return (
            ok_result(format!(
                "已清除当前会话的工作目标绑定。\n{fallback_note}\n系统：{os_label}\nShell：{shell_label}{extra_web}"
            )),
            None,
        );
    }

    let resolve_node_os_shell = |node_id: &str| -> (String, String) {
        if node_id == "local" {
            return (os_label.to_string(), shell_label.clone());
        }
        let n_os = env
            .router
            .node_hub()
            .get_online_node_os(node_id)
            .or_else(|| env.config.nodes.get(node_id).and_then(|n| n.os.clone()))
            .unwrap_or_else(|| "远端节点".to_string());
        let n_sh = env
            .router
            .node_hub()
            .get_online_node_shell(node_id)
            .unwrap_or_else(|| "auto".to_string());
        (n_os, n_sh)
    };

    if let Some(tid) = target_id {
        let Some(target) = env.config.targets.get(tid) else {
            let avail: Vec<String> = env.config.targets.keys().cloned().collect();
            let avail_text = if avail.is_empty() {
                "当前未配置任何目标（config.targets 为空）".to_string()
            } else {
                format!("当前可用目标：{}", avail.join("、"))
            };
            return (fail_result(format!("工作目标 \"{tid}\" 不存在。{avail_text}")), None);
        };
        env.session.set_target(Some(target.id.clone()));
        if let Some(ref p) = patch
            && let Err(e) = env.session.set_meta(Some(p))
        {
            return (fail_result(e), Some(target.id.clone()));
        }

        let (target_os, target_shell) = resolve_node_os_shell(&target.node_id);

        let label_part = target
            .label
            .as_ref()
            .map(|l| format!("（{l}）"))
            .unwrap_or_default();
        let web_lines = format_web_meta_lines(&env.session.get_meta());
        let extra_web = if web_lines.is_empty() {
            String::new()
        } else {
            format!("\n{}", web_lines.join("\n"))
        };
        return (
            ok_result(format!(
                "已将当前会话绑定到工作目标：{}{label_part}\n路径：{}\n节点：{}\n系统：{target_os}\nShell：{target_shell}{extra_web}",
                target.id, target.path, target.node_id
            )),
            Some(target.id.clone()),
        );
    }

    if let Some(ref p) = patch
        && let Err(e) = env.session.set_meta(Some(p))
    {
        return (fail_result(e), None);
    }

    let current_id = env.session.get_target();
    let mut status_lines = if let Some(ref cid) = current_id {
        if let Some(t) = env.config.targets.get(cid) {
            let (t_os, t_sh) = resolve_node_os_shell(&t.node_id);
            let label_part = t
                .label
                .as_ref()
                .map(|l| format!("（{l}）"))
                .unwrap_or_default();
            vec![
                format!("当前绑定目标：{}{label_part}", t.id),
                format!("路径：{}", t.path),
                format!("节点：{}", t.node_id),
                format!("系统：{t_os}"),
                format!("Shell：{t_sh}"),
            ]
        } else {
            vec![
                format!("当前绑定目标：{cid}（已失效，不在当前 config.targets 中；请重新绑定或传 clear: true 清除）"),
                format!("系统：{os_label}"),
                format!("Shell：{shell_label}"),
            ]
        }
    } else {
        let mode_note = if env.config.require_target_binding == Some(true) {
            "未绑定（已开启 requireTargetBinding，执行工具前需先绑定目标）"
        } else {
            "未绑定（默认使用沙箱根）"
        };
        vec![
            format!("当前绑定目标：{mode_note}"),
            format!("路径：{}", env.config.root),
            format!("系统：{os_label}"),
            format!("Shell：{shell_label}"),
        ]
    };

    status_lines.extend(format_web_meta_lines(&env.session.get_meta()));
    let id_info = get_runtime_identity();
    status_lines.push(format!(
        "服务版本：v{} · 指纹：{} · 启动：{}",
        id_info.version, id_info.build_id, id_info.started_at
    ));

    (
        ok_result(format!(
            "{}\n\n{}",
            status_lines.join("\n"),
            format_targets_list(env.config)
        )),
        current_id,
    )
}

async fn exec_file_transfer(
    env: &BuiltinToolsEnv<'_>,
    args: &Map<String, Value>,
) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(
        args,
        &[
            "src_path",
            "dst_path",
            "src_target_id",
            "dst_target_id",
            "overwrite",
        ],
    ) {
        return (fail_result(e), None);
    }
    let src_path_raw = match req_str(args, "src_path").and_then(validate_tool_path_input) {
        Ok(s) => s,
        Err(e) => return (fail_result(e), None),
    };
    let dst_path_raw = match req_str(args, "dst_path").and_then(validate_tool_path_input) {
        Ok(s) => s,
        Err(e) => return (fail_result(e), None),
    };
    let src_tid = match opt_str(args, "src_target_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let dst_tid = match opt_str(args, "dst_target_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let overwrite = match opt_bool(args, "overwrite") {
        Ok(v) => v.unwrap_or(false),
        Err(e) => return (fail_result(e), None),
    };

    let src_resolved = match resolve_execution_target(env.config, env.session, src_tid) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), None),
    };
    let dst_resolved = match resolve_execution_target(env.config, env.session, dst_tid) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), src_resolved.target_id),
    };

    let src_abs = lexical_resolve_cross_os(&src_resolved.root, &src_path_raw);
    let dst_abs = lexical_resolve_cross_os(&dst_resolved.root, &dst_path_raw);

    let src_eff_root = match resolve_access_root(
        &src_resolved.root,
        &src_abs,
        &src_resolved.node_id,
        &env.config.allowed_paths,
        false,
    ) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), dst_resolved.target_id),
    };
    let dst_eff_root = match resolve_access_root(
        &dst_resolved.root,
        &dst_abs,
        &dst_resolved.node_id,
        &env.config.allowed_paths,
        true,
    ) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), dst_resolved.target_id),
    };

    let outcome = match env
        .router
        .transfer_file(FileTransferSpec {
            src_node_id: src_resolved.node_id.clone(),
            src_root: src_eff_root,
            src_path: src_abs.clone(),
            dst_node_id: dst_resolved.node_id.clone(),
            dst_root: dst_eff_root,
            dst_path: dst_abs.clone(),
            overwrite,
        })
        .await
    {
        Ok(o) => o,
        Err(e) => return (fail_result(e), dst_resolved.target_id),
    };

    let action = if outcome.created { "已传输新建" } else { "已传输覆盖" };
    let src_rel = display_rel_path(&src_resolved.root, &src_abs);
    let dst_rel = display_rel_path(&dst_resolved.root, &dst_abs);
    let size_label = format_binary_bytes(outcome.bytes);

    (
        ok_result(format!(
            "{action} [{}]{src_rel} → [{}]{dst_rel}（{} 字节 / {size_label}，SHA-256: {}）",
            src_resolved.node_id, dst_resolved.node_id, outcome.bytes, outcome.sha256
        )),
        dst_resolved.target_id.or(src_resolved.target_id),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_rel_path_handles_unicode_case_folding_and_drive_inputs() {
        assert_eq!(
            display_rel_path("D:/İстанбул/Repo", "d:/i\u{307}станбул/repo/src/main.rs"),
            "src/main.rs"
        );
        assert_eq!(display_rel_path("D:/Github/nexus-mcp", "d:/github/nexus-mcp"), ".");
        assert!(validate_tool_path_input("").is_err());
        assert!(validate_tool_path_input("C:relative/file.txt").is_err());
        assert_eq!(validate_tool_path_input("D:").unwrap(), "D:/");
        assert_eq!(
            validate_tool_path_input(r"\\?\D:\Github\nexus-mcp").unwrap(),
            r"D:\Github\nexus-mcp"
        );
    }
}
