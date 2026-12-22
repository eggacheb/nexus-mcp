use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

use crate::error_response;

use super::{
    Containment, SandboxEntryKind, SandboxRoot, classify, display_path, ensure_lexically_within,
    escape_error, reject_unsafe_path_input, rel_display, resolve_root,
};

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

struct MissingPathHint {
    suggestions: Vec<String>,
    /// 直接父目录不存在时，记录 `(首个缺失目录相对路径, 最近存在父目录相对路径)`
    missing_parent: Option<(String, String)>,
}

/// 目标在沙箱词法范围内但不存在时，定位首个缺失父目录并给出最多 3 条相似路径建议。
/// 上溯严格硬停在沙箱根；在 read_dir 之前先对最近存在祖先做 canonicalize 验根，
/// 若祖先指向沙箱外（如目录符号链接逃逸）直接返回越界错误，绝不枚举。
fn suggest_for_missing(
    root: &SandboxRoot,
    input: &str,
    normalized: &Path,
    allow_file_entry_suggestions: bool,
) -> Result<MissingPathHint, String> {
    let empty = || MissingPathHint {
        suggestions: Vec::new(),
        missing_parent: None,
    };
    // 悬空符号链接或沙箱根自身直接跳过建议
    if fs::symlink_metadata(normalized).is_ok() {
        return Ok(empty());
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
        return Ok(empty());
    }

    let mut cursor = normalized;
    let mut missing_name: Option<OsString> = None;
    let mut ascended_parent = false;
    loop {
        if is_root(cursor) {
            break;
        }
        let Some(name) = cursor.file_name() else {
            return Ok(empty());
        };
        let Some(parent) = cursor.parent() else {
            return Ok(empty());
        };
        if is_outside_both(parent) {
            return Ok(empty());
        }
        if fs::symlink_metadata(parent).is_ok() {
            missing_name = Some(name.to_os_string());
            cursor = parent;
            break;
        }
        ascended_parent = true;
        cursor = parent;
    }

    let Some(target_name) = missing_name else {
        return Ok(empty());
    };
    let target_name_str = target_name.to_string_lossy();
    if target_name_str.is_empty() {
        return Ok(empty());
    }

    // 关键安全边界：在 read_dir 之前先对最近存在祖先做 canonicalize 验根
    let ancestor_canonical = match fs::canonicalize(cursor) {
        Ok(p) => p,
        Err(_) => return Ok(empty()),
    };
    if let Containment::Outside = classify(&root.canonical, &ancestor_canonical) {
        return Err(escape_error(input, &ancestor_canonical, &root.canonical));
    }
    let Ok(meta) = fs::metadata(&ancestor_canonical) else {
        return Ok(empty());
    };
    if !meta.is_dir() {
        return Ok(empty());
    }

    let missing_parent = if ascended_parent {
        let first_missing = rel_display(root, &ancestor_canonical.join(&target_name));
        let nearest_parent = rel_display(root, &ancestor_canonical);
        Some((first_missing, nearest_parent))
    } else {
        None
    };

    let Ok(candidates) = list_sandbox_dir_entries(&root.canonical, &ancestor_canonical) else {
        return Ok(MissingPathHint {
            suggestions: Vec::new(),
            missing_parent,
        });
    };

    let rel_prefix = display_rel_prefix(&root.canonical, &ancestor_canonical);
    let ranked = crate::suggest::rank_similar(&target_name_str, &candidates, &rel_prefix);
    let suggestions = if !ascended_parent && allow_file_entry_suggestions {
        let fold_case = super::root_is_case_insensitive(&root.canonical);
        let mod_entries = crate::suggest::module_dir_entry_suggestions(
            &target_name_str,
            &candidates,
            &rel_prefix,
            fold_case,
            |dir_name| {
                let Ok(sub_canon) = fs::canonicalize(ancestor_canonical.join(dir_name)) else {
                    return Vec::new();
                };
                if classify(&root.canonical, &sub_canon) == Containment::Outside {
                    return Vec::new();
                }
                list_sandbox_dir_entries(&root.canonical, &sub_canon)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|(name, is_dir)| (!is_dir).then_some(name))
                    .collect()
            },
        );
        crate::suggest::merge_priority_suggestions(mod_entries, ranked)
    } else {
        ranked
    };
    Ok(MissingPathHint {
        suggestions,
        missing_parent,
    })
}

/// 文件名形态归一化（Unicode NFC + NBSP/窄空格 -> 普通空格 + 弯单引号 -> ASCII 单引号），
/// 仅用于 `read` 同目录单文件唯一静默恢复。
pub(crate) fn canonical_filename(name: &str) -> String {
    name.nfc()
        .map(|ch| match ch {
            '\u{00A0}' | '\u{202F}' => ' ',
            '\u{2018}' | '\u{2019}' => '\'',
            other => other,
        })
        .collect()
}

/// 当 `read` 目标文件不存在且直接父目录在沙箱根内存在时，尝试在同级普通文件中查找
/// 唯一 `canonical_filename` 匹配项；仅恰好命中 1 个文件时返回其 canonical 路径。
fn try_canonical_file_recovery(root: &SandboxRoot, normalized: &Path) -> Option<PathBuf> {
    if fs::symlink_metadata(normalized).is_ok() {
        return None;
    }
    let parent = normalized.parent()?;
    let target_name = normalized.file_name()?.to_string_lossy();
    if target_name.is_empty() {
        return None;
    }
    let parent_canonical = fs::canonicalize(parent).ok()?;
    if let Containment::Outside = classify(&root.canonical, &parent_canonical) {
        return None;
    }
    if !fs::metadata(&parent_canonical).ok()?.is_dir() {
        return None;
    }
    let entries = list_sandbox_dir_entries(&root.canonical, &parent_canonical).ok()?;
    let target_canon = canonical_filename(&target_name);
    let mut matched_name: Option<String> = None;
    for (name, is_dir) in entries {
        if is_dir {
            continue;
        }
        if canonical_filename(&name) == target_canon {
            if matched_name.is_some() {
                return None;
            }
            matched_name = Some(name);
        }
    }
    let raw_name = matched_name?;
    let real = fs::canonicalize(parent_canonical.join(raw_name)).ok()?;
    if let Containment::Outside = classify(&root.canonical, &real) {
        return None;
    }
    if !fs::metadata(&real).ok()?.is_file() {
        return None;
    }
    Some(real)
}

/// 检测缺失路径是否误把当前沙箱根末尾目录名重复拼在首段（如沙箱根已是 `.../nexus-mcp-pr1` 却传了 `nexus-mcp-pr1/AGENTS.md`）。
/// 仅当去前缀后的目标在沙箱根内真实存在且不越界时，返回 `(沙箱根末尾目录名, 去前缀精确相对路径)`。
fn detect_duplicated_root_suggestion(
    root: &SandboxRoot,
    rel: &str,
    expected: &SandboxEntryKind,
) -> Option<(String, String)> {
    let fold_case =
        cfg!(any(windows, target_os = "macos")) || super::root_is_case_insensitive(&root.canonical);
    let mut root_names: Vec<String> = Vec::with_capacity(2);
    for p in [&root.lexical, &root.canonical] {
        if let Some(name) = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            && !root_names.contains(&name)
        {
            root_names.push(name);
        }
    }

    for root_name in root_names {
        let Some(stripped_rel) =
            crate::suggest::strip_duplicated_root_prefix(rel, &root_name, fold_case)
        else {
            continue;
        };
        let candidate = if stripped_rel == "." {
            root.canonical.clone()
        } else {
            root.canonical.join(stripped_rel)
        };
        let Ok(cand_canon) = fs::canonicalize(&candidate) else {
            continue;
        };
        if classify(&root.canonical, &cand_canon) == Containment::Outside {
            continue;
        }
        let Ok(meta) = fs::metadata(&cand_canon) else {
            continue;
        };
        if meta.is_dir() {
            if matches!(expected, SandboxEntryKind::File) && stripped_rel == "." {
                continue;
            }
            let exact_rel = rel_display(root, &cand_canon);
            let display = if exact_rel == "." {
                ".".to_string()
            } else {
                format!("{}/", exact_rel.trim_end_matches('/'))
            };
            return Some((root_name, display));
        }
        if meta.is_file() {
            if matches!(expected, SandboxEntryKind::Directory { .. }) {
                continue;
            }
            let exact_rel = rel_display(root, &cand_canon);
            return Some((root_name, exact_rel));
        }
    }
    None
}

/// 已存在路径的统一沙箱双道校验（词法越界检查 + metadata 类型核对 + canonicalize 真实路径验根）。
/// `allow_canonical_file_recovery` 仅由 `read` 开启，命中唯一同级形态文件时返回 `(canonical, true)`。
pub(super) fn resolve_existing_within_sandbox(
    root: &SandboxRoot,
    input: &str,
    expected: SandboxEntryKind,
    allow_canonical_file_recovery: bool,
    id: Option<u64>,
) -> Result<(PathBuf, bool), Value> {
    reject_unsafe_path_input(input, id)?;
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
    let rel = rel_display(root, &normalized);
    let metadata = match fs::metadata(&target) {
        Ok(meta) => meta,
        Err(_) => {
            if allow_canonical_file_recovery
                && let Some(recovered) = try_canonical_file_recovery(root, &normalized)
            {
                return Ok((recovered, true));
            }
            let prefix = match expected {
                SandboxEntryKind::File => "文件不存在",
                SandboxEntryKind::Directory { missing_prefix, .. }
                | SandboxEntryKind::FileOrDirectory { missing_prefix, .. } => missing_prefix,
            };
            let allow_file_entries = !matches!(expected, SandboxEntryKind::Directory { .. });
            match suggest_for_missing(root, input, &normalized, allow_file_entries) {
                Err(escape_msg) => return Err(error_response(id, escape_msg)),
                Ok(hint) => {
                    let dup_root = detect_duplicated_root_suggestion(root, &rel, &expected);
                    let mut msg = format!("{prefix}: {rel}");
                    if let Some((first_missing, nearest_parent)) = hint.missing_parent {
                        msg.push_str(&format!(
                            "\n首个缺失目录：{first_missing}；最近存在父目录：{nearest_parent}"
                        ));
                    }
                    let merged_suggestions = if let Some((ref root_dir, ref stripped_path)) = dup_root {
                        msg.push_str(&format!(
                            "\n当前工作目标沙箱根已是 {root_dir}，相对路径请勿重复拼接该目录名"
                        ));
                        crate::suggest::merge_priority_suggestions(
                            std::iter::once(stripped_path.clone()),
                            hint.suggestions,
                        )
                    } else {
                        hint.suggestions
                    };
                    if let Some(dym) = crate::suggest::format_did_you_mean(&merged_suggestions) {
                        msg.push_str(&dym);
                    }
                    return Err(error_response(id, msg));
                }
            }
        }
    };
    let canonicalize_prefix = match expected {
        SandboxEntryKind::File => {
            if metadata.is_dir() {
                return Err(error_response(id, format!("路径是目录，不是文件: {rel}")));
            }
            "路径解析失败"
        }
        SandboxEntryKind::Directory {
            wrong_kind_prefix,
            canonicalize_prefix,
            ..
        } => {
            if !metadata.is_dir() {
                return Err(error_response(id, format!("{wrong_kind_prefix}: {rel}")));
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
                format!("{canonicalize_prefix}: {rel} ({err})"),
            ));
        }
    };
    if let Containment::Outside = classify(&root.canonical, &canonical) {
        return Err(error_response(
            id,
            escape_error(input, &canonical, &root.canonical),
        ));
    }
    Ok((canonical, false))
}

/// bash 与 job_start 共用的执行目录沙箱校验（词法 + canonicalize 真实路径两道），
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
    let (canonical, _) = resolve_existing_within_sandbox(
        &root,
        trimmed,
        SandboxEntryKind::Directory {
            missing_prefix: "执行目录不存在或不是目录",
            wrong_kind_prefix: "执行目录是文件不是目录",
            canonicalize_prefix: "执行目录解析失败",
        },
        false,
        id,
    )?;
    Ok(PathBuf::from(display_path(&canonical)))
}

/// 结果路径的展示前缀：搜索起点相对沙箱根的路径（正斜杠）；起点就是根时为空串。
pub(crate) fn display_rel_prefix(root_canonical: &Path, search_dir: &Path) -> String {
    search_dir
        .strip_prefix(root_canonical)
        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default()
}

#[derive(Debug)]
pub(crate) enum ReadTarget {
    File {
        canonical: PathBuf,
        rel_path: String,
        auto_matched: bool,
    },
    Dir {
        root_canonical: PathBuf,
        dir_canonical: PathBuf,
        rel_path: String,
    },
}

/// read 专用：接受沙箱根内的文件或目录（词法 + canonicalize 双道验根），按真实节点类型分流；
/// 目标文件不存在时允许同目录单文件唯一 canonical 静默恢复。
pub(crate) fn open_read_target(
    root_str: &str,
    path_str: &str,
    id: Option<u64>,
) -> Result<ReadTarget, Value> {
    if path_str.trim().is_empty() {
        return Err(error_response(id, "path 不能为空"));
    }
    let root = resolve_root(root_str, id)?;
    let (canonical, auto_matched) = resolve_existing_within_sandbox(
        &root,
        path_str,
        SandboxEntryKind::FileOrDirectory {
            missing_prefix: "文件或目录不存在",
            canonicalize_prefix: "路径解析失败",
        },
        true,
        id,
    )?;
    let rel_path = rel_display(&root, &canonical);
    let is_dir = fs::metadata(&canonical).map(|m| m.is_dir()).unwrap_or(false);
    if is_dir {
        Ok(ReadTarget::Dir {
            root_canonical: root.canonical,
            dir_canonical: canonical,
            rel_path,
        })
    } else {
        Ok(ReadTarget::File {
            canonical,
            rel_path,
            auto_matched,
        })
    }
}

/// edit 专用的「存在性 + 沙箱两道校验」，返回 `(canonical 真实文件路径, 相对沙箱根展示路径)`。
pub(crate) fn open_within_sandbox(
    root_str: &str,
    path_str: &str,
    id: Option<u64>,
) -> Result<(PathBuf, String), Value> {
    if path_str.trim().is_empty() {
        return Err(error_response(id, "path 不能为空"));
    }
    let root = resolve_root(root_str, id)?;
    let (canonical, _) =
        resolve_existing_within_sandbox(&root, path_str, SandboxEntryKind::File, false, id)?;
    let rel_path = rel_display(&root, &canonical);
    Ok((canonical, rel_path))
}

#[derive(Debug)]
pub(crate) struct StrictRegularFileTarget {
    /// 父目录经 canonicalize 验根、末端保持未解引用形态的精确源文件路径。
    pub(crate) raw_leaf_path: PathBuf,
    pub(crate) rel_path: String,
}

/// `file_transfer(delete_source: true)` 专用源路径校验：
/// 1) 严格禁用 `try_canonical_file_recovery` 模糊匹配；
/// 2) 对词法范围与父目录执行双道沙箱验根；
/// 3) 对未解引用的末端路径执行 `fs::symlink_metadata` 校验，拒绝符号链接、目录与特殊节点。
pub(crate) fn resolve_strict_regular_source(
    root_str: &str,
    path_str: &str,
    id: Option<u64>,
) -> Result<StrictRegularFileTarget, Value> {
    if path_str.trim().is_empty() {
        return Err(error_response(id, "path 不能为空"));
    }
    reject_unsafe_path_input(path_str, id)?;
    let root = resolve_root(root_str, id)?;
    let raw_target = Path::new(path_str);
    let target = if raw_target.is_absolute() {
        raw_target.to_path_buf()
    } else {
        root.lexical.join(raw_target)
    };
    let normalized = match ensure_lexically_within(&root, path_str, &target) {
        Ok(p) => p,
        Err(message) => return Err(error_response(id, message)),
    };
    if classify(&root.lexical, &normalized) == Containment::RootItself
        || classify(&root.canonical, &normalized) == Containment::RootItself
    {
        return Err(error_response(
            id,
            "源路径不能是沙箱根目录本身: .".to_string(),
        ));
    }
    let rel = rel_display(&root, &normalized);
    let Some(parent) = normalized.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err(error_response(id, format!("源路径缺少有效父目录: {rel}")));
    };
    let Some(file_name) = normalized.file_name().filter(|n| !n.is_empty()) else {
        return Err(error_response(id, format!("源路径缺少有效文件名: {rel}")));
    };
    let parent_canonical = match fs::canonicalize(parent) {
        Ok(p) => p,
        Err(_) => {
            return Err(error_response(id, format!("文件不存在: {rel}")));
        }
    };
    if classify(&root.canonical, &parent_canonical) == Containment::Outside {
        return Err(error_response(
            id,
            escape_error(path_str, &parent_canonical, &root.canonical),
        ));
    }
    let raw_leaf_path = parent_canonical.join(file_name);
    let sym_meta = match fs::symlink_metadata(&raw_leaf_path) {
        Ok(m) => m,
        Err(_) => {
            return Err(error_response(
                id,
                format!("文件不存在（delete_source 模式禁用相似文件名模糊匹配）: {rel}"),
            ));
        }
    };
    if sym_meta.file_type().is_symlink() {
        return Err(error_response(
            id,
            format!("源路径是符号链接，delete_source 仅允许移动常规文件: {rel}"),
        ));
    }
    if sym_meta.is_dir() {
        return Err(error_response(
            id,
            format!("源路径是目录而非普通文件: {rel}"),
        ));
    }
    if !sym_meta.file_type().is_file() {
        return Err(error_response(id, format!("源路径不是常规文件: {rel}")));
    }
    Ok(StrictRegularFileTarget {
        raw_leaf_path,
        rel_path: rel,
    })
}
