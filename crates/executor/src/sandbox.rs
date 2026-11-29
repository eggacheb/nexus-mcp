//! 沙箱路径边界深模块：统一收拢词法规范化、Windows 大小写/verbatim 前缀处理、
//! 符号链接 canonicalize 验根，以及 read/write/edit/bash/job_start/glob/grep 的路径解析入口。
//!
//! 对外只暴露高层路径解析函数，内部词法/验根原语保持私有。

use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::error_response;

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
fn root_is_case_insensitive(root: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = CString::new(root.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: c_path 为有效以 NUL 结尾的 C 字符串；_PC_CASE_SENSITIVE 返回 0 表示不区分大小写，1 表示区分，-1 表示失败（fail-closed）
    unsafe { libc::pathconf(c_path.as_ptr(), libc::_PC_CASE_SENSITIVE) == 0 }
}

#[cfg(not(target_os = "macos"))]
fn root_is_case_insensitive(_root: &Path) -> bool {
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
fn canonicalize_nearest_ancestor(path: &Path) -> Option<PathBuf> {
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
fn lexical_normalize(path: &Path) -> Result<PathBuf, ()> {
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

/// 越界拒绝的统一话术：带上被拒绝的原始输入、真实指向与根目录。
fn escape_error(input: &str, real: &Path, root: &Path) -> String {
    format!(
        "路径越界，拒绝访问: {input}（实际指向 {}，超出根目录 {}）",
        display_path(real),
        display_path(root)
    )
}

/// 沙箱校验第一道：词法 + 双端 canonicalize 对齐检查。
/// 兼容 macOS `/tmp` <-> `/private/tmp`、`/var` <-> `/private/var` 等系统顶层软链别名，
/// 同时拒绝任何用户越界符号链接与 `..` 逃逸。
fn ensure_lexically_within(root: &SandboxRoot, input: &str, target: &Path) -> Result<PathBuf, String> {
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
struct SandboxRoot {
    lexical: PathBuf,
    canonical: PathBuf,
}

/// 解析沙箱根目录，失败时返回可读的响应。
fn resolve_root(root: &str, id: Option<u64>) -> Result<SandboxRoot, Value> {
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
fn root_not_writable_error(id: Option<u64>, root: &Path) -> Value {
    error_response(
        id,
        format!(
            "根目录本身不可写，write 只能写根目录内的文件: {}",
            display_path(root)
        ),
    )
}

enum SandboxEntryKind {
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
fn is_windows_drive_relative(input: &str) -> bool {
    let bytes = input.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && !matches!(bytes.get(2), Some(b'\\' | b'/'))
}

fn reject_if_drive_relative(input: &str, id: Option<u64>) -> Result<(), Value> {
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

/// 安全枚举沙箱内指定目录的直属子项：对每条直属项做 canonicalize 验根，
/// 过滤悬空链接、指向沙箱外的符号链接/Windows 目录 junction 以及非文件/目录的特殊条目。
pub(crate) fn list_sandbox_dir_entries(
    root_canonical: &Path,
    dir_canonical: &Path,
) -> std::io::Result<Vec<(String, bool)>> {
    let read_dir = fs::read_dir(dir_canonical)?;
    let mut entries: Vec<(String, bool)> = Vec::new();
    for entry_res in read_dir {
        let Ok(entry) = entry_res else {
            continue;
        };
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !(ft.is_symlink() || ft.is_dir() || ft.is_file()) {
            continue;
        }
        let Ok(real) = fs::canonicalize(entry.path()) else {
            continue;
        };
        if let Containment::Outside = classify(root_canonical, &real) {
            continue;
        }
        let Ok(real_meta) = fs::metadata(&real) else {
            continue;
        };
        let is_dir = if real_meta.is_dir() {
            true
        } else if real_meta.is_file() {
            false
        } else {
            continue;
        };
        entries.push((entry.file_name().to_string_lossy().into_owned(), is_dir));
    }
    Ok(entries)
}

/// 目标在沙箱词法范围内但不存在时，定位首个缺失父目录并给出最多 3 条相似路径建议。
/// 上溯严格硬停在沙箱根；在 read_dir 之前先对最近存在祖先做 canonicalize 验根，
/// 若祖先指向沙箱外（如目录符号链接逃逸）直接返回越界错误，绝不枚举。
fn suggest_for_missing(
    root: &SandboxRoot,
    input: &str,
    normalized: &Path,
) -> Result<Vec<String>, String> {
    // 悬空符号链接或沙箱根自身直接跳过建议
    if fs::symlink_metadata(normalized).is_ok() {
        return Ok(Vec::new());
    }
    let is_root = |p: &Path| {
        classify(&root.lexical, p) == Containment::RootItself
            || classify(&root.canonical, p) == Containment::RootItself
    };
    let is_outside_both = |p: &Path| {
        classify(&root.lexical, p) == Containment::Outside
            && classify(&root.canonical, p) == Containment::Outside
    };
    if is_root(normalized) {
        return Ok(Vec::new());
    }

    let mut cursor = normalized;
    let mut missing_name: Option<OsString> = None;
    loop {
        if is_root(cursor) {
            break;
        }
        let Some(name) = cursor.file_name() else {
            return Ok(Vec::new());
        };
        let Some(parent) = cursor.parent() else {
            return Ok(Vec::new());
        };
        if is_outside_both(parent) {
            return Ok(Vec::new());
        }
        if fs::symlink_metadata(parent).is_ok() {
            missing_name = Some(name.to_os_string());
            cursor = parent;
            break;
        }
        cursor = parent;
    }

    let Some(target_name) = missing_name else {
        return Ok(Vec::new());
    };
    let target_name_str = target_name.to_string_lossy();
    if target_name_str.is_empty() {
        return Ok(Vec::new());
    }

    // 关键安全边界：在 read_dir 之前先对最近存在祖先做 canonicalize 验根
    let ancestor_canonical = match fs::canonicalize(cursor) {
        Ok(p) => p,
        Err(_) => return Ok(Vec::new()),
    };
    if let Containment::Outside = classify(&root.canonical, &ancestor_canonical) {
        return Err(escape_error(input, &ancestor_canonical, &root.canonical));
    }
    let Ok(meta) = fs::metadata(&ancestor_canonical) else {
        return Ok(Vec::new());
    };
    if !meta.is_dir() {
        return Ok(Vec::new());
    }

    let Ok(candidates) = list_sandbox_dir_entries(&root.canonical, &ancestor_canonical) else {
        return Ok(Vec::new());
    };

    let rel_prefix = display_rel_prefix(&root.canonical, &ancestor_canonical);
    Ok(crate::suggest::rank_similar(
        &target_name_str,
        &candidates,
        &rel_prefix,
    ))
}

/// 已存在路径的统一沙箱双道校验（词法越界检查 + metadata 类型核对 + canonicalize 真实路径验根）。
fn resolve_existing_within_sandbox(
    root: &SandboxRoot,
    input: &str,
    expected: SandboxEntryKind,
    suggest_on_missing: bool,
    id: Option<u64>,
) -> Result<PathBuf, Value> {
    reject_if_drive_relative(input, id)?;
    let raw_target = Path::new(input);
    let target = if raw_target.is_absolute() {
        raw_target.to_path_buf()
    } else {
        root.lexical.join(raw_target)
    };
    let normalized = match ensure_lexically_within(root, input, &target) {
        Ok(p) => p,
        Err(message) => return Err(error_response(id, message)),
    };
    let metadata = match fs::metadata(&target) {
        Ok(meta) => meta,
        Err(_) => {
            let prefix = match expected {
                SandboxEntryKind::File => "文件不存在",
                SandboxEntryKind::Directory { missing_prefix, .. }
                | SandboxEntryKind::FileOrDirectory { missing_prefix, .. } => missing_prefix,
            };
            if suggest_on_missing {
                match suggest_for_missing(root, input, &normalized) {
                    Err(escape_msg) => return Err(error_response(id, escape_msg)),
                    Ok(suggestions) => {
                        let mut msg = format!("{prefix}: {input}");
                        if let Some(hint) = crate::suggest::format_did_you_mean(&suggestions) {
                            msg.push_str(&hint);
                        }
                        return Err(error_response(id, msg));
                    }
                }
            }
            return Err(error_response(id, format!("{prefix}: {input}")));
        }
    };
    let canonicalize_prefix = match expected {
        SandboxEntryKind::File => {
            if metadata.is_dir() {
                return Err(error_response(id, format!("路径是目录，不是文件: {input}")));
            }
            "路径解析失败"
        }
        SandboxEntryKind::Directory {
            wrong_kind_prefix,
            canonicalize_prefix,
            ..
        } => {
            if !metadata.is_dir() {
                return Err(error_response(id, format!("{wrong_kind_prefix}: {input}")));
            }
            canonicalize_prefix
        }
        SandboxEntryKind::FileOrDirectory {
            canonicalize_prefix, ..
        } => canonicalize_prefix,
    };
    let canonical = match fs::canonicalize(&target) {
        Ok(path) => path,
        Err(err) => {
            return Err(error_response(
                id,
                format!("{canonicalize_prefix}: {input} ({err})"),
            ));
        }
    };
    if let Containment::Outside = classify(&root.canonical, &canonical) {
        return Err(error_response(
            id,
            escape_error(input, &canonical, &root.canonical),
        ));
    }
    Ok(canonical)
}

/// bash 与 job_start 共用的工作目录沙箱校验（词法 + canonicalize 真实路径两道），
/// 返回剥除 `\\?\` 前缀后的真实目录路径（避免 Windows 下 cmd/工具链拒绝 UNC verbatim 当前目录）。
pub(crate) fn resolve_work_dir(
    root_str: &str,
    cwd_str: &str,
    id: Option<u64>,
) -> Result<PathBuf, Value> {
    let root = resolve_root(root_str, id)?;
    let trimmed = cwd_str.trim();
    if trimmed.is_empty() {
        return Ok(PathBuf::from(display_path(&root.canonical)));
    }
    let canonical = resolve_existing_within_sandbox(
        &root,
        trimmed,
        SandboxEntryKind::Directory {
            missing_prefix: "工作目录不存在或不是目录",
            wrong_kind_prefix: "工作目录是文件不是目录",
            canonicalize_prefix: "工作目录解析失败",
        },
        false,
        id,
    )?;
    Ok(PathBuf::from(display_path(&canonical)))
}

/// write 校验通过后的落盘目标：lock_path 供按文件写锁规范化定位，write_path 供实际写入。
#[derive(Debug)]
pub(crate) struct WriteTarget {
    pub(crate) lock_path: PathBuf,
    pub(crate) write_path: PathBuf,
}

/// write 专用沙箱校验：执行词法越界检查、已有节点类型/符号链接检查；目标不存在时沿祖先链
/// 找到最深已存在目录验根并自动创建沙箱内缺失父目录。
pub(crate) fn resolve_write_target(
    root_str: &str,
    path_str: &str,
    id: Option<u64>,
) -> Result<WriteTarget, Value> {
    if path_str.trim().is_empty() {
        return Err(error_response(id, "path 不能为空"));
    }
    reject_if_drive_relative(path_str, id)?;
    let root = resolve_root(root_str, id)?;
    let target = Path::new(path_str);

    // 第一道：词法 + 双端 canonicalize 校验（含「目标就是根目录」的提前拒绝）
    let normalized = match lexical_normalize(target) {
        Ok(p) => p,
        Err(()) => return Err(error_response(id, escape_error(path_str, target, &root.lexical))),
    };
    let lexical_rel = classify(&root.lexical, &normalized);
    let canonical_rel = classify(&root.canonical, &normalized);
    let effective_rel = if lexical_rel != Containment::Outside {
        lexical_rel
    } else if canonical_rel != Containment::Outside {
        canonical_rel
    } else if let Some(resolved) = canonicalize_nearest_ancestor(&normalized) {
        classify(&root.canonical, &resolved)
    } else {
        Containment::Outside
    };
    match effective_rel {
        Containment::Outside => {
            return Err(error_response(
                id,
                escape_error(path_str, &normalized, &root.lexical),
            ));
        }
        Containment::RootItself => {
            return Err(root_not_writable_error(id, &root.canonical));
        }
        Containment::Inside => {}
    }

    // 第二道：目标路径上已存在的东西按类型处理
    match fs::symlink_metadata(target) {
        Ok(meta) if meta.file_type().is_symlink() => match fs::canonicalize(target) {
            Ok(real) => {
                if let Containment::Outside = classify(&root.canonical, &real) {
                    return Err(error_response(
                        id,
                        escape_error(path_str, &real, &root.canonical),
                    ));
                }
                Ok(WriteTarget {
                    lock_path: real,
                    write_path: target.to_path_buf(),
                })
            }
            Err(_) => Err(error_response(
                id,
                format!("路径不可写: {path_str} 是指向不存在目标的符号链接，拒绝写入"),
            )),
        },
        Ok(meta) if meta.is_dir() => {
            let canonical = fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
            if let Containment::RootItself = classify(&root.canonical, &canonical) {
                return Err(root_not_writable_error(id, &root.canonical));
            }
            Err(error_response(
                id,
                format!("目标路径是目录，不能作为文件写入: {path_str}"),
            ))
        }
        Ok(_) => match fs::canonicalize(target) {
            Ok(real) => {
                if let Containment::Outside = classify(&root.canonical, &real) {
                    return Err(error_response(
                        id,
                        escape_error(path_str, &real, &root.canonical),
                    ));
                }
                Ok(WriteTarget {
                    lock_path: real,
                    write_path: target.to_path_buf(),
                })
            }
            Err(err) => Err(error_response(id, format!("路径解析失败: {path_str} ({err})"))),
        },
        Err(_) => {
            // 目标不存在：沿祖先链找到最深已存在节点并验根（防中间符号链接越界），再自动创建缺失父目录
            let Some(parent) = normalized.parent().filter(|p| !p.as_os_str().is_empty()) else {
                return Err(error_response(id, format!("路径没有可写的文件名: {path_str}")));
            };
            let Some(name) = normalized.file_name() else {
                return Err(error_response(id, format!("路径没有可写的文件名: {path_str}")));
            };
            let mut missing_segments: Vec<OsString> = Vec::new();
            let mut cursor = parent;
            loop {
                match fs::symlink_metadata(cursor) {
                    Ok(_) => break,
                    Err(_) => {
                        let Some(seg) = cursor.file_name() else {
                            return Err(error_response(
                                id,
                                format!("父目录无法解析: {}", display_path(parent)),
                            ));
                        };
                        missing_segments.push(seg.to_os_string());
                        let Some(next) = cursor.parent() else {
                            return Err(error_response(
                                id,
                                format!("父目录无法解析: {}", display_path(parent)),
                            ));
                        };
                        cursor = next;
                    }
                }
            }
            let ancestor_canonical = match fs::canonicalize(cursor) {
                Ok(p) => p,
                Err(err) => {
                    return Err(error_response(
                        id,
                        format!("父目录不可访问: {} ({err})", display_path(cursor)),
                    ));
                }
            };
            if let Containment::Outside = classify(&root.canonical, &ancestor_canonical) {
                return Err(error_response(
                    id,
                    escape_error(path_str, &ancestor_canonical, &root.canonical),
                ));
            }
            match fs::metadata(&ancestor_canonical) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => {
                    return Err(error_response(
                        id,
                        format!(
                            "父路径是已存在的文件而非目录，无法写入: {}",
                            display_path(&ancestor_canonical)
                        ),
                    ));
                }
                Err(err) => {
                    return Err(error_response(
                        id,
                        format!(
                            "父目录不可访问: {} ({err})",
                            display_path(&ancestor_canonical)
                        ),
                    ));
                }
            }
            let mut target_parent = ancestor_canonical;
            for seg in missing_segments.into_iter().rev() {
                target_parent.push(seg);
            }
            if !target_parent.exists()
                && let Err(err) = fs::create_dir_all(&target_parent)
            {
                return Err(error_response(
                    id,
                    format!("创建父目录失败: {} ({err})", display_path(&target_parent)),
                ));
            }
            let candidate = target_parent.join(name);
            match classify(&root.canonical, &candidate) {
                Containment::Outside => Err(error_response(
                    id,
                    escape_error(path_str, &candidate, &root.canonical),
                )),
                Containment::RootItself => Err(root_not_writable_error(id, &root.canonical)),
                Containment::Inside => Ok(WriteTarget {
                    lock_path: candidate.clone(),
                    write_path: candidate,
                }),
            }
        }
    }
}

/// glob 专用：解析搜索起点目录（根目录或根内子目录），返回
/// (canonical 根目录, canonical 起点目录)。起点不存在或指向根外时给出可读错误。
pub(crate) fn resolve_search_dir(
    root_str: &str,
    path_str: Option<&str>,
    id: Option<u64>,
) -> Result<(PathBuf, PathBuf), Value> {
    let root = resolve_root(root_str, id)?;
    let Some(input) = path_str.map(str::trim).filter(|input| !input.is_empty()) else {
        return Ok((root.canonical.clone(), root.canonical));
    };
    let canonical = resolve_existing_within_sandbox(
        &root,
        input,
        SandboxEntryKind::Directory {
            missing_prefix: "搜索起点不存在或不是目录",
            wrong_kind_prefix: "搜索起点是文件不是目录，glob 需要目录起点",
            canonicalize_prefix: "路径解析失败",
        },
        false,
        id,
    )?;
    Ok((root.canonical, canonical))
}

#[derive(Debug)]
pub(crate) enum GrepTarget {
    Dir(PathBuf),
    File(PathBuf),
}

/// grep 专用：搜索起点既可以是目录，也可以是沙箱根内的单个普通文件。
pub(crate) fn resolve_grep_target(
    root_str: &str,
    path_str: Option<&str>,
    id: Option<u64>,
) -> Result<(PathBuf, GrepTarget), Value> {
    let root = resolve_root(root_str, id)?;
    let Some(input) = path_str.map(str::trim).filter(|input| !input.is_empty()) else {
        return Ok((root.canonical.clone(), GrepTarget::Dir(root.canonical)));
    };
    let canonical = resolve_existing_within_sandbox(
        &root,
        input,
        SandboxEntryKind::FileOrDirectory {
            missing_prefix: "搜索起点不存在",
            canonicalize_prefix: "路径解析失败",
        },
        false,
        id,
    )?;
    let target = if fs::metadata(&canonical).map(|m| m.is_file()).unwrap_or(false) {
        GrepTarget::File(canonical)
    } else {
        GrepTarget::Dir(canonical)
    };
    Ok((root.canonical, target))
}

/// 结果路径的展示前缀：搜索起点相对沙箱根的路径（正斜杠）；起点就是根时为空串。
/// 统一以沙箱根为基准，模型可以把返回路径直接喂给 read/write。
pub(crate) fn display_rel_prefix(root_canonical: &Path, search_dir: &Path) -> String {
    search_dir
        .strip_prefix(root_canonical)
        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default()
}

#[derive(Debug)]
pub(crate) enum ReadTarget {
    File(PathBuf),
    Dir {
        root_canonical: PathBuf,
        dir_canonical: PathBuf,
    },
}

/// read 专用：接受沙箱根内的文件或目录（词法 + canonicalize 双道验根），按真实节点类型分流。
pub(crate) fn open_read_target(
    root_str: &str,
    path_str: &str,
    id: Option<u64>,
) -> Result<ReadTarget, Value> {
    if path_str.trim().is_empty() {
        return Err(error_response(id, "path 不能为空"));
    }
    let root = resolve_root(root_str, id)?;
    let canonical = resolve_existing_within_sandbox(
        &root,
        path_str,
        SandboxEntryKind::FileOrDirectory {
            missing_prefix: "文件或目录不存在",
            canonicalize_prefix: "路径解析失败",
        },
        true,
        id,
    )?;
    let is_dir = fs::metadata(&canonical).map(|m| m.is_dir()).unwrap_or(false);
    if is_dir {
        Ok(ReadTarget::Dir {
            root_canonical: root.canonical,
            dir_canonical: canonical,
        })
    } else {
        Ok(ReadTarget::File(canonical))
    }
}

/// edit 专用的「存在性 + 沙箱两道校验」，返回 canonicalize 后的真实文件路径。
pub(crate) fn open_within_sandbox(
    root_str: &str,
    path_str: &str,
    id: Option<u64>,
) -> Result<PathBuf, Value> {
    if path_str.trim().is_empty() {
        return Err(error_response(id, "path 不能为空"));
    }
    let root = resolve_root(root_str, id)?;
    resolve_existing_within_sandbox(&root, path_str, SandboxEntryKind::File, true, id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_windows_drive_relative_paths_before_join() {
        assert!(is_windows_drive_relative("C:sub"));
        assert!(is_windows_drive_relative("d:foo/bar"));
        assert!(is_windows_drive_relative("D:"));
        assert!(!is_windows_drive_relative("C:\\sub"));
        assert!(!is_windows_drive_relative("C:/sub"));
        assert!(!is_windows_drive_relative("sub/file.txt"));

        let root = env!("CARGO_MANIFEST_DIR");
        for bad in ["C:sub", "D:sub", "d:foo/bar"] {
            let err = open_within_sandbox(root, bad, Some(1)).unwrap_err();
            assert!(err["error"].as_str().unwrap().contains("盘符相对路径"));

            let err = resolve_write_target(root, bad, Some(2)).unwrap_err();
            assert!(err["error"].as_str().unwrap().contains("盘符相对路径"));

            let err = resolve_work_dir(root, bad, Some(3)).unwrap_err();
            assert!(err["error"].as_str().unwrap().contains("盘符相对路径"));

            let err = resolve_search_dir(root, Some(bad), Some(4)).unwrap_err();
            assert!(err["error"].as_str().unwrap().contains("盘符相对路径"));

            let err = resolve_grep_target(root, Some(bad), Some(5)).unwrap_err();
            assert!(err["error"].as_str().unwrap().contains("盘符相对路径"));
        }
    }

    #[test]
    fn classify_handles_macos_case_insensitive_apfs_and_posix_boundaries() {
        assert_eq!(
            classify_with_case(Path::new("/private/tmp/Root"), Path::new("/private/tmp/root"), true),
            Containment::RootItself
        );
        assert_eq!(
            classify_with_case(Path::new("/private/tmp/Root"), Path::new("/private/tmp/root/sub/a.txt"), true),
            Containment::Inside
        );
        assert_eq!(
            classify_with_case(Path::new("/private/tmp/Root"), Path::new("/private/tmp/root2/a.txt"), true),
            Containment::Outside
        );
        assert_eq!(
            classify_with_case(Path::new("/private/tmp/Root"), Path::new("/private/tmp/root/sub/a.txt"), false),
            Containment::Outside
        );
        // macOS / Unix 上反斜杠是合法文件名字符，绝不能当作路径分隔符放行越界兄弟目录
        assert_eq!(
            classify_with_options(
                Path::new("/tmp/app"),
                Path::new(r"/tmp/app\evil/secret.txt"),
                true,
                false,
            ),
            Containment::Outside
        );
    }

    #[test]
    fn sandbox_accepts_canonical_alias_and_rejects_outside_escape() {
        // 用真实临时目录的 canonical 与原路径测试双端 canonicalize 验根（在 macOS 上 /tmp <-> /private/tmp）
        let base = std::env::temp_dir().join(format!("nexus-sb-alias-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("sub")).unwrap();
        let file = base.join("sub").join("hello.txt");
        fs::write(&file, "hi").unwrap();
        let canonical_base = fs::canonicalize(&base).unwrap();
        let canonical_file = canonical_base.join("sub").join("hello.txt");

        // 传入 canonical_base 作 root、原始 file（或反向）都能通过双端 canonicalize 校验
        let opened = open_within_sandbox(
            &canonical_base.to_string_lossy(),
            &file.to_string_lossy(),
            Some(1),
        );
        assert!(opened.is_ok(), "合法别名路径不应误拒: {opened:?}");

        let opened_rev = open_within_sandbox(
            &base.to_string_lossy(),
            &canonical_file.to_string_lossy(),
            Some(2),
        );
        assert!(opened_rev.is_ok(), "反向别名路径不应误拒: {opened_rev:?}");

        let new_target = canonical_base.join("sub").join("newdir").join("new.txt");
        let write_ok = resolve_write_target(
            &base.to_string_lossy(),
            &new_target.to_string_lossy(),
            Some(3),
        );
        assert!(write_ok.is_ok(), "未创建目标的合法别名路径不应误拒: {write_ok:?}");

        let _ = fs::remove_dir_all(&base);
    }
}
