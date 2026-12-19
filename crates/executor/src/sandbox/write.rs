use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::error_response;

use super::existing::resolve_existing_within_sandbox;
use super::{
    Containment, SandboxEntryKind, canonicalize_nearest_ancestor, classify, escape_error,
    lexical_normalize, reject_unsafe_path_input, rel_display, resolve_root,
    root_not_writable_error,
};

#[derive(Debug)]
pub(crate) struct WriteTarget {
    pub(crate) lock_path: PathBuf,
    pub(crate) write_path: PathBuf,
    pub(crate) rel_path: String,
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
    reject_unsafe_path_input(path_str, id)?;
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
            return Err(root_not_writable_error(id));
        }
        Containment::Inside => {}
    }

    let rel = rel_display(&root, &normalized);

    // 第二道：目标路径上已存在的东西按类型处理
    match fs::symlink_metadata(target) {
        Ok(meta) if meta.file_type().is_symlink() => match fs::canonicalize(target) {
            Ok(real) => {
                match classify(&root.canonical, &real) {
                    Containment::Outside => {
                        return Err(error_response(
                            id,
                            escape_error(path_str, &real, &root.canonical),
                        ));
                    }
                    Containment::RootItself => {
                        return Err(root_not_writable_error(id));
                    }
                    Containment::Inside => {}
                }
                if real.is_dir() {
                    return Err(error_response(
                        id,
                        format!("目标路径是指向目录的符号链接，不能作为文件写入: {rel}"),
                    ));
                }
                Ok(WriteTarget {
                    lock_path: real.clone(),
                    write_path: real,
                    rel_path: rel,
                })
            }
            Err(_) => Err(error_response(
                id,
                format!("路径不可写: {rel} 是指向不存在目标的符号链接，拒绝写入"),
            )),
        },
        Ok(meta) if meta.is_dir() => {
            let canonical = fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
            if let Containment::RootItself = classify(&root.canonical, &canonical) {
                return Err(root_not_writable_error(id));
            }
            Err(error_response(
                id,
                format!("目标路径是目录，不能作为文件写入: {rel}"),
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
                    lock_path: real.clone(),
                    write_path: real,
                    rel_path: rel,
                })
            }
            Err(err) => Err(error_response(id, format!("路径解析失败: {rel} ({err})"))),
        },
        Err(_) => {
            // 目标不存在：沿祖先链找到最深已存在节点并验根（防中间符号链接越界），再自动创建缺失父目录
            let Some(parent) = normalized.parent().filter(|p| !p.as_os_str().is_empty()) else {
                return Err(error_response(id, format!("路径没有可写的文件名: {rel}")));
            };
            let Some(name) = normalized.file_name() else {
                return Err(error_response(id, format!("路径没有可写的文件名: {rel}")));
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
                                format!("父目录无法解析: {}", rel_display(&root, parent)),
                            ));
                        };
                        missing_segments.push(seg.to_os_string());
                        let Some(next) = cursor.parent() else {
                            return Err(error_response(
                                id,
                                format!("父目录无法解析: {}", rel_display(&root, parent)),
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
                        format!("父目录不可访问: {} ({err})", rel_display(&root, cursor)),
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
                            rel_display(&root, &ancestor_canonical)
                        ),
                    ));
                }
                Err(err) => {
                    return Err(error_response(
                        id,
                        format!(
                            "父目录不可访问: {} ({err})",
                            rel_display(&root, &ancestor_canonical)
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
                    format!("创建父目录失败: {} ({err})", rel_display(&root, &target_parent)),
                ));
            }
            let candidate = target_parent.join(name);
            match classify(&root.canonical, &candidate) {
                Containment::Outside => Err(error_response(
                    id,
                    escape_error(path_str, &candidate, &root.canonical),
                )),
                Containment::RootItself => Err(root_not_writable_error(id)),
                Containment::Inside => Ok(WriteTarget {
                    lock_path: candidate.clone(),
                    write_path: candidate,
                    rel_path: rel,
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
    let (canonical, _) = resolve_existing_within_sandbox(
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
    let (canonical, _) = resolve_existing_within_sandbox(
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

#[cfg(test)]
mod ticket05_write_symlink_tests {
    use super::*;

    #[test]
    fn write_rejects_symlink_to_dir_and_sandbox_root() {
        let base = std::env::temp_dir().join(format!(
            "nexus-exec-t05-symlink-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let sub = base.join("subdir");
        fs::create_dir_all(&sub).unwrap();

        let link_to_sub = base.join("link_sub");
        let link_to_root = base.join("link_root");

        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_dir(&sub, &link_to_sub).is_ok()
            && std::os::windows::fs::symlink_dir(&base, &link_to_root).is_ok();
        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(&sub, &link_to_sub).is_ok()
            && std::os::unix::fs::symlink(&base, &link_to_root).is_ok();

        if created {
            let r_sub = resolve_write_target(
                base.to_str().unwrap(),
                link_to_sub.to_str().unwrap(),
                Some(1),
            );
            assert!(r_sub.is_err(), "指向目录的符号链接必须拒绝写入");

            let r_root = resolve_write_target(
                base.to_str().unwrap(),
                link_to_root.to_str().unwrap(),
                Some(2),
            );
            assert!(r_root.is_err(), "指向沙箱根的符号链接必须拒绝写入");
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn list_dir_is_routed_to_control_lane_and_output_dir_updates_after_registry_init() {
        assert!(crate::runtime::is_control_request(
            r#"{"id":1,"op":"list_dir","path":"."}"#
        ));
        assert!(crate::is_control_value(&serde_json::json!({
            "id": 1,
            "op": "list_dir",
            "path": "."
        })));

        // 先触发 JOB_REGISTRY 初始化（模拟 seed_job_sequence 早于 init_output_dir）
        crate::jobs::seed_job_sequence(1);
        let prev = crate::output_store::configured_output_dir();
        let tmp_out = std::env::temp_dir().join("nexus-exec-t05-outdir");
        crate::output_store::init_output_dir(Some(tmp_out.clone()));
        assert_eq!(
            crate::output_store::configured_output_dir(),
            Some(tmp_out.clone())
        );
        assert_eq!(
            crate::jobs::JobRegistry::new().effective_output_dir(),
            Some(tmp_out)
        );
        crate::output_store::init_output_dir(prev);
    }
}
