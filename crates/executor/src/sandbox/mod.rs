//! 沙箱路径边界深模块：统一收拢词法规范化、Windows 大小写/verbatim 前缀处理、
//! 符号链接 canonicalize 验根，以及 read/write/edit/bash/job_start/glob/grep 的路径解析入口。
//!
//! 对外只暴露高层路径解析函数，内部词法/验根原语保持私有。


mod existing;
mod write;
#[cfg(test)]
mod tests;

use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::error_response;

#[cfg(test)]
pub(crate) use existing::canonical_filename;
pub(crate) use existing::{
    ReadTarget, display_rel_prefix, list_sandbox_dir_entries, open_read_target,
    open_within_sandbox, resolve_strict_regular_source, resolve_work_dir,
};
pub(crate) use write::{GrepTarget, resolve_grep_target, resolve_search_dir, resolve_write_target};

/// 判定 target 与 root 的关系。两个参数必须同一种形态（要么都经 canonicalize、
/// 要么都是词法形态），否则 `\\?\` verbatim 前缀差异会造成误判。
/// Windows 与 macOS（默认大小写不敏感 APFS）按小写折叠比较。
#[derive(Debug, PartialEq)]
pub(crate) enum Containment {
    /// 目标就是根目录本身
    RootItself,
    /// 在根目录内
    Inside,
    /// 越界
    Outside,
}

pub(crate) fn classify(root: &Path, target: &Path) -> Containment {
    classify_with_options(root, target, root_is_case_insensitive(root), cfg!(windows))
}

#[cfg(target_os = "macos")]
pub(crate) fn root_is_case_insensitive(root: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = CString::new(root.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: c_path 为有效以 NUL 结尾的 C 字符串；_PC_CASE_SENSITIVE 返回 0 表示不区分大小写，1 表示区分，-1 表示失败（fail-closed）
    unsafe { libc::pathconf(c_path.as_ptr(), libc::_PC_CASE_SENSITIVE) == 0 }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn root_is_case_insensitive(_root: &Path) -> bool {
    cfg!(windows)
}

#[cfg(test)]
pub(crate) fn classify_with_case(root: &Path, target: &Path, fold_case: bool) -> Containment {
    classify_with_options(root, target, fold_case, cfg!(windows))
}

pub(crate) fn classify_with_options(
    root: &Path,
    target: &Path,
    fold_case: bool,
    normalize_backslash: bool,
) -> Containment {
    if fold_case {
        let norm = |p: &Path| {
            let s = p.to_string_lossy();
            if normalize_backslash {
                s.replace('\\', "/").to_lowercase()
            } else {
                s.to_lowercase()
            }
        };
        let r = norm(root);
        let t = norm(target);
        if r.is_empty() || t.is_empty() {
            return Containment::Outside;
        }
        let r_trimmed = r.trim_end_matches('/');
        let t_trimmed = t.trim_end_matches('/');
        if t_trimmed == r_trimmed {
            return Containment::RootItself;
        }
        if r_trimmed.is_empty() {
            return if t.starts_with('/') {
                Containment::Inside
            } else {
                Containment::Outside
            };
        }
        if t.starts_with(r_trimmed) && t[r_trimmed.len()..].starts_with('/') {
            return Containment::Inside;
        }
        Containment::Outside
    } else if normalize_backslash {
        let norm_sep = |p: &Path| p.to_string_lossy().replace('\\', "/");
        let r = norm_sep(root);
        let t = norm_sep(target);
        if r.is_empty() || t.is_empty() {
            return Containment::Outside;
        }
        let r_trimmed = r.trim_end_matches('/');
        let t_trimmed = t.trim_end_matches('/');
        if t_trimmed == r_trimmed {
            return Containment::RootItself;
        }
        if r_trimmed.is_empty() {
            return if t.starts_with('/') {
                Containment::Inside
            } else {
                Containment::Outside
            };
        }
        if t.starts_with(r_trimmed) && t[r_trimmed.len()..].starts_with('/') {
            return Containment::Inside;
        }
        Containment::Outside
    } else {
        if target == root {
            return Containment::RootItself;
        }
        if target.starts_with(root) {
            return Containment::Inside;
        }
        Containment::Outside
    }
}

/// 将路径中最近已存在的祖先 canonicalize，并把尚未创建的尾部重新拼回。
/// 用于在 macOS `/tmp` -> `/private/tmp`、`/var` -> `/private/var` 等系统顶层符号链接下
/// 做双端 canonicalize 对齐，同时保证用户越界软链仍会被解析到沙箱外而被拒绝。
pub(super) fn canonicalize_nearest_ancestor(path: &Path) -> Option<PathBuf> {
    if let Ok(canon) = fs::canonicalize(path) {
        return Some(canon);
    }
    let mut tail: Vec<OsString> = Vec::new();
    let mut cursor = path;
    loop {
        let name = cursor.file_name()?;
        tail.push(name.to_os_string());
        let parent = cursor.parent()?;
        if let Ok(canon_parent) = fs::canonicalize(parent) {
            let mut resolved = canon_parent;
            for seg in tail.into_iter().rev() {
                resolved.push(seg);
            }
            return Some(resolved);
        }
        cursor = parent;
    }
}

/// 词法规范化（不触碰文件系统）：处理 `.` 与 `..`。`..` 试图退回到根之前
/// （如 `D:\..`）视为越界返回 Err。执行器只应收到绝对路径，相对形态同样按越界拒绝。
pub(super) fn lexical_normalize(path: &Path) -> Result<PathBuf, ()> {
    let mut normalized: Vec<Component> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match normalized.pop() {
                Some(Component::RootDir) | Some(Component::Prefix(_)) => return Err(()),
                Some(_) => {}
                None => return Err(()),
            },
            other => normalized.push(other),
        }
    }
    Ok(normalized.into_iter().collect())
}

/// 给模型看的路径：canonicalize 产出的 `\\?\` verbatim 前缀剥掉，短一些。
pub(crate) fn display_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        return rest.to_string();
    }
    s.into_owned()
}

/// 将沙箱内路径转为相对沙箱根的正斜杠路径（根自身返回 `.`）。
/// 按路径组件逐段比对，兼容 Windows / macOS 大小写折叠与 `\\?\` verbatim 前缀，
/// 避免直接字符串切片在非 ASCII 大小写折叠下越界。
pub(super) fn strip_root_prefix(root: &Path, target: &Path, fold_case: bool) -> Option<String> {
    let root_clean = display_path(root);
    let target_clean = display_path(target);
    let r_comps: Vec<Component> = Path::new(&root_clean).components().collect();
    let t_comps: Vec<Component> = Path::new(&target_clean).components().collect();
    if t_comps.len() < r_comps.len() {
        return None;
    }
    for (r_c, t_c) in r_comps.iter().zip(t_comps.iter()) {
        let same = if fold_case {
            r_c.as_os_str().to_string_lossy().to_lowercase()
                == t_c.as_os_str().to_string_lossy().to_lowercase()
        } else {
            r_c == t_c
        };
        if !same {
            return None;
        }
    }
    let tail = &t_comps[r_comps.len()..];
    if tail.is_empty() {
        return Some(".".to_string());
    }
    let joined = tail
        .iter()
        .map(|c| c.as_os_str().to_string_lossy().replace('\\', "/"))
        .collect::<Vec<_>>()
        .join("/");
    Some(if joined.is_empty() { ".".to_string() } else { joined })
}

/// 面向模型的沙箱内相对正斜杠路径：依次尝试相对 canonical 根与 lexical 根剥离，
/// 兜底回退到剥除 `\\?\` 的展示路径。
pub(super) fn rel_display(root: &SandboxRoot, target: &Path) -> String {
    let fold_case = root_is_case_insensitive(&root.canonical);
    strip_root_prefix(&root.canonical, target, fold_case)
        .or_else(|| strip_root_prefix(&root.lexical, target, fold_case))
        .unwrap_or_else(|| display_path(target))
}

/// 越界拒绝的统一话术：带上被拒绝的原始输入、真实指向与根目录。
pub(super) fn escape_error(input: &str, real: &Path, root: &Path) -> String {
    format!(
        "路径越界，拒绝访问: {input}（实际指向 {}，超出根目录 {}）",
        display_path(real),
        display_path(root)
    )
}

/// 沙箱校验第一道：词法 + 双端 canonicalize 对齐检查。
/// 兼容 macOS `/tmp` <-> `/private/tmp`、`/var` <-> `/private/var` 等系统顶层软链别名，
/// 同时拒绝任何用户越界符号链接与 `..` 逃逸。
pub(super) fn ensure_lexically_within(root: &SandboxRoot, input: &str, target: &Path) -> Result<PathBuf, String> {
    let normalized = lexical_normalize(target).map_err(|()| escape_error(input, target, &root.lexical))?;
    if classify(&root.lexical, &normalized) != Containment::Outside
        || classify(&root.canonical, &normalized) != Containment::Outside
    {
        return Ok(normalized);
    }
    if let Some(resolved) = canonicalize_nearest_ancestor(&normalized)
        && classify(&root.canonical, &resolved) != Containment::Outside
    {
        return Ok(resolved);
    }
    Err(escape_error(input, &normalized, &root.lexical))
}

/// 根目录的两种形态：词法（与请求路径同形态比较，避开 8.3 短路径/verbatim 差异）
/// 与 canonicalize（符号链接解析后的真实路径）。
pub(super) struct SandboxRoot {
    pub(super) lexical: PathBuf,
    pub(super) canonical: PathBuf,
}

/// 解析沙箱根目录，失败时返回可读的响应。
pub(super) fn resolve_root(root: &str, id: Option<u64>) -> Result<SandboxRoot, Value> {
    let path = Path::new(root);
    let lexical = match lexical_normalize(path) {
        Ok(p) => p,
        Err(()) => return Err(error_response(id, format!("根目录路径无法解析: {root}"))),
    };
    let canonical = match fs::canonicalize(path) {
        Ok(p) => p,
        Err(err) => {
            return Err(error_response(
                id,
                format!("根目录不存在或不可访问: {} ({err})", display_path(path)),
            ));
        }
    };
    Ok(SandboxRoot { lexical, canonical })
}

/// 根目录本身不可写的统一话术。
pub(super) fn root_not_writable_error(id: Option<u64>) -> Value {
    error_response(id, "根目录本身不可写，write 只能写根目录内的文件: .")
}

pub(super) enum SandboxEntryKind {
    File,
    Directory {
        missing_prefix: &'static str,
        wrong_kind_prefix: &'static str,
        canonicalize_prefix: &'static str,
    },
    FileOrDirectory {
        missing_prefix: &'static str,
        canonicalize_prefix: &'static str,
    },
}

/// 拦截 Windows 盘符相对路径（形如 `C:sub`、`d:foo/bar`、`C:`，即 `[A-Za-z]:` 后未紧跟 `/` 或 `\`），
/// 防止在路径展开或 `Path::join` 阶段借进程当前盘目录绕过沙箱边界。
pub(super) fn is_windows_drive_relative(input: &str) -> bool {
    let bytes = input.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && !matches!(bytes.get(2), Some(b'\\' | b'/'))
}

pub(crate) fn reject_if_drive_relative(input: &str, id: Option<u64>) -> Result<(), Value> {
    if is_windows_drive_relative(input.trim()) {
        return Err(error_response(
            id,
            format!(
                "非法路径（拒绝 Windows 盘符相对路径）: {input}；请使用相对沙箱根的路径或完整绝对路径"
            ),
        ));
    }
    Ok(())
}

/// 拦截 `\\.\` 设备路径与用户主动传入的 `\\?\` verbatim 路径（含正斜杠变体）。
pub(super) fn is_windows_device_or_verbatim_prefix(input: &str) -> bool {
    let bytes = input.as_bytes();
    bytes.len() >= 4
        && matches!(bytes[0], b'\\' | b'/')
        && matches!(bytes[1], b'\\' | b'/')
        && matches!(bytes[2], b'.' | b'?')
        && matches!(bytes[3], b'\\' | b'/')
}

/// 检查单个 Windows 路径组件是否含 NTFS 备用数据流（`:`）、保留设备名（CON/PRN/AUX/NUL/COM1..9/LPT1..9）或末尾空格/句点。
pub(super) fn validate_windows_component_name(name: &str) -> Result<(), String> {
    if name.contains(':') {
        return Err(format!("非法路径（拒绝 NTFS 备用数据流/冒号组件）: {name}"));
    }
    if name.ends_with(' ') || name.ends_with('.') {
        return Err(format!("非法路径（Windows 拒绝末尾空格或句点）: {name}"));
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
        return Err(format!("非法路径（拒绝 Windows 保留设备名）: {name}"));
    }
    Ok(())
}

/// 统一的用户输入路径安全预检：拒绝盘符相对路径、设备/verbatim 路径以及 Windows 特殊组件（NTFS ADS、保留设备名、末尾空格/句点）。
pub(super) fn reject_unsafe_path_input(input: &str, id: Option<u64>) -> Result<(), Value> {
    reject_if_drive_relative(input, id)?;
    let trimmed = input.trim();
    if is_windows_device_or_verbatim_prefix(trimmed) {
        return Err(error_response(
            id,
            format!("非法路径（拒绝 Windows 设备路径或 verbatim 路径）: {input}"),
        ));
    }
    if cfg!(windows) {
        for comp in Path::new(input).components() {
            if let Component::Normal(seg) = comp {
                let name = seg.to_string_lossy();
                if let Err(msg) = validate_windows_component_name(&name) {
                    return Err(error_response(id, msg));
                }
            }
        }
    }
    Ok(())
}

