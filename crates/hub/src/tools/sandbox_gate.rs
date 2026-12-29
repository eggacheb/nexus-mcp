//! 跨目录沙箱访问交互式弹窗闸门（供 `read`/`write`/`edit`/`glob`/`grep`/`bash`/`job_start`/`file_transfer` 共用）：
//! 1. 目标路径在当前绑定工作区或 `allowed_paths` 内时零开销直接放行；
//! 2. 越出当前工作区时，先校验安全硬边界（禁用本机执行器、非法设备/越根路径、离线或受限远端节点白名单）；
//! 3. 检查 30 分钟同节点目录级授权缓存（读授权不越权覆盖写/执行）；
//! 4. 未命中缓存且存在交互面板时，挂起并呼出客户端审批小窗等待用户决策（`allow_once` / `allow_session` / `deny`）；
//! 5. 无面板 `--stdio` 模式保持原有硬拦截，不破坏无头调用语义。

use std::path::{Component, Path};

use serde_json::json;

use crate::approvals::{ApprovalCreateParams, ApprovalKind, ApprovalOutcome, normalize_scope_key};
use crate::config::AppConfig;

use super::formatting::{
    is_lexically_within, is_windows_style_root, resolve_access_root, strip_win_verbatim_prefix,
};
use super::{BuiltinToolsEnv, ResolvedTarget};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PathTargetHint {
    /// 目标可能是文件或目录（如 `read`、`grep`）
    FileOrDir,
    /// 目标必定是文件（如 `write`、`edit`、`file_transfer`）
    File,
    /// 目标必定是目录（如 `glob`、`bash` cwd、`job_start` cwd）
    Directory,
}

#[derive(Debug, Clone)]
struct SandboxAccessPlan {
    /// 展示给用户并用于 `allow_session` 30 分钟缓存的授权范围
    grant_scope: String,
    /// 实际传给执行器的沙箱根（必须已存在或指向文件父目录，防止 `resolve_root` 失败）
    exec_root: String,
    /// 为 true 时 30 分钟放行仅匹配精确路径（用于系统根 `/` 或盘符根 `D:/` 下的直属项）
    exact_scope_only: bool,
}

const PROJECT_MARKERS: &[&str] = &[
    ".git",
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "CMakeLists.txt",
    "Makefile",
];

const EXTENSIONLESS_FILE_NAMES: &[&str] = &[
    "readme",
    "license",
    "makefile",
    "dockerfile",
    "cmakelists",
    "gemfile",
    "rakefile",
    "procfile",
    "justfile",
    "vagrantfile",
];

fn normalize_slashes(raw: &str) -> String {
    let cleaned = strip_win_verbatim_prefix(raw).replace('\\', "/");
    if cleaned.len() > 1 {
        let trimmed = cleaned.trim_end_matches('/');
        if trimmed.len() == 2
            && trimmed.as_bytes()[0].is_ascii_alphabetic()
            && trimmed.as_bytes()[1] == b':'
        {
            return format!("{trimmed}/");
        }
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    cleaned
}

pub(super) fn is_filesystem_root(raw: &str) -> bool {
    let s = normalize_slashes(raw);
    if s.is_empty() || s == "/" {
        return true;
    }
    let b = s.as_bytes();
    if b.len() <= 3
        && b.len() >= 2
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b.len() == 2 || b[2] == b'/')
    {
        return true;
    }
    if let Some(unc) = s.strip_prefix("//") {
        let segs: Vec<&str> = unc.split('/').filter(|p| !p.is_empty()).collect();
        return segs.len() <= 2;
    }
    false
}

fn parent_path_cross_os(raw: &str) -> Option<String> {
    let s = normalize_slashes(raw);
    if is_filesystem_root(&s) {
        return None;
    }
    let idx = s.rfind('/')?;
    if idx == 0 {
        return Some("/".to_string());
    }
    let prefix = &s[..idx];
    let pb = prefix.as_bytes();
    if pb.len() == 2 && pb[0].is_ascii_alphabetic() && pb[1] == b':' {
        return Some(format!("{prefix}/"));
    }
    if prefix == "/" || prefix == "//" {
        return None;
    }
    Some(prefix.to_string())
}

fn has_unsafe_path_shape(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    let b = trimmed.as_bytes();
    if b.len() >= 4
        && matches!(b[0], b'\\' | b'/')
        && matches!(b[1], b'\\' | b'/')
        && matches!(b[2], b'.' | b'?')
        && matches!(b[3], b'\\' | b'/')
    {
        return true;
    }
    let slash = trimmed.replace('\\', "/");
    if slash.split('/').any(|seg| seg == "..") {
        return true;
    }
    if cfg!(windows) && is_windows_style_root(trimmed) {
        for comp in Path::new(trimmed).components() {
            if let Component::Normal(seg) = comp {
                let name = seg.to_string_lossy();
                if name.contains(':') || name.ends_with(' ') || name.ends_with('.') {
                    return true;
                }
                let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
                if matches!(
                    stem.to_ascii_uppercase().as_str(),
                    "CON"
                        | "PRN"
                        | "AUX"
                        | "NUL"
                        | "COM1"
                        | "COM2"
                        | "COM3"
                        | "COM4"
                        | "COM5"
                        | "COM6"
                        | "COM7"
                        | "COM8"
                        | "COM9"
                        | "LPT1"
                        | "LPT2"
                        | "LPT3"
                        | "LPT4"
                        | "LPT5"
                        | "LPT6"
                        | "LPT7"
                        | "LPT8"
                        | "LPT9"
                ) {
                    return true;
                }
            }
        }
    }
    false
}

fn encloses_existing_target(candidate: &str, config: &AppConfig, current_root: &str, fold: bool) -> bool {
    if is_lexically_within(candidate, current_root, fold) {
        return true;
    }
    if is_lexically_within(candidate, &config.root, fold) {
        return true;
    }
    config
        .targets
        .values()
        .any(|t| t.node_id == "local" && is_lexically_within(candidate, &t.path, fold))
}

fn has_project_marker(dir: &Path) -> bool {
    PROJECT_MARKERS.iter().any(|m| dir.join(m).exists())
}

fn nearest_existing_local_dir(start: &str) -> Option<String> {
    let mut cur = normalize_slashes(start);
    for _ in 0..32 {
        let p = Path::new(&cur);
        if p.is_dir() {
            return Some(cur);
        }
        let Some(parent) = parent_path_cross_os(&cur) else {
            return Path::new(&cur).is_dir().then_some(cur);
        };
        cur = parent;
    }
    None
}

fn first_missing_dir_under(existing_root: &str, deep_dir: &str) -> String {
    let mut cur = normalize_slashes(deep_dir);
    let root_norm = normalize_scope_key(existing_root);
    for _ in 0..32 {
        let Some(parent) = parent_path_cross_os(&cur) else {
            break;
        };
        if normalize_scope_key(&parent) == root_norm {
            return cur;
        }
        cur = parent;
    }
    normalize_slashes(deep_dir)
}

fn infer_local_project_root(
    start_dir: &str,
    config: &AppConfig,
    current_root: &str,
    fold: bool,
) -> String {
    let mut cur = normalize_slashes(start_dir);
    for _ in 0..4 {
        if is_filesystem_root(&cur) || encloses_existing_target(&cur, config, current_root, fold) {
            break;
        }
        if has_project_marker(Path::new(&cur)) {
            return cur;
        }
        let Some(parent) = parent_path_cross_os(&cur) else {
            break;
        };
        if is_filesystem_root(&parent) || encloses_existing_target(&parent, config, current_root, fold) {
            break;
        }
        cur = parent;
    }
    normalize_slashes(start_dir)
}

fn remote_segment_looks_like_file(raw_path: &str) -> bool {
    if raw_path.ends_with('/') || raw_path.ends_with('\\') {
        return false;
    }
    let norm = normalize_slashes(raw_path);
    let seg = norm.rsplit('/').next().unwrap_or("");
    if seg.is_empty() {
        return false;
    }
    let lower = seg.to_ascii_lowercase();
    if EXTENSIONLESS_FILE_NAMES.contains(&lower.as_str()) {
        return true;
    }
    if let Some(dot_idx) = seg.rfind('.')
        && dot_idx > 0
        && dot_idx + 1 < seg.len()
    {
        return true;
    }
    false
}

fn plan_sandbox_access(
    config: &AppConfig,
    resolved: &ResolvedTarget,
    abs_path: &str,
    hint: PathTargetHint,
) -> SandboxAccessPlan {
    let norm_abs = normalize_slashes(abs_path);
    let fold = is_windows_style_root(&resolved.root)
        || is_windows_style_root(&norm_abs)
        || cfg!(target_os = "macos");

    if is_filesystem_root(&norm_abs) {
        return SandboxAccessPlan {
            grant_scope: norm_abs.clone(),
            exec_root: norm_abs,
            exact_scope_only: true,
        };
    }

    if resolved.node_id == "local" {
        let path_obj = Path::new(&norm_abs);
        let treat_as_dir = match hint {
            PathTargetHint::Directory => true,
            PathTargetHint::File => false,
            PathTargetHint::FileOrDir => path_obj.is_dir(),
        };

        let base_dir = if treat_as_dir {
            norm_abs.clone()
        } else {
            parent_path_cross_os(&norm_abs).unwrap_or_else(|| norm_abs.clone())
        };

        if is_filesystem_root(&base_dir) {
            return SandboxAccessPlan {
                grant_scope: norm_abs,
                exec_root: base_dir,
                exact_scope_only: true,
            };
        }

        if Path::new(&base_dir).is_dir() {
            let inferred = infer_local_project_root(&base_dir, config, &resolved.root, fold);
            return SandboxAccessPlan {
                grant_scope: inferred.clone(),
                exec_root: inferred,
                exact_scope_only: false,
            };
        }

        // 目标父目录尚未创建（如 write 新建深层文件）：执行根回落到最近已存在目录，但授权范围收紧到首层待建目录
        if let Some(existing_anc) = nearest_existing_local_dir(&base_dir) {
            let scoped = first_missing_dir_under(&existing_anc, &base_dir);
            return SandboxAccessPlan {
                grant_scope: scoped,
                exec_root: existing_anc,
                exact_scope_only: false,
            };
        }

        return SandboxAccessPlan {
            grant_scope: base_dir.clone(),
            exec_root: base_dir,
            exact_scope_only: false,
        };
    }

    // 远端设备节点：无法在主控侧直接 stat 远端磁盘，按工具语义推导目录边界
    let base_dir = match hint {
        PathTargetHint::Directory => norm_abs.clone(),
        PathTargetHint::File => parent_path_cross_os(&norm_abs).unwrap_or_else(|| norm_abs.clone()),
        PathTargetHint::FileOrDir => {
            if remote_segment_looks_like_file(&norm_abs) {
                parent_path_cross_os(&norm_abs).unwrap_or_else(|| norm_abs.clone())
            } else {
                norm_abs.clone()
            }
        }
    };

    if is_filesystem_root(&base_dir) {
        return SandboxAccessPlan {
            grant_scope: norm_abs,
            exec_root: base_dir,
            exact_scope_only: true,
        };
    }

    SandboxAccessPlan {
        grant_scope: base_dir.clone(),
        exec_root: base_dir,
        exact_scope_only: false,
    }
}

fn resolve_exec_root_for_cached_grant(
    node_id: &str,
    granted_scope: &str,
    exact_only: bool,
    abs_path: &str,
    hint: PathTargetHint,
) -> String {
    let norm_grant = normalize_slashes(granted_scope);
    if exact_only {
        if node_id == "local" && Path::new(&norm_grant).is_dir() {
            return norm_grant;
        }
        return match hint {
            PathTargetHint::Directory => norm_grant,
            PathTargetHint::File | PathTargetHint::FileOrDir => {
                parent_path_cross_os(&norm_grant).unwrap_or(norm_grant)
            }
        };
    }
    if node_id == "local" {
        if Path::new(&norm_grant).is_dir() {
            return norm_grant;
        }
        if let Some(anc) = nearest_existing_local_dir(&norm_grant) {
            return anc;
        }
        if let Some(anc) = nearest_existing_local_dir(abs_path) {
            return anc;
        }
    }
    norm_grant
}

fn approval_copy_for_tool(tool_name: &str, write_required: bool) -> (&'static str, &'static str) {
    match (tool_name, write_required) {
        ("bash" | "job_start", _) => ("跨目录执行授权", "工作目录超出当前工作区沙箱"),
        (_, true) => ("跨目录写入授权", "写入目标超出当前工作区沙箱"),
        (_, false) => ("跨目录读取授权", "目标路径超出当前工作区沙箱"),
    }
}

/// 解析访问根目录；若路径超出当前工作区且未在静态白名单内，则在交互模式下通过客户端弹窗请求授权。
pub(super) async fn resolve_or_approve_access_root(
    env: &BuiltinToolsEnv<'_>,
    tool_name: &str,
    resolved: &ResolvedTarget,
    abs_path: &str,
    write_required: bool,
    hint: PathTargetHint,
) -> Result<String, String> {
    let fold = is_windows_style_root(&resolved.root)
        || is_windows_style_root(abs_path)
        || cfg!(target_os = "macos");

    // 1. 已在当前绑定工作区内，零开销直接放行
    if is_lexically_within(&resolved.root, abs_path, fold) {
        return Ok(resolved.root.clone());
    }

    // 2. 先走既有静态外部授权白名单（allowed_paths）校验
    if resolved.node_id == "local" {
        let mut best_grant = None;
        for grant in &env.config.allowed_paths {
            if is_lexically_within(&grant.path, abs_path, fold)
                && best_grant.is_none_or(|b: &nexus_executor::PathGrant| grant.path.len() > b.path.len())
            {
                best_grant = Some(grant);
            }
        }
        if best_grant.is_some() {
            return resolve_access_root(
                &resolved.root,
                abs_path,
                &resolved.node_id,
                &env.config.allowed_paths,
                write_required,
            );
        }
    }

    // 3. 安全硬边界：禁用本机执行器、非法路径形态、远端节点离线或受限节点白名单外均不弹窗
    if resolved.node_id == "local" && env.config.effective_disable_local_executor() {
        return Ok(resolved.root.clone());
    }
    if has_unsafe_path_shape(abs_path) {
        return Ok(resolved.root.clone());
    }
    if resolved.node_id != "local" {
        if !env.router.node_hub().is_node_online(&resolved.node_id) {
            return Err(format!(
                "远端设备节点 \"{}\" 当前不在线，无法访问路径",
                resolved.node_id
            ));
        }
        if let Some(node_cfg) = env.config.nodes.get(&resolved.node_id)
            && node_cfg.restricted
        {
            let mut matched = None;
            for grant in &node_cfg.grants {
                if is_lexically_within(&grant.path, abs_path, fold)
                    && matched.is_none_or(|b: &nexus_executor::PathGrant| grant.path.len() > b.path.len())
                {
                    matched = Some(grant);
                }
            }
            let Some(m) = matched else {
                return Ok(resolved.root.clone());
            };
            if write_required && m.readonly {
                return Ok(resolved.root.clone());
            }
        }
    }

    let sid_full = env
        .session
        .session_id()
        .unwrap_or_else(|| "stdio".to_string());
    let sid_short: String = sid_full.chars().take(8).collect();

    // 4. 命中 30 分钟跨目录授权缓存直接放行
    if let Some((granted_scope, exact_only)) =
        env.approvals
            .find_sandbox_grant(&resolved.node_id, abs_path, write_required)
    {
        env.logs.info(
            "approval.sandbox_cached_allow",
            &[
                ("sid", json!(sid_short)),
                ("tool", json!(tool_name)),
                ("scope", json!(granted_scope)),
                ("write", json!(write_required)),
            ],
        );
        return Ok(resolve_exec_root_for_cached_grant(
            &resolved.node_id,
            &granted_scope,
            exact_only,
            abs_path,
            hint,
        ));
    }

    // 5. 无面板 stdio 模式不弹窗，回落执行器侧标准越界拒绝
    let Some(broker) = env.approvals_opt() else {
        return Ok(resolved.root.clone());
    };

    let plan = plan_sandbox_access(env.config, resolved, abs_path, hint);
    let (matched_rule, reason) = approval_copy_for_tool(tool_name, write_required);

    let node_label = if resolved.node_id == "local" {
        "本机主控".to_string()
    } else {
        env.config
            .nodes
            .get(&resolved.node_id)
            .map(|n| {
                if n.label.trim().is_empty() {
                    n.id.clone()
                } else {
                    n.label.clone()
                }
            })
            .unwrap_or_else(|| resolved.node_id.clone())
    };
    let meta = env.session.get_meta();
    let target_label = resolved
        .target_id
        .as_ref()
        .and_then(|tid| env.config.targets.get(tid))
        .and_then(|t| t.label.clone());
    let timeout_sec = env.config.command_policy.approval_timeout_sec.clamp(15, 600);
    let norm_abs = normalize_slashes(abs_path);

    env.logs.warn(
        "approval.sandbox_pending",
        &[
            ("sid", json!(sid_short)),
            ("tool", json!(tool_name)),
            ("node", json!(resolved.node_id)),
            ("path", json!(norm_abs)),
            ("scope", json!(plan.grant_scope)),
            ("write", json!(write_required)),
        ],
    );

    let outcome = broker
        .wait_for_approval(
            ApprovalCreateParams {
                kind: ApprovalKind::SandboxAccess,
                tool_name: tool_name.to_string(),
                session_id: sid_full,
                agent_role: meta.agent_role,
                is_subagent: meta.is_subagent == Some(true),
                node_id: resolved.node_id.clone(),
                node_label,
                scope_key: normalize_scope_key(&plan.grant_scope),
                target_id: resolved.target_id.clone(),
                target_label,
                cwd: resolved.root.clone(),
                shell_kind: tool_name.to_string(),
                raw_command: format!("{tool_name} {norm_abs}"),
                matched_rule: matched_rule.to_string(),
                reason: reason.to_string(),
                hits: Vec::new(),
                target_path: Some(norm_abs.clone()),
                grant_scope: Some(plan.grant_scope.clone()),
                write_required,
                exact_scope_only: plan.exact_scope_only,
            },
            timeout_sec,
        )
        .await;

    match outcome {
        ApprovalOutcome::Allowed(kind) => {
            env.logs.info(
                "approval.sandbox_allowed",
                &[
                    ("sid", json!(sid_short)),
                    ("tool", json!(tool_name)),
                    ("mode", json!(kind)),
                    ("scope", json!(plan.grant_scope)),
                ],
            );
            Ok(plan.exec_root)
        }
        ApprovalOutcome::Denied { note } => {
            env.logs.warn(
                "approval.sandbox_denied",
                &[
                    ("sid", json!(sid_short)),
                    ("tool", json!(tool_name)),
                    ("path", json!(norm_abs)),
                ],
            );
            let extra = note
                .as_deref()
                .map(|n| format!("\n用户备注: {n}"))
                .unwrap_or_default();
            Err(format!(
                "用户在审批小窗中拒绝跨目录访问：{norm_abs}（请求范围：{}）。{extra}\n请尊重用户决策，不要重复尝试访问该未授权目录。",
                plan.grant_scope
            ))
        }
        ApprovalOutcome::TimedOut => {
            env.logs.warn(
                "approval.sandbox_timeout",
                &[
                    ("sid", json!(sid_short)),
                    ("tool", json!(tool_name)),
                    ("path", json!(norm_abs)),
                ],
            );
            Err(format!(
                "等待跨目录访问授权超时（{timeout_sec} 秒未操作，目标路径：{norm_abs}），已拒绝访问。请提醒用户在 Nexus MCP 审批小窗确认后再试。"
            ))
        }
        ApprovalOutcome::Cancelled => Err("跨目录访问授权请求已取消，未执行操作。".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filesystem_root_and_parent_cross_os_guards() {
        assert!(is_filesystem_root("/"));
        assert!(is_filesystem_root("D:/"));
        assert!(is_filesystem_root("D:\\"));
        assert!(is_filesystem_root("D:"));
        assert!(is_filesystem_root("//server/share"));
        assert!(!is_filesystem_root("D:/projects/docs"));
        assert!(!is_filesystem_root("/opt/docs"));

        assert_eq!(
            parent_path_cross_os("D:/projects/docs/README.md").as_deref(),
            Some("D:/projects/docs")
        );
        assert_eq!(
            parent_path_cross_os("D:/orphan.txt").as_deref(),
            Some("D:/")
        );
        assert_eq!(parent_path_cross_os("D:/"), None);
        assert_eq!(parent_path_cross_os("/etc/hosts").as_deref(), Some("/etc"));
        assert_eq!(parent_path_cross_os("/foo.txt").as_deref(), Some("/"));
        assert_eq!(parent_path_cross_os("/"), None);
    }

    #[test]
    fn unsafe_path_shapes_never_prompt() {
        assert!(has_unsafe_path_shape("D:/../secret"));
        assert!(has_unsafe_path_shape("/../etc/passwd"));
        assert!(has_unsafe_path_shape(r"\\.\PhysicalDrive0"));
        assert!(!has_unsafe_path_shape("D:/projects/docs/README.md"));
        assert!(!has_unsafe_path_shape("/home/alice/docs/README.md"));
    }
}
