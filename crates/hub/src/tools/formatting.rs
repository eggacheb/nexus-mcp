use std::ffi::OsString;
use std::path::{Path, PathBuf};

use nexus_executor::{PathGrant, truncate_middle_utf8};
use serde_json::{Map, Value, json};

use crate::config::AppConfig;
use crate::sessions::{
    SubagentTargetScope, parse_file_transfer_target_handles, parse_optional_target_arg,
};

use super::{ResolvedTarget, SessionBindingContext};

pub(super) fn ok_result(text: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": text.into() }]
    })
}

pub(super) fn fail_result(message: impl Into<String>) -> Value {
    let raw = message.into();
    let bounded = truncate_middle_utf8(&raw, 4_096);
    json!({
        "content": [{ "type": "text", "text": bounded }],
        "isError": true
    })
}

pub(super) fn format_elapsed_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1_000.0)
    }
}

pub(super) fn format_binary_bytes(bytes: u64) -> String {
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

pub(super) fn strip_win_verbatim_prefix(raw: &str) -> String {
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

/// 检测路径是否携带 Windows 设备或 verbatim 命名空间前缀（`\\.\`、`\\?\` 及其正斜杠变体 `//./`、`//?/`）。
pub(super) fn has_win_device_or_verbatim_prefix(raw: &str) -> bool {
    let b = raw.trim().as_bytes();
    b.len() >= 4
        && matches!(b[0], b'\\' | b'/')
        && matches!(b[1], b'\\' | b'/')
        && matches!(b[2], b'.' | b'?')
        && matches!(b[3], b'\\' | b'/')
}

fn normalize_slash_path(raw: &str) -> String {
    let stripped = strip_win_verbatim_prefix(raw).replace('\\', "/");
    if stripped.len() > 1 {
        let no_trail = stripped.trim_end_matches('/');
        if no_trail.is_empty() && stripped.starts_with('/') {
            return "/".to_string();
        }
        if no_trail.len() == 2
            && no_trail.as_bytes()[0].is_ascii_alphabetic()
            && no_trail.as_bytes()[1] == b':'
        {
            return format!("{no_trail}/");
        }
        if !no_trail.is_empty() {
            return no_trail.to_string();
        }
    }
    stripped
}

fn canonicalize_nearest_ancestor_inner(raw: &str, depth: usize) -> String {
    let norm_in = normalize_slash_path(raw);
    if norm_in.is_empty() || depth >= 16 {
        return norm_in;
    }
    let p = Path::new(&norm_in);
    if !p.is_absolute() {
        return norm_in;
    }
    if let Ok(canon) = std::fs::canonicalize(p) {
        return normalize_slash_path(&canon.to_string_lossy());
    }

    let mut tail: Vec<OsString> = Vec::new();
    let mut cursor = p;
    loop {
        if std::fs::symlink_metadata(cursor).is_ok_and(|m| m.file_type().is_symlink())
            && let Ok(link_target) = std::fs::read_link(cursor)
        {
            let mut resolved: PathBuf = if link_target.is_absolute() {
                link_target
            } else if let Some(parent) = cursor.parent() {
                parent.join(link_target)
            } else {
                link_target
            };
            for seg in tail.into_iter().rev() {
                resolved.push(seg);
            }
            return canonicalize_nearest_ancestor_inner(&resolved.to_string_lossy(), depth + 1);
        }

        let Some(name) = cursor.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        let Some(parent) = cursor.parent() else {
            break;
        };
        if parent.as_os_str().is_empty() {
            break;
        }
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            let mut resolved = canon_parent;
            for seg in tail.into_iter().rev() {
                resolved.push(seg);
            }
            return normalize_slash_path(&resolved.to_string_lossy());
        }
        cursor = parent;
    }

    norm_in
}

/// 从目标路径向上寻找最近的已存在祖先并调用 `std::fs::canonicalize`，
/// 剥离 Windows `\\?\`（将 `\\?\UNC\server\share` 转为 `\\server\share`）后拼回尚未创建的相对尾部，
/// 并统一分隔符（仅用于本机路径规范化，防止符号链接或 Windows 8.3 短名绕过沙箱与只读子目录规则）。
pub(super) fn canonicalize_nearest_ancestor(path: &str) -> String {
    canonicalize_nearest_ancestor_inner(path, 0)
}

/// 校验工具入参路径：拒绝空路径与易引发歧义的 Windows 盘符相对路径（如 `C:foo`）。
pub(super) fn validate_tool_path_input(raw: &str) -> Result<String, String> {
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

pub(super) fn is_cross_os_absolute(p: &str) -> bool {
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

pub(super) fn is_windows_style_root(root: &str) -> bool {
    let b = root.trim().as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
        || root.starts_with("\\\\")
        || root.starts_with("//")
}

/// 跨操作系统词法路径归一化（兼容 Windows 主控调度 Linux/macOS 节点，或 Linux 主控调度 Windows 节点）。
pub(super) fn lexical_resolve_cross_os(base_root: &str, input: &str) -> String {
    let clean_base = strip_win_verbatim_prefix(base_root);
    let trimmed_input = input.trim();
    // 原始路径若携带 Windows 设备或 verbatim 命名空间前缀（\\.\、\\?\、//./、//?/），
    // 禁止静默剥离或吞掉 `.` 段而掩盖非法前缀，原样保留交由安全校验准确拦截。
    if has_win_device_or_verbatim_prefix(trimmed_input) {
        let slash_out = trimmed_input.replace('\\', "/");
        return if is_windows_style_root(&clean_base) && base_root.contains('\\') {
            slash_out.replace('/', "\\")
        } else {
            slash_out
        };
    }

    let clean_input = strip_win_verbatim_prefix(trimmed_input);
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
            if stack.last().is_some_and(|s| *s != "..") {
                stack.pop();
            } else {
                // 越过根的 `..` 必须全部保留，禁止偶次 `..` 互相抵消而掩盖越根逃逸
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

pub(super) fn is_lexically_within(root: &str, target: &str, case_insensitive: bool) -> bool {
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

pub(super) fn display_rel_path(root: &str, target: &str) -> String {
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

/// 按真实规范化路径在本机 `allowed_paths` 中匹配最长命中的外部目录授权（同长度冲突时只读优先）。
pub(super) fn find_best_local_allowed_grant<'a>(
    allowed_paths: &'a [PathGrant],
    canon_target: &str,
    fold: bool,
) -> Option<&'a PathGrant> {
    let mut best: Option<(&'a PathGrant, usize)> = None;
    for grant in allowed_paths {
        let canon_grant = canonicalize_nearest_ancestor(&grant.path);
        if is_lexically_within(&canon_grant, canon_target, fold) {
            let len = canon_grant.len();
            let replace = match best {
                None => true,
                Some((prev_grant, prev_len)) => {
                    len > prev_len || (len == prev_len && grant.readonly && !prev_grant.readonly)
                }
            };
            if replace {
                best = Some((grant, len));
            }
        }
    }
    best.map(|(g, _)| g)
}

pub(super) fn resolve_access_root(
    base_root: &str,
    abs_path: &str,
    node_id: &str,
    allowed_paths: &[PathGrant],
    write_required: bool,
) -> Result<String, String> {
    // config.allowedPaths 仅作用于本机主控外部授权目录白名单
    if node_id == "local" {
        let canon_base = canonicalize_nearest_ancestor(base_root);
        let canon_target = canonicalize_nearest_ancestor(abs_path);
        let fold = is_windows_style_root(&canon_base)
            || is_windows_style_root(&canon_target)
            || cfg!(target_os = "macos");
        if is_lexically_within(&canon_base, &canon_target, fold) {
            return Ok(base_root.to_string());
        }
        if let Some(matched) = find_best_local_allowed_grant(allowed_paths, &canon_target, fold) {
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

pub(super) fn format_available_targets(config: &AppConfig) -> String {
    let allow_default = !config.effective_require_target_binding();
    let disable_local = config.effective_disable_local_executor();
    let mut items: Vec<(&String, &crate::config::TargetConfig)> = config
        .targets
        .iter()
        .filter(|(_, t)| !disable_local || t.node_id != "local")
        .collect();
    if !allow_default && items.is_empty() {
        return "当前尚未配置任何可用工作目标，请先在面板中添加远端设备节点工作目标".to_string();
    }
    let mut formatted: Vec<String> = Vec::with_capacity(items.len() + usize::from(allow_default));
    if allow_default {
        formatted.push(format!("default（默认工作区）: {}", config.root));
    }
    items.sort_by(|a, b| a.0.cmp(b.0));
    for (id, t) in items {
        let entry = match t.label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(label) => format!("{id}（{label}）"),
            None => id.clone(),
        };
        formatted.push(entry);
    }
    format!("当前可用工作目标：{}", formatted.join("、"))
}

#[derive(Debug, Clone, Default)]
pub struct PrevalidatedBuiltinTargets {
    pub initial_tid: Option<String>,
    pub immediate_scoped_attr: Option<(Option<String>, SubagentTargetScope)>,
    pub routing_rejected: bool,
}

impl PrevalidatedBuiltinTargets {
    fn rejected() -> Self {
        Self {
            initial_tid: None,
            immediate_scoped_attr: None,
            routing_rejected: true,
        }
    }
}

/// 在 `mcp.rs` 记录 `start_call` 与派发工具前统一做复合句柄校验与目标路由预检：
/// - `initial_tid` 仅在句柄语法合法且 `<base_target>` 命中已配置 `config.targets`（或未传/空串回退 `session.get_target()`）时返回规范目标 ID；
/// - `file_transfer` 与 `exec_file_transfer`、`history_db` 共用 `parse_file_transfer_target_handles`，双端 `#` 冲突或任一端非法时统一返回 `None`；
/// - 非 `target_bind` 工具携带有效 `#<subagent_scope>` 且目标路由校验通过时返回 `immediate_scoped_attr` 供单锁原子首触打标。
pub fn prevalidate_builtin_tool_targets(
    config: &AppConfig,
    session: &dyn SessionBindingContext,
    tool_name: &str,
    arguments: &Value,
) -> PrevalidatedBuiltinTargets {
    let Some(args) = arguments.as_object() else {
        return PrevalidatedBuiltinTargets::rejected();
    };
    let strict_opt_str = |key: &str| -> Result<Option<&str>, ()> {
        match args.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.as_str())),
            Some(_) => Err(()),
        }
    };

    if tool_name == "file_transfer" {
        let (Ok(src_raw), Ok(dst_raw)) = (
            strict_opt_str("src_target_id"),
            strict_opt_str("dst_target_id"),
        ) else {
            return PrevalidatedBuiltinTargets::rejected();
        };
        let Ok(ft) = parse_file_transfer_target_handles(src_raw, dst_raw) else {
            return PrevalidatedBuiltinTargets::rejected();
        };
        let resolve_endpoint_initial =
            |parsed_opt: Option<&crate::sessions::ParsedTargetHandle>| -> Option<String> {
                match parsed_opt {
                    None => session.get_target(),
                    Some(parsed) => {
                        if crate::config::is_reserved_default_target_id(&parsed.base_target) {
                            None
                        } else {
                            config
                                .targets
                                .get(&parsed.base_target)
                                .map(|t| t.id.clone())
                        }
                    }
                }
            };
        let src_base = ft.src.as_ref().map(|h| h.base_target.as_str());
        let dst_base = ft.dst.as_ref().map(|h| h.base_target.as_str());
        let both_routed = match (
            resolve_execution_target_required(config, session, src_base, "src_target_id"),
            resolve_execution_target_required(config, session, dst_base, "dst_target_id"),
        ) {
            (Ok(src_res), Ok(dst_res)) => Some(dst_res.target_id.or(src_res.target_id)),
            _ => None,
        };
        if let Some(scope) = ft.subagent_scope {
            let Some(preferred_tid) = both_routed else {
                return PrevalidatedBuiltinTargets::rejected();
            };
            return PrevalidatedBuiltinTargets {
                initial_tid: preferred_tid.clone(),
                immediate_scoped_attr: Some((preferred_tid, scope)),
                routing_rejected: false,
            };
        }
        let routing_rejected = both_routed.is_none();
        let initial_tid = both_routed.unwrap_or_else(|| {
            resolve_endpoint_initial(ft.dst.as_ref())
                .or_else(|| resolve_endpoint_initial(ft.src.as_ref()))
        });
        return PrevalidatedBuiltinTargets {
            initial_tid,
            immediate_scoped_attr: None,
            routing_rejected,
        };
    }

    let Ok(tid_raw) = strict_opt_str("target_id") else {
        return PrevalidatedBuiltinTargets::rejected();
    };
    let Ok(parsed_opt) = parse_optional_target_arg(tid_raw) else {
        return PrevalidatedBuiltinTargets::rejected();
    };

    if tool_name == "target_bind" {
        if args.get("clear").and_then(Value::as_bool) == Some(true) {
            return PrevalidatedBuiltinTargets::default();
        }
        let initial_tid = match parsed_opt {
            None => session.get_target(),
            Some(parsed) => {
                if crate::config::is_reserved_default_target_id(&parsed.base_target) {
                    None
                } else {
                    config
                        .targets
                        .get(&parsed.base_target)
                        .map(|t| t.id.clone())
                }
            }
        };
        return PrevalidatedBuiltinTargets {
            initial_tid,
            immediate_scoped_attr: None,
            routing_rejected: false,
        };
    }

    let resolved = if matches!(tool_name, "job_output" | "job_kill") {
        resolve_execution_target(config, session, tid_raw)
    } else {
        resolve_execution_target_required(config, session, tid_raw, "target_id")
    };
    let Ok(res) = resolved else {
        return PrevalidatedBuiltinTargets::rejected();
    };
    let immediate_scoped_attr = parsed_opt
        .and_then(|p| p.subagent_scope)
        .map(|sc| (res.target_id.clone(), sc));
    PrevalidatedBuiltinTargets {
        initial_tid: res.target_id,
        immediate_scoped_attr,
        routing_rejected: false,
    }
}

pub(super) fn resolve_execution_target(
    config: &AppConfig,
    session: &dyn SessionBindingContext,
    explicit_target_id: Option<&str>,
) -> Result<ResolvedTarget, String> {
    resolve_execution_target_inner(config, session, explicit_target_id, "target_id", false)
}

pub(super) fn resolve_execution_target_required(
    config: &AppConfig,
    session: &dyn SessionBindingContext,
    explicit_target_id: Option<&str>,
    param_name: &str,
) -> Result<ResolvedTarget, String> {
    resolve_execution_target_inner(config, session, explicit_target_id, param_name, true)
}

fn resolve_execution_target_inner(
    config: &AppConfig,
    session: &dyn SessionBindingContext,
    explicit_target_id: Option<&str>,
    param_name: &str,
    enforce_when_targets_non_empty: bool,
) -> Result<ResolvedTarget, String> {
    let parsed_explicit = parse_optional_target_arg(explicit_target_id)?;
    let explicit = parsed_explicit.as_ref().map(|p| p.base_target.as_str());
    let bound = session.get_target();
    let bound_ref = bound.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let chosen = explicit.or(bound_ref);

    if let Some(tid) = chosen {
        if crate::config::is_reserved_default_target_id(tid) {
            if config.effective_require_target_binding() {
                let avail_text = format_available_targets(config);
                let reason = if config.effective_disable_local_executor() {
                    "当前主控已禁用本机执行器，禁止使用保留工作目标 \"default\""
                } else {
                    "当前服务已开启强制目标绑定（requireTargetBinding），禁止使用保留工作目标 \"default\""
                };
                return Err(format!(
                    "{reason}。{avail_text}；请在 `{param_name}` 中传入已配置的命名工作目标。"
                ));
            }
            return Ok(ResolvedTarget {
                root: config.root.clone(),
                target_id: None,
                node_id: "local".to_string(),
                scope: config.root.clone(),
            });
        }
        let Some(target) = config.targets.get(tid) else {
            let avail_text = format_available_targets(config);
            return Err(format!(
                "工作目标 \"{tid}\" 不存在。{avail_text}；请使用 target_bind 切换或清除绑定，或检查 {param_name} 参数。"
            ));
        };
        if config.effective_disable_local_executor() && target.node_id == "local" {
            let avail_text = format_available_targets(config);
            return Err(format!(
                "当前主控已禁用本机执行器，禁止访问绑定在本机的工作目标 \"{tid}\"。{avail_text}。"
            ));
        }
        return Ok(ResolvedTarget {
            root: target.path.clone(),
            target_id: Some(target.id.clone()),
            node_id: target.node_id.clone(),
            scope: target.id.clone(),
        });
    }

    if session.is_default_target_bound() {
        if config.effective_require_target_binding() {
            let avail_text = format_available_targets(config);
            let reason = if config.effective_disable_local_executor() {
                "当前主控已禁用本机执行器，本会话的保留工作目标 \"default\" 绑定已失效"
            } else {
                "当前服务已开启强制目标绑定（requireTargetBinding），本会话的保留工作目标 \"default\" 绑定已失效"
            };
            return Err(format!(
                "{reason}。{avail_text}；请重新调用 target_bind 绑定命名工作目标或在 `{param_name}` 中显式传入。"
            ));
        }
        return Ok(ResolvedTarget {
            root: config.root.clone(),
            target_id: None,
            node_id: "local".to_string(),
            scope: config.root.clone(),
        });
    }

    if enforce_when_targets_non_empty && !config.targets.is_empty() {
        let avail_text = format_available_targets(config);
        return Err(format!(
            "缺少必填工作目标参数 `{param_name}`，且当前会话未绑定有效工作目标。请在参数中显式传入 `{param_name}`（或先调用 target_bind 绑定）。{avail_text}。"
        ));
    }

    if config.effective_require_target_binding() {
        let avail_text = format_available_targets(config);
        let reason = if config.effective_disable_local_executor() {
            "当前主控已禁用本机执行器，请先调用 target_bind 绑定远端设备节点工作目标"
        } else {
            "当前服务已开启强制目标绑定（requireTargetBinding），请先调用 target_bind 绑定工作目标"
        };
        return Err(format!(
            "{reason}，或在工具参数中显式传入 `{param_name}`。{avail_text}。"
        ));
    }

    Ok(ResolvedTarget {
        root: config.root.clone(),
        target_id: None,
        node_id: "local".to_string(),
        scope: config.root.clone(),
    })
}

pub(super) fn check_allowed_keys(args: &Map<String, Value>, allowed: &[&str]) -> Result<(), String> {
    let mut unknown = Vec::new();
    for k in args.keys() {
        if !allowed.contains(&k.as_str()) {
            unknown.push(k.as_str());
        }
    }
    if unknown.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "包含未识别的参数键名：{}（Allowed parameters: {}）",
            unknown.join(", "),
            allowed.join(", ")
        ))
    }
}

pub(super) fn req_str<'a>(args: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("缺少必填字符串参数: {key}"))
}

pub(super) fn opt_str<'a>(args: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(format!("参数 {key} 必须是字符串")),
    }
}

pub(super) fn opt_bool(args: &Map<String, Value>, key: &str) -> Result<Option<bool>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(format!("参数 {key} 必须是布尔值")),
    }
}

pub(super) fn opt_i64(args: &Map<String, Value>, key: &str) -> Result<Option<i64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .ok_or_else(|| format!("参数 {key} 必须是整数"))
            .map(Some),
    }
}

pub(super) fn opt_u64_range(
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

pub(super) fn append_recoverable_hint(tool_name: &str, err: &str) -> String {
    if err.contains("区间重叠") {
        format!(
            "{err}\nHint: Merge overlapping `edits` hunks or adjust `old_string` context so each hunk targets a disjoint byte range."
        )
    } else if err.contains("edits[") {
        format!(
            "{err}\nHint: Call `read` on the target lines for the failing `edits[i]` hunk, exclude line-number prefixes, or set `replace_all: true` on that hunk if replacing multiple occurrences."
        )
    } else if err.contains("old_string") || err.contains("不是唯一") || err.contains("未在文件中找到") {
        format!(
            "{err}\nHint: Call `read` on the target lines first, exclude line-number prefixes, or pass `replace_all: true` if replacing multiple occurrences."
        )
    } else if err.contains("路径越界")
        || err.contains("超出根目录")
        || err.contains("越出沙箱")
        || err.contains("不在沙箱")
        || err.contains("超出允许")
        || err.contains("超出节点授权范围")
        || err.contains("路径白名单拒绝访问")
    {
        format!(
            "{err}\nHint: Verify the workspace root or switch targets using `target_bind` (or pass an authorized `target_id`)."
        )
    } else if matches!(tool_name, "job_output" | "job_kill")
        && (err.contains("后台任务") || err.contains("job"))
        && err.contains("不存在")
    {
        format!(
            "{err}\nHint: Call `job_output` without `job_id` to inspect active and recent job IDs."
        )
    } else if (err.contains("文件")
        || err.contains("路径")
        || err.contains("目录")
        || err.contains("搜索起点"))
        && err.contains("不存在")
    {
        format!(
            "{err}\nHint: Use `glob` to locate the exact path inside the workspace before reading or editing."
        )
    } else {
        err.to_string()
    }
}

pub(super) fn unwrap_exec_response(tool_name: &str, res: Result<Value, String>) -> Result<Value, String> {
    let val = res.map_err(|e| append_recoverable_hint(tool_name, &e))?;
    if val.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(val)
    } else {
        let raw_err = val
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("执行器返回未知错误");
        Err(append_recoverable_hint(tool_name, raw_err))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexical_resolve_cross_os_preserves_even_root_escape_dotdot_segments() {
        assert_eq!(lexical_resolve_cross_os("/", "../../etc/passwd"), "/../../etc/passwd");
        assert_eq!(
            lexical_resolve_cross_os("/", "../../../../etc/shadow"),
            "/../../../../etc/shadow"
        );
        assert_eq!(
            lexical_resolve_cross_os("D:/repo", "../../../Windows/System32"),
            "D:/../../Windows/System32"
        );
        assert_eq!(
            lexical_resolve_cross_os("D:/repo", "../../../../Windows/System32"),
            "D:/../../../Windows/System32"
        );
        // 正常范围内的相对回退仍正确折叠
        assert_eq!(lexical_resolve_cross_os("D:/repo", "a/b/../c"), "D:/repo/a/c");
        assert_eq!(lexical_resolve_cross_os("/srv/repo", "a/b/../c"), "/srv/repo/a/c");
    }

    #[test]
    fn lexical_resolve_cross_os_preserves_windows_device_and_verbatim_prefixes() {
        for (base, raw, expected) in [
            ("D:/repo", r"\\.\PhysicalDrive0", "//./PhysicalDrive0"),
            (r"D:\repo", r"\\.\PhysicalDrive0", r"\\.\PhysicalDrive0"),
            ("D:/repo", "//./COM1", "//./COM1"),
            ("D:/repo", r"\\?\C:\Windows\System32", "//?/C:/Windows/System32"),
            ("D:/repo", "//?/C:/Windows/System32", "//?/C:/Windows/System32"),
            ("/workspace", r"\\.\PhysicalDrive0", "//./PhysicalDrive0"),
            ("/workspace", "//?/etc/passwd", "//?/etc/passwd"),
        ] {
            let resolved = lexical_resolve_cross_os(base, raw);
            assert_eq!(resolved, expected, "base={base}, raw={raw}");
            assert!(
                has_win_device_or_verbatim_prefix(&resolved),
                "设备/verbatim 前缀不得被静默吞掉: {resolved}"
            );
        }
    }

    #[test]
    fn canonicalize_nearest_ancestor_enforces_local_readonly_subdir_through_missing_leaf_and_symlink() {
        let tmp = std::env::temp_dir().join(format!(
            "nexus-formatting-canon-test-{}-{}",
            std::process::id(),
            crate::oauth::now_ms()
        ));
        let ws = tmp.join("ws");
        let allowed_rw = tmp.join("allowed_rw");
        let ro_sub = allowed_rw.join("readonly_sub");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&ro_sub).unwrap();

        let grants = vec![
            PathGrant {
                path: allowed_rw.to_string_lossy().into_owned(),
                readonly: false,
                label: None,
            },
            PathGrant {
                path: ro_sub.to_string_lossy().into_owned(),
                readonly: true,
                label: None,
            },
        ];

        // 尚未创建的深层相对路径仍正确归并到只读子目录并拒绝写入
        let deep_missing = ro_sub.join("nested").join("new_file.txt");
        let canon_missing = canonicalize_nearest_ancestor(&deep_missing.to_string_lossy());
        assert!(canon_missing.ends_with("/readonly_sub/nested/new_file.txt"));
        assert!(resolve_access_root(
            &ws.to_string_lossy(),
            &deep_missing.to_string_lossy(),
            "local",
            &grants,
            true,
        )
        .is_err());
        assert!(resolve_access_root(
            &ws.to_string_lossy(),
            &deep_missing.to_string_lossy(),
            "local",
            &grants,
            false,
        )
        .is_ok());

        // 若当前环境支持创建目录符号链接，验证 RW 父目录内指向 RO 子目录的符号链接无法绕过只读规则
        let link_to_ro = allowed_rw.join("alias_to_ro");
        #[cfg(windows)]
        let sym_ok = std::os::windows::fs::symlink_dir(&ro_sub, &link_to_ro).is_ok();
        #[cfg(unix)]
        let sym_ok = std::os::unix::fs::symlink(&ro_sub, &link_to_ro).is_ok();
        if sym_ok {
            let via_link = link_to_ro.join("bypass.txt");
            let err = resolve_access_root(
                &ws.to_string_lossy(),
                &via_link.to_string_lossy(),
                "local",
                &grants,
                true,
            )
            .expect_err("经由 RW 目录内符号链接访问 RO 子目录必须拒绝写入");
            assert!(err.contains("只读模式"), "报错应明确指出只读模式: {err}");
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
