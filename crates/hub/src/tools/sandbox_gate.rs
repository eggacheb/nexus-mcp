//! 跨目录沙箱访问交互式弹窗闸门（供 `read`/`write`/`edit`/`glob`/`grep`/`bash`/`job_start`/`file_transfer` 共用）：
//! 1. 目标路径在当前绑定工作区或 `allowed_paths` 内时零开销直接放行；
//! 2. 越出当前工作区时，先校验安全硬边界（禁用本机执行器、非法设备/越根路径、离线或受限远端节点白名单）；
//! 3. 检查 30 分钟同节点目录级授权缓存（读授权不越权覆盖写/执行）；
//! 4. 未命中缓存且存在交互面板时，挂起并呼出客户端审批小窗等待用户决策（`allow_once` / `allow_session` / `deny`）；
//! 5. 无面板 `--stdio` 模式保持原有硬拦截，不破坏无头调用语义。

use std::path::{Component, Path};

use serde_json::json;

use crate::approvals::{
    ApprovalCreateParams, ApprovalKind, ApprovalOutcome, SandboxAccessKind,
    normalize_scope_key_for_node,
};
use crate::config::AppConfig;

use super::formatting::{
    canonicalize_nearest_ancestor, find_best_local_allowed_grant,
    has_win_device_or_verbatim_prefix, is_lexically_within, is_windows_style_root,
    resolve_access_root, strip_win_verbatim_prefix,
};
use super::sensitive_path::detect_sensitive_path;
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
    ".gclient",
    ".gclient_entries",
    ".repo",
    "Cargo.toml",
    "package.json",
    "pnpm-workspace.yaml",
    "pyproject.toml",
    "go.mod",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "CMakeLists.txt",
    "WORKSPACE",
    "MODULE.bazel",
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
    if has_win_device_or_verbatim_prefix(trimmed) {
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
    let canon_current = canonicalize_nearest_ancestor(current_root);
    if is_lexically_within(candidate, &canon_current, fold) {
        return true;
    }
    let canon_cfg_root = canonicalize_nearest_ancestor(&config.root);
    if is_lexically_within(candidate, &canon_cfg_root, fold) {
        return true;
    }
    config.targets.values().any(|t| {
        t.node_id == "local"
            && is_lexically_within(candidate, &canonicalize_nearest_ancestor(&t.path), fold)
    })
}

fn has_project_marker(dir: &Path) -> bool {
    PROJECT_MARKERS.iter().any(|m| dir.join(m).exists())
}

fn nearest_existing_local_dir(start: &str) -> Option<String> {
    let mut cur = canonicalize_nearest_ancestor(start);
    for _ in 0..32 {
        let p = Path::new(&cur);
        if p.is_dir() {
            return Some(canonicalize_nearest_ancestor(&cur));
        }
        let Some(parent) = parent_path_cross_os(&cur) else {
            return Path::new(&cur)
                .is_dir()
                .then(|| canonicalize_nearest_ancestor(&cur));
        };
        cur = parent;
    }
    None
}

fn first_missing_dir_under(existing_root: &str, deep_dir: &str) -> String {
    let mut cur = canonicalize_nearest_ancestor(deep_dir);
    let root_norm = normalize_scope_key_for_node("local", existing_root);
    for _ in 0..32 {
        let Some(parent) = parent_path_cross_os(&cur) else {
            break;
        };
        if normalize_scope_key_for_node("local", &parent) == root_norm {
            return cur;
        }
        cur = parent;
    }
    canonicalize_nearest_ancestor(deep_dir)
}

fn is_reserved_container_dir(raw: &str) -> bool {
    let lower = normalize_scope_key_for_node("local", raw).trim_end_matches('/').to_ascii_lowercase();
    if matches!(lower.as_str(), "c:/users" | "c:/windows" | "c:/program files" | "c:/program files (x86)" | "/tmp" | "/var" | "/etc" | "/usr") {
        return true;
    }
    if lower.ends_with("/appdata/local") || lower.ends_with("/appdata/roaming") || lower.ends_with("/appdata/local/temp") {
        return true;
    }
    let tmp_norm = normalize_scope_key_for_node("local", &std::env::temp_dir().to_string_lossy()).trim_end_matches('/').to_ascii_lowercase();
    if !tmp_norm.is_empty() && lower == tmp_norm {
        return true;
    }
    for var in ["HOME", "USERPROFILE"] {
        if let Ok(val) = std::env::var(var) {
            let base = normalize_scope_key_for_node("local", val.trim()).trim_end_matches('/').to_ascii_lowercase();
            if !base.is_empty() && (lower == base || ["desktop", "documents", "downloads", "appdata", "library", ".config"].iter().any(|sub| lower == format!("{base}/{sub}"))) {
                return true;
            }
        }
    }
    false
}

fn infer_container_project_root(start_dir: &str) -> Option<String> {
    const CC: &[&str] = &["github", "gitlab", "projects", "project", "work", "workspace", "repos", "repo", "code", "dev", "src"];
    let norm = normalize_slashes(start_dir);
    let trimmed = norm.trim_end_matches('/');
    let b = trimmed.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/' {
        let segs: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
        if segs[0].to_ascii_lowercase() != "c:" && segs.len() >= 3 && CC.contains(&segs[1].to_ascii_lowercase().as_str()) {
            return Some(format!("{}/{}/{}", segs[0], segs[1], segs[2]));
        }
    }
    for var in ["HOME", "USERPROFILE"] {
        if let Ok(val) = std::env::var(var) {
            let h = normalize_slashes(val.trim());
            let ht = h.trim_end_matches('/');
            if ht.is_empty() { continue; }
            let prefix = format!("{ht}/");
            let rest = if cfg!(windows) {
                (trimmed.len() > prefix.len() && trimmed[..prefix.len()].eq_ignore_ascii_case(&prefix)).then(|| &trimmed[prefix.len()..])
            } else { trimmed.strip_prefix(&prefix) };
            if let Some(r) = rest {
                let segs: Vec<&str> = r.split('/').filter(|s| !s.is_empty()).collect();
                if segs.len() >= 2 && CC.contains(&segs[0].to_ascii_lowercase().as_str()) {
                    return Some(format!("{ht}/{}/{}", segs[0], segs[1]));
                }
            }
        }
    }
    None
}

fn infer_local_project_root(start_dir: &str, config: &AppConfig, current_root: &str, fold: bool) -> String {
    let start = normalize_slashes(start_dir);
    let mut cur = start.clone();
    let mut outermost: Option<String> = None;
    for _ in 0..24 {
        if is_filesystem_root(&cur) || is_user_home_root(&cur) || is_reserved_container_dir(&cur) || encloses_existing_target(&cur, config, current_root, fold) {
            break;
        }
        if has_project_marker(Path::new(&cur)) { outermost = Some(cur.clone()); }
        let Some(parent) = parent_path_cross_os(&cur) else { break; };
        if is_filesystem_root(&parent) || is_user_home_root(&parent) || is_reserved_container_dir(&parent) || encloses_existing_target(&parent, config, current_root, fold) {
            break;
        }
        cur = parent;
    }
    if let Some(root) = outermost { return root; }
    if let Some(cand) = infer_container_project_root(&start) {
        if !is_filesystem_root(&cand) && !is_user_home_root(&cand) && !is_reserved_container_dir(&cand) && !encloses_existing_target(&cand, config, current_root, fold) {
            return cand;
        }
    }
    start
}

const KNOWN_FILE_EXTENSIONS: &[&str] = &[
    "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "json", "toml", "yaml", "yml",
    "md", "txt", "log", "env", "py", "go", "java", "kt", "c", "h", "cpp", "hpp",
    "cs", "rb", "php", "sh", "bash", "zsh", "ps1", "bat", "cmd", "sql", "html",
    "css", "scss", "less", "xml", "svg", "png", "jpg", "jpeg", "gif", "webp",
    "pdf", "zip", "tar", "gz", "bz2", "xz", "7z", "csv", "tsv", "ini", "cfg",
    "conf", "lock", "pem", "key", "p12", "pfx", "kdbx", "jks", "keystore",
    "wasm", "bin", "exe", "dll", "so", "dylib", "vue", "svelte",
];

fn is_user_home_root(raw: &str) -> bool {
    let norm = normalize_scope_key_for_node("local", raw);
    for var in ["HOME", "USERPROFILE"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() && normalize_scope_key_for_node("local", trimmed) == norm {
                return true;
            }
        }
    }
    false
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
        let ext = seg[dot_idx + 1..].to_ascii_lowercase();
        if KNOWN_FILE_EXTENSIONS.contains(&ext.as_str()) {
            return true;
        }
    }
    false
}

fn plan_sandbox_access(
    config: &AppConfig,
    resolved: &ResolvedTarget,
    abs_path: &str,
    hint: PathTargetHint,
) -> SandboxAccessPlan {
    let norm_abs = if resolved.node_id == "local" {
        canonicalize_nearest_ancestor(abs_path)
    } else {
        normalize_slashes(abs_path)
    };
    let effective_root = if resolved.node_id == "local" {
        canonicalize_nearest_ancestor(&resolved.root)
    } else {
        normalize_slashes(&resolved.root)
    };
    let fold = is_windows_style_root(&effective_root)
        || is_windows_style_root(&norm_abs)
        || (resolved.node_id == "local" && cfg!(target_os = "macos"));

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
            let inferred = infer_local_project_root(&base_dir, config, &effective_root, fold);
            return SandboxAccessPlan {
                grant_scope: inferred.clone(),
                exec_root: inferred,
                exact_scope_only: false,
            };
        }

        // 目标父目录尚未创建（如 write 新建深层文件）：执行根回落到最近已存在目录，但授权范围收紧到首层待建目录
        if let Some(existing_anc) = nearest_existing_local_dir(&base_dir) {
            if !is_filesystem_root(&existing_anc)
                && !is_user_home_root(&existing_anc)
                && !encloses_existing_target(&existing_anc, config, &effective_root, fold)
            {
                let inferred = infer_local_project_root(&existing_anc, config, &effective_root, fold);
                return SandboxAccessPlan {
                    grant_scope: inferred.clone(),
                    exec_root: inferred,
                    exact_scope_only: false,
                };
            }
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
    let norm_grant = if node_id == "local" {
        canonicalize_nearest_ancestor(granted_scope)
    } else {
        normalize_slashes(granted_scope)
    };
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

fn approval_copy_for_access(access_kind: SandboxAccessKind) -> (&'static str, &'static str) {
    match access_kind {
        SandboxAccessKind::Exec => ("跨目录执行授权", "执行目录超出当前工作区沙箱"),
        SandboxAccessKind::Write => ("跨目录写入授权", "写入目标超出当前工作区沙箱"),
        SandboxAccessKind::Read => ("跨目录读取授权", "目标路径超出当前工作区沙箱"),
    }
}

/// 解析访问根目录；若路径超出当前工作区且未在静态白名单内，则在交互模式下通过审批小窗请求授权。
/// 保持向后兼容的布尔入参签名（`false` -> `Read`，`true` -> `Write`），供文件与搜索工具调用。
pub(super) async fn resolve_or_approve_access_root(
    env: &BuiltinToolsEnv<'_>,
    tool_name: &str,
    resolved: &ResolvedTarget,
    abs_path: &str,
    write_required: bool,
    hint: PathTargetHint,
) -> Result<String, String> {
    let access_kind = if write_required {
        SandboxAccessKind::Write
    } else {
        SandboxAccessKind::Read
    };
    resolve_or_approve_access_root_with_kind(
        env,
        tool_name,
        resolved,
        abs_path,
        access_kind,
        hint,
    )
    .await
}

/// 命令执行工具（`bash` / `job_start`）专用跨目录授权入口，申请独立的 `SandboxAccessKind::Exec` 权限。
pub(super) async fn resolve_or_approve_exec_root(
    env: &BuiltinToolsEnv<'_>,
    tool_name: &str,
    resolved: &ResolvedTarget,
    abs_path: &str,
) -> Result<String, String> {
    resolve_or_approve_access_root_with_kind(
        env,
        tool_name,
        resolved,
        abs_path,
        SandboxAccessKind::Exec,
        PathTargetHint::Directory,
    )
    .await
}

async fn resolve_or_approve_access_root_with_kind(
    env: &BuiltinToolsEnv<'_>,
    tool_name: &str,
    resolved: &ResolvedTarget,
    abs_path: &str,
    access_kind: SandboxAccessKind,
    hint: PathTargetHint,
) -> Result<String, String> {
    // 0. 非法路径形态（含设备前缀、越根 `..`、Windows 保留设备名）在触碰文件系统 canonicalize 前即交回沙箱根硬拒绝
    if has_unsafe_path_shape(abs_path) {
        return Ok(resolved.root.clone());
    }

    let (effective_workspace_root, effective_abs) = if resolved.node_id == "local" {
        (
            canonicalize_nearest_ancestor(&resolved.root),
            canonicalize_nearest_ancestor(abs_path),
        )
    } else {
        (normalize_slashes(&resolved.root), normalize_slashes(abs_path))
    };

    let fold = is_windows_style_root(&effective_workspace_root)
        || is_windows_style_root(&effective_abs)
        || (resolved.node_id == "local" && cfg!(target_os = "macos"));

    let sid_full = env.session.session_id().unwrap_or_else(|| "stdio".to_string());
    let sid_short: String = sid_full.chars().take(8).collect();
    // 双端敏感路径检测：同时校验原始请求路径与 canonicalize 后的真实物理路径，防止软链接/Junction/8.3 短名绕过
    let sensitive_hit = detect_sensitive_path(abs_path).or_else(|| detect_sensitive_path(&effective_abs));
    if let Some(sens) = sensitive_hit {
        if resolved.node_id == "local" && env.config.effective_disable_local_executor() { return Err(format!("敏感路径拒绝访问：本机执行器已禁用（{}）", sens.reason)); }
        if has_unsafe_path_shape(&effective_abs) { return Err(format!("敏感路径拒绝访问：检测到不安全路径形态（{}）", sens.reason)); }
        if resolved.node_id != "local" && !env.router.node_hub().is_node_online(&resolved.node_id) {
            return Err(format!("远端设备节点 \"{}\" 当前不在线，无法访问路径", resolved.node_id));
        }
        if let Some(broker) = env.approvals_opt() {
            let exec_root_for_sens = if is_lexically_within(&effective_workspace_root, &effective_abs, fold) {
                resolved.root.clone()
            } else if resolved.node_id == "local" && find_best_local_allowed_grant(&env.config.allowed_paths, &effective_abs, fold).is_some() {
                resolve_access_root(&resolved.root, &effective_abs, &resolved.node_id, &env.config.allowed_paths, access_kind.requires_write_or_exec())?
            } else {
                plan_sandbox_access(env.config, resolved, &effective_abs, hint).exec_root
            };
            if broker.find_exact_sandbox_grant_for_kind(&resolved.node_id, &effective_abs, access_kind).is_some() { return Ok(exec_root_for_sens); }
            let node_label = if resolved.node_id == "local" { "本机主控".to_string() } else { env.config.nodes.get(&resolved.node_id).map(|n| if n.label.trim().is_empty() { n.id.clone() } else { n.label.clone() }).unwrap_or_else(|| resolved.node_id.clone()) };
            let meta = env.session.get_meta();
            let target_label = resolved.target_id.as_ref().and_then(|tid| env.config.targets.get(tid)).and_then(|t| t.label.clone());
            let timeout_sec = env.config.command_policy.approval_timeout_sec.clamp(15, 600);
            let display_abs = effective_abs.clone();
            let reason = format!("{}：{}", sens.reason, display_abs);
            env.logs.warn("approval.sensitive_pending", &[("sid", json!(sid_short)), ("tool", json!(tool_name)), ("node", json!(resolved.node_id)), ("path", json!(display_abs)), ("reason", json!(sens.reason))]);
            let outcome = broker.wait_for_approval_with_exec(ApprovalCreateParams {
                kind: ApprovalKind::SandboxAccess, tool_name: tool_name.to_string(), session_id: sid_full, agent_role: meta.agent_role, is_subagent: meta.is_subagent == Some(true),
                node_id: resolved.node_id.clone(), node_label, scope_key: normalize_scope_key_for_node(&resolved.node_id, &display_abs), target_id: resolved.target_id.clone(), target_label,
                cwd: resolved.root.clone(), shell_kind: tool_name.to_string(), raw_command: format!("{tool_name} {display_abs}"), matched_rule: "敏感路径访问审批".to_string(), reason,
                hits: Vec::new(), target_path: Some(display_abs.clone()), grant_scope: Some(display_abs.clone()), write_required: access_kind.requires_write(), exact_scope_only: true,
                is_sensitive: true, risk_level: sens.risk_level.to_string(), sensitive_reason: Some(sens.reason.to_string()),
            }, access_kind.requires_exec(), timeout_sec).await;
            return match outcome {
                ApprovalOutcome::Allowed(_) => Ok(exec_root_for_sens),
                ApprovalOutcome::Denied { note } => Err(format!("用户在审批小窗中拒绝访问敏感路径：{display_abs}（{}）。{}", sens.reason, note.as_deref().map(|n| format!("\n用户备注: {n}")).unwrap_or_default())),
                ApprovalOutcome::TimedOut => Err(format!("等待敏感路径访问授权超时（{timeout_sec} 秒未操作，目标：{display_abs}），已拒绝访问。")),
                ApprovalOutcome::Cancelled => Err("敏感路径访问授权请求已取消，未执行操作。".to_string()),
            };
        } else {
            return Err(format!("敏感路径拒绝访问：当前无交互审批通道，已默认拦截 {}（{}）。", effective_abs, sens.reason));
        }
    }
    // 1. 真实路径已在当前绑定工作区内，零开销直接放行
    if is_lexically_within(&effective_workspace_root, &effective_abs, fold) {
        return Ok(resolved.root.clone());
    }

    // 2. 先走既有静态外部授权白名单（allowed_paths）校验（本机按 canonical 真实路径匹配，防符号链接/8.3 短名绕过 readonly）
    if resolved.node_id == "local"
        && find_best_local_allowed_grant(&env.config.allowed_paths, &effective_abs, fold).is_some()
    {
        return resolve_access_root(
            &resolved.root,
            &effective_abs,
            &resolved.node_id,
            &env.config.allowed_paths,
            access_kind.requires_write_or_exec(),
        );
    }

    // 2.5 同一 node_id 下已注册的任意工作项目根目录内且非敏感路径，直接放行
    if sensitive_hit.is_none() {
        for t in env.config.targets.values() {
            if t.node_id != resolved.node_id { continue; }
            let t_root = if resolved.node_id == "local" { canonicalize_nearest_ancestor(&t.path) } else { normalize_slashes(&t.path) };
            if is_lexically_within(&t_root, &effective_abs, fold) {
                return Ok(t_root);
            }
        }
    }

    // 3. 安全硬边界：禁用本机执行器、规范化后非法路径、文件系统根目录、远端节点离线或受限节点白名单外均不放行
    if resolved.node_id == "local" && env.config.effective_disable_local_executor() {
        return Ok(resolved.root.clone());
    }
    if has_unsafe_path_shape(&effective_abs) {
        return Ok(resolved.root.clone());
    }
    if is_filesystem_root(&effective_abs) {
        return Err(format!(
            "禁止对文件系统根目录 \"{effective_abs}\" 请求跨目录沙箱授权，请指定具体子目录路径。"
        ));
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
                if is_lexically_within(&grant.path, &effective_abs, fold)
                    && matched.is_none_or(|b: &nexus_executor::PathGrant| {
                        grant.path.len() > b.path.len()
                            || (grant.path.len() == b.path.len() && grant.readonly && !b.readonly)
                    })
                {
                    matched = Some(grant);
                }
            }
            let Some(m) = matched else {
                return Ok(resolved.root.clone());
            };
            if access_kind.requires_write_or_exec() && m.readonly {
                return Ok(resolved.root.clone());
            }
        }
    }

    // 3.5 本地会话自动放行仅限非敏感、非根目录的只读访问（Read）；跨工作区 Write / Exec 必须弹窗审批
    if resolved.node_id == "local"
        && !env.config.effective_disable_local_executor()
        && env.config.local_auto_allow_non_sensitive
        && access_kind == SandboxAccessKind::Read
        && sensitive_hit.is_none()
    {
        let plan = plan_sandbox_access(env.config, resolved, &effective_abs, hint);
        return Ok(plan.exec_root);
    }

    // 4. 命中 30 分钟跨目录授权缓存直接放行（Read / Write / Exec 权限严格解耦）
    if let Some((granted_scope, exact_only)) = env.approvals.find_sandbox_grant_for_kind(
        &resolved.node_id,
        &effective_abs,
        access_kind,
    ) {
        env.logs.info(
            "approval.sandbox_cached_allow",
            &[
                ("sid", json!(sid_short)),
                ("tool", json!(tool_name)),
                ("scope", json!(granted_scope)),
                ("write", json!(access_kind.requires_write())),
                ("exec", json!(access_kind.requires_exec())),
            ],
        );
        return Ok(resolve_exec_root_for_cached_grant(
            &resolved.node_id,
            &granted_scope,
            exact_only,
            &effective_abs,
            hint,
        ));
    }

    // 5. 无面板 stdio 模式不呼出审批小窗，回落执行层标准越界拒绝
    let Some(broker) = env.approvals_opt() else {
        return Ok(resolved.root.clone());
    };

    let plan = plan_sandbox_access(env.config, resolved, &effective_abs, hint);
    if is_filesystem_root(&plan.grant_scope) {
        return Err(format!(
            "禁止对文件系统根目录 \"{}\" 请求跨目录沙箱授权，请指定具体子目录路径。",
            plan.grant_scope
        ));
    }
    let (matched_rule, reason) = approval_copy_for_access(access_kind);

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
    let display_abs = effective_abs;

    env.logs.warn(
        "approval.sandbox_pending",
        &[
            ("sid", json!(sid_short)),
            ("tool", json!(tool_name)),
            ("node", json!(resolved.node_id)),
            ("path", json!(display_abs)),
            ("scope", json!(plan.grant_scope)),
            ("write", json!(access_kind.requires_write())),
            ("exec", json!(access_kind.requires_exec())),
        ],
    );

    let outcome = broker
        .wait_for_approval_with_exec(
            ApprovalCreateParams {
                kind: ApprovalKind::SandboxAccess,
                tool_name: tool_name.to_string(),
                session_id: sid_full,
                agent_role: meta.agent_role,
                is_subagent: meta.is_subagent == Some(true),
                node_id: resolved.node_id.clone(),
                node_label,
                scope_key: normalize_scope_key_for_node(&resolved.node_id, &plan.grant_scope),
                target_id: resolved.target_id.clone(),
                target_label,
                cwd: resolved.root.clone(),
                shell_kind: tool_name.to_string(),
                raw_command: format!("{tool_name} {display_abs}"),
                matched_rule: matched_rule.to_string(),
                reason: reason.to_string(),
                hits: Vec::new(),
                target_path: Some(display_abs.clone()),
                grant_scope: Some(plan.grant_scope.clone()),
                write_required: access_kind.requires_write(),
                exact_scope_only: plan.exact_scope_only,
                is_sensitive: false,
                risk_level: "normal".to_string(),
                sensitive_reason: None,
            },
            access_kind.requires_exec(),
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
                    ("path", json!(display_abs)),
                ],
            );
            let extra = note
                .as_deref()
                .map(|n| format!("\n用户备注: {n}"))
                .unwrap_or_default();
            Err(format!(
                "用户在审批小窗中拒绝跨目录访问：{display_abs}（请求范围：{}）。{extra}\n请尊重用户决策，不要重复尝试访问该未授权目录。",
                plan.grant_scope
            ))
        }
        ApprovalOutcome::TimedOut => {
            env.logs.warn(
                "approval.sandbox_timeout",
                &[
                    ("sid", json!(sid_short)),
                    ("tool", json!(tool_name)),
                    ("path", json!(display_abs)),
                ],
            );
            Err(format!(
                "等待跨目录访问授权超时（{timeout_sec} 秒未操作，目标路径：{display_abs}），已拒绝访问。请提醒用户在 Nexus MCP 审批小窗确认后再试。"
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
        assert!(has_unsafe_path_shape("//./PhysicalDrive0"));
        assert!(has_unsafe_path_shape("//?/C:/Windows/System32"));
        assert!(!has_unsafe_path_shape("D:/projects/docs/README.md"));
        assert!(!has_unsafe_path_shape("/home/alice/docs/README.md"));
    }

    #[test]
    fn plan_sandbox_access_canonicalizes_local_symlink_and_blocks_readonly_subdir_bypass() {
        let tmp = std::env::temp_dir().join(format!(
            "nexus-sandbox-gate-test-{}-{}",
            std::process::id(),
            crate::oauth::now_ms()
        ));
        let ws = tmp.join("workspace");
        let allowed_rw = tmp.join("allowed_rw");
        let ro_sub = allowed_rw.join("secret_ro");
        let real_ssh = tmp.join("real_ssh_target");
        let link_container = tmp.join("harmless_dir");
        for d in [&ws, &allowed_rw, &ro_sub, &real_ssh, &link_container] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(real_ssh.join("id_rsa"), "dummy").unwrap();

        let cfg_path = tmp.join("config.json");
        let mut cfg = crate::config::load_config_from_path(&cfg_path).unwrap();
        let _ = std::fs::remove_file(&cfg_path);
        cfg.root = ws.to_string_lossy().into_owned();
        cfg.allowed_paths = vec![
            nexus_executor::PathGrant {
                path: allowed_rw.to_string_lossy().into_owned(),
                readonly: false,
                label: None,
            },
            nexus_executor::PathGrant {
                path: ro_sub.to_string_lossy().into_owned(),
                readonly: true,
                label: None,
            },
        ];

        let resolved = ResolvedTarget {
            root: cfg.root.clone(),
            target_id: None,
            node_id: "local".to_string(),
            scope: cfg.root.clone(),
        };

        // 1. RW 父目录与 RO 子目录共存时，即使传入未创建的子文件路径也必须命中 readonly: true
        let canon_ro_sub = canonicalize_nearest_ancestor(&ro_sub.to_string_lossy());
        let ro_missing_leaf = ro_sub.join("sub").join("new.txt");
        let canon_leaf = canonicalize_nearest_ancestor(&ro_missing_leaf.to_string_lossy());
        let fold = is_windows_style_root(&canon_leaf) || cfg!(target_os = "macos");
        let best = find_best_local_allowed_grant(&cfg.allowed_paths, &canon_leaf, fold)
            .expect("应命中只读子目录规则");
        assert!(best.readonly, "更具体的只读子目录必须优先于 RW 父目录");
        assert!(
            resolve_access_root(
                &resolved.root,
                &canon_leaf,
                &resolved.node_id,
                &cfg.allowed_paths,
                true,
            )
            .is_err(),
            "只读子目录禁止写入与命令执行"
        );

        // 2. 若当前平台允许创建目录符号链接，验证符号链接无法掩盖真实目录或绕过 readonly 子目录
        let ro_link = allowed_rw.join("link_to_ro");
        let ssh_link = link_container.join("docs_alias");
        #[cfg(windows)]
        let (ro_sym_ok, ssh_sym_ok) = (
            std::os::windows::fs::symlink_dir(&ro_sub, &ro_link).is_ok(),
            std::os::windows::fs::symlink_dir(&real_ssh, &ssh_link).is_ok(),
        );
        #[cfg(unix)]
        let (ro_sym_ok, ssh_sym_ok) = (
            std::os::unix::fs::symlink(&ro_sub, &ro_link).is_ok(),
            std::os::unix::fs::symlink(&real_ssh, &ssh_link).is_ok(),
        );

        if ro_sym_ok {
            let via_ro_link = ro_link.join("evil_write.txt");
            let canon_via = canonicalize_nearest_ancestor(&via_ro_link.to_string_lossy());
            assert!(
                canon_via.starts_with(&canon_ro_sub),
                "符号链接必须解析到真实只读子目录: {canon_via} vs {canon_ro_sub}"
            );
            let matched = find_best_local_allowed_grant(&cfg.allowed_paths, &canon_via, fold)
                .expect("应命中只读子目录规则");
            assert!(matched.readonly);
        }

        if ssh_sym_ok {
            let via_ssh_link = ssh_link.join("id_rsa");
            let plan = plan_sandbox_access(
                &cfg,
                &resolved,
                &via_ssh_link.to_string_lossy(),
                PathTargetHint::File,
            );
            let canon_ssh = canonicalize_nearest_ancestor(&real_ssh.to_string_lossy());
            assert_eq!(
                plan.grant_scope, canon_ssh,
                "目录符号链接不得掩盖真实目标目录"
            );
            assert_eq!(plan.exec_root, canon_ssh);
        }

        // 3. 文件系统根目录始终被识别为根边界且不允许作为可缓存目录范围
        for fs_root in ["/", "C:/", "D:\\", "//server/share"] {
            assert!(is_filesystem_root(fs_root));
            let plan = plan_sandbox_access(&cfg, &resolved, fs_root, PathTargetHint::Directory);
            assert!(is_filesystem_root(&plan.grant_scope));
            assert!(plan.exact_scope_only);
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn resolve_or_approve_rejects_filesystem_root_directly() {
        use std::sync::Arc;
        use crate::approvals::ApprovalBroker;
        use crate::log_store::LogStore;
        use crate::media::MediaLinkStore;
        use crate::node_hub::NodeHub;
        use crate::router::ExecutorRouter;
        use crate::sessions::{ScopedTargetUpdate, SessionWebMeta, SubagentTargetScope, WebSessionPatch};
        use super::super::SessionBindingContext;

        struct DummySession;
        impl SessionBindingContext for DummySession {
            fn session_id(&self) -> Option<String> {
                Some("sid-root-test".to_string())
            }
            fn get_target(&self) -> Option<String> {
                None
            }
            fn set_target(&self, _target_id: Option<String>) {}
            fn is_default_target_bound(&self) -> bool {
                false
            }
            fn bind_default_target(&self) {}
            fn get_meta(&self) -> SessionWebMeta {
                SessionWebMeta::default()
            }
            fn set_meta(&self, _patch: Option<&WebSessionPatch>) -> Result<(), String> {
                Ok(())
            }
            fn attribute_scoped_subagent(
                &self,
                _target_update: ScopedTargetUpdate<'_>,
                _match_target_hint: Option<&str>,
                _scope: &SubagentTargetScope,
            ) {
            }
        }

        let tmp = std::env::temp_dir().join(format!(
            "nexus-sandbox-fsroot-test-{}-{}",
            std::process::id(),
            crate::oauth::now_ms()
        ));
        let ws = tmp.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let cfg_path = tmp.join("config.json");
        let mut cfg = crate::config::load_config_from_path(&cfg_path).unwrap();
        let _ = std::fs::remove_file(&cfg_path);
        cfg.root = ws.to_string_lossy().into_owned();

        let logs = Arc::new(LogStore::new(crate::config::LogLevel::Error, None, Vec::new()));
        let node_hub = NodeHub::new(
            Arc::new(tokio::sync::RwLock::new(cfg.clone())),
            cfg_path,
            Arc::new(tokio::sync::Mutex::new(())),
            Arc::clone(&logs),
        );
        let router = ExecutorRouter::new(node_hub);
        let media_store = MediaLinkStore::new(1024 * 1024, 4 * 1024 * 1024);
        let approvals = ApprovalBroker::new();
        let session = DummySession;

        let env = BuiltinToolsEnv {
            config: &cfg,
            router: &router,
            media_store: &media_store,
            active_public_origin: None,
            logs: logs.as_ref(),
            session: &session,
            approvals: &approvals,
            interactive_approvals: true,
            history_db: None,
        };
        let resolved = ResolvedTarget {
            root: cfg.root.clone(),
            target_id: None,
            node_id: "local".to_string(),
            scope: cfg.root.clone(),
        };

        for root_path in ["/", "C:/"] {
            let err = resolve_or_approve_exec_root(&env, "bash", &resolved, root_path)
                .await
                .expect_err("文件系统根目录必须被直接拒绝，禁止进入 30 分钟缓存或整盘授权");
            assert!(err.contains("文件系统根目录"), "unexpected err: {err}");
        }
        let (pending, _, active_grants) = approvals.list_snapshot();
        assert!(pending.is_empty());
        assert_eq!(active_grants, 0);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn infer_local_project_root_prefers_outermost_marker_and_container_fallback() {
        let tmp = std::env::temp_dir().join(format!("nexus-sb-proj-{}-{}", std::process::id(), crate::oauth::now_ms()));
        let outer = tmp.join("repo-outer");
        let inner = outer.join("crates").join("sub");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(outer.join("Cargo.toml"), "[workspace]").unwrap();
        std::fs::write(inner.join("Cargo.toml"), "[package]").unwrap();
        let other_ws = tmp.join("other-ws");
        std::fs::create_dir_all(&other_ws).unwrap();
        let cfg_path = tmp.join("config.json");
        let root_str = other_ws.to_string_lossy().replace("\\", "/");
        std::fs::write(&cfg_path, format!(r#"{{ "root": "{root_str}", "port": 18787, "panelPort": 18788 }}"#)).unwrap();
        let cfg = crate::config::load_config_from_path(&cfg_path).unwrap();
        let inferred = infer_local_project_root(&inner.to_string_lossy(), &cfg, &cfg.root, cfg!(windows));
        assert_eq!(normalize_scope_key_for_node("local", &inferred), normalize_scope_key_for_node("local", &outer.to_string_lossy()));
        assert_eq!(infer_container_project_root("D:/Github/electron/src/v8").as_deref(), Some("D:/Github/electron"));
        assert_eq!(infer_container_project_root("D:/Github"), None);
        assert_eq!(infer_container_project_root("C:/Github/electron/src"), None);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}