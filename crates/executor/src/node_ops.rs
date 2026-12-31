//! 多节点扩展原语：统一路径授权策略（`CompiledPathPolicy`）、远程目录树枚举（`list_dir`）、
//! 同节点零内存流式对拷（`file_copy`）以及数据面 HTTP 流式直通管道的双道沙箱验根句柄。

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::error_response;
use crate::file_lock;
use crate::media_ops::sniff_media_mime;
use crate::sandbox::{
    Containment, ReadTarget, classify, display_path, open_read_target,
    resolve_strict_regular_source, resolve_write_target, root_is_case_insensitive,
};
use crate::wire::SourceFileFingerprint;

static STREAM_PART_SEQ: AtomicU64 = AtomicU64::new(1);
const COPY_CHUNK_BYTES: usize = 64 * 1024;

/// 统一路径授权条目（合并原 `allowedPaths` 与节点 `grants`）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PathGrant {
    pub path: String,
    #[serde(default)]
    pub readonly: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone)]
struct CompiledGrantEntry {
    raw_path: String,
    lexical: PathBuf,
    canonical: Option<PathBuf>,
    readonly: bool,
    label: Option<String>,
}

/// 预编译的节点本地路径白名单策略：
/// - `unrestricted()`：无额外节点级限制（仍执行单次请求的 `root` 双道沙箱校验），适用于本机主控执行器或未设白名单的受信节点；
/// - `restricted(grants)`：仅放行落在 `grants` 白名单内的根目录与路径（即使 `grants` 为空也严格 fail-closed 拒绝越界访问），并强制拦截对 `readonly: true` 目录的写/执行操作。
#[derive(Debug, Clone)]
pub struct CompiledPathPolicy {
    restricted: bool,
    entries: Vec<CompiledGrantEntry>,
}

impl Default for CompiledPathPolicy {
    fn default() -> Self {
        Self::unrestricted()
    }
}

fn lexical_clean(path: &Path) -> Option<PathBuf> {
    let mut out: Vec<Component> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match out.pop() {
                Some(Component::RootDir) | Some(Component::Prefix(_)) | None => return None,
                Some(_) => {}
            },
            other => out.push(other),
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out.into_iter().collect())
    }
}

fn to_slash_path(path: &Path) -> String {
    let clean = display_path(path).replace('\\', "/");
    if clean.len() > 3 && clean.ends_with('/') {
        let stripped = clean.trim_end_matches('/');
        if stripped.is_empty() {
            "/".to_string()
        } else if stripped.len() == 2
            && stripped.as_bytes()[0].is_ascii_alphabetic()
            && stripped.as_bytes()[1] == b':'
        {
            format!("{stripped}/")
        } else {
            stripped.to_string()
        }
    } else {
        clean
    }
}

/// 解析目标路径的真实物理位置：若目标尚不存在，向上寻找最近已存在祖先做 canonicalize 后拼回剩余词法子段。
fn resolve_physical_target(target_lex: &Path) -> Option<PathBuf> {
    if let Ok(c) = fs::canonicalize(target_lex) {
        return Some(PathBuf::from(display_path(&c)));
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = target_lex;
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        }
        if let Ok(c) = fs::canonicalize(parent) {
            let mut out = PathBuf::from(display_path(&c));
            for seg in tail.into_iter().rev() {
                out.push(seg);
            }
            return Some(out);
        }
        cur = parent;
    }
    None
}

impl CompiledPathPolicy {
    pub fn unrestricted() -> Self {
        Self {
            restricted: false,
            entries: Vec::new(),
        }
    }

    pub fn restricted(grants: &[PathGrant]) -> Self {
        let mut entries = Vec::with_capacity(grants.len());
        for g in grants {
            let trimmed = g.path.trim();
            if trimmed.is_empty() {
                continue;
            }
            let normalized = if trimmed.len() == 2
                && trimmed.as_bytes()[0].is_ascii_alphabetic()
                && trimmed.as_bytes()[1] == b':'
            {
                format!("{trimmed}/")
            } else {
                trimmed.to_string()
            };
            let p = Path::new(&normalized);
            if !p.is_absolute() {
                continue;
            }
            let Some(lexical) = lexical_clean(p) else {
                continue;
            };
            let canonical = fs::canonicalize(p)
                .ok()
                .map(|c| PathBuf::from(display_path(&c)));
            entries.push(CompiledGrantEntry {
                raw_path: to_slash_path(&lexical),
                lexical,
                canonical,
                readonly: g.readonly,
                label: g.label.clone(),
            });
        }
        Self {
            restricted: true,
            entries,
        }
    }

    pub fn is_restricted(&self) -> bool {
        self.restricted
    }

    /// 查找覆盖 `target` 真实物理路径的最具体（路径最长）授权条目（严格阻断白名单内软链越界逃逸）。
    fn match_best_grant(&self, target: &Path) -> Option<&CompiledGrantEntry> {
        let target_lex = lexical_clean(target)?;
        let physical = resolve_physical_target(&target_lex);
        let mut best: Option<(&CompiledGrantEntry, usize)> = None;
        for entry in &self.entries {
            let contained = match (&entry.canonical, &physical) {
                (Some(ec), Some(tp)) => classify(ec, tp) != Containment::Outside,
                (None, Some(tp)) => classify(&entry.lexical, tp) != Containment::Outside,
                (None, None) => classify(&entry.lexical, &target_lex) != Containment::Outside,
                (Some(_), None) => false,
            };
            if contained {
                let specificity = entry
                    .canonical
                    .as_ref()
                    .map(|c| c.as_os_str().len())
                    .unwrap_or_else(|| entry.raw_path.len());
                if best.is_none_or(|(prev, best_len)| {
                    specificity > best_len || (specificity == best_len && entry.readonly && !prev.readonly)
                }) {
                    best = Some((entry, specificity));
                }
            }
        }
        best.map(|(entry, _)| entry)
    }

    /// 校验某个请求根目录（以及可选的目标子路径）是否满足节点级授权策略。
    pub fn verify_access(&self, root_str: &str, target_opt: Option<&str>, write_required: bool) -> Result<(), String> {
        if !self.restricted {
            return Ok(());
        }
        if self.entries.is_empty() {
            return Err("该节点已启用受限授权模式，但当前未授予任何可访问目录".to_string());
        }
        crate::sandbox::reject_if_drive_relative(root_str, None).map_err(|val| {
            val.get("error")
                .and_then(Value::as_str)
                .unwrap_or("非法路径（拒绝 Windows 盘符相对路径）")
                .to_string()
        })?;
        let root_path = Path::new(root_str.trim());
        if !root_path.is_absolute() {
            return Err(format!("节点拒绝非绝对根目录: {root_str}"));
        }
        let Some(root_grant) = self.match_best_grant(root_path) else {
            return Err(format!(
                "节点本地路径白名单拒绝访问根目录: {}",
                to_slash_path(root_path)
            ));
        };
        if write_required && root_grant.readonly {
            return Err(format!(
                "节点授权目录 \"{}\" 为只读模式，禁止写入或执行命令",
                root_grant.raw_path
            ));
        }

        if let Some(raw_target) = target_opt.map(str::trim).filter(|s| !s.is_empty()) {
            crate::sandbox::reject_if_drive_relative(raw_target, None).map_err(|val| {
                val.get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("非法路径（拒绝 Windows 盘符相对路径）")
                    .to_string()
            })?;
            let candidate = if Path::new(raw_target).is_absolute() {
                PathBuf::from(raw_target)
            } else {
                root_path.join(raw_target)
            };
            let Some(target_grant) = self.match_best_grant(&candidate) else {
                return Err(format!(
                    "节点本地路径白名单拒绝访问目标路径: {raw_target}"
                ));
            };
            if write_required && target_grant.readonly {
                return Err(format!(
                    "节点授权目录 \"{}\" 为只读模式，禁止写入或执行命令",
                    target_grant.raw_path
                ));
            }
        }
        Ok(())
    }

    /// 在将 JSON 请求交给执行器分发前校验节点白名单。
    pub fn enforce_request(&self, parsed: &Value, id: Option<u64>) -> Result<(), Value> {
        if !self.restricted {
            return Ok(());
        }
        let Some(op) = parsed.get("op").and_then(Value::as_str) else {
            return Err(error_response(id, "受限节点拒绝缺少 op 字段的请求".to_string()));
        };
        match op {
            "ping" | "job_output" | "job_kill" | "list_dir" => Ok(()),
            "read" | "read_media_bytes" | "glob" | "grep" => {
                let root = parsed.get("root").and_then(Value::as_str).unwrap_or("");
                let path = parsed.get("path").and_then(Value::as_str);
                self.verify_access(root, path, false)
                    .map_err(|msg| error_response(id, msg))
            }
            "write" | "edit" => {
                let root = parsed.get("root").and_then(Value::as_str).unwrap_or("");
                let path = parsed.get("path").and_then(Value::as_str);
                self.verify_access(root, path, true)
                    .map_err(|msg| error_response(id, msg))
            }
            "bash" | "job_start" => {
                let root = parsed.get("root").and_then(Value::as_str).unwrap_or("");
                let cwd = parsed.get("cwd").and_then(Value::as_str);
                self.verify_access(root, cwd, true)
                    .map_err(|msg| error_response(id, msg))
            }
            "file_copy" => {
                let src_root = parsed.get("src_root").and_then(Value::as_str).unwrap_or("");
                let src_path = parsed.get("src_path").and_then(Value::as_str);
                let dst_root = parsed.get("dst_root").and_then(Value::as_str).unwrap_or("");
                let dst_path = parsed.get("dst_path").and_then(Value::as_str);
                let delete_source = parsed
                    .get("delete_source")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.verify_access(src_root, src_path, delete_source)
                    .and_then(|()| self.verify_access(dst_root, dst_path, true))
                    .map_err(|msg| error_response(id, msg))
            }
            "file_move_precheck" | "file_unlink_verified" => {
                let root = parsed.get("root").and_then(Value::as_str).unwrap_or("");
                let path = parsed.get("path").and_then(Value::as_str);
                self.verify_access(root, path, true)
                    .map_err(|msg| error_response(id, msg))
            }
            other => Err(error_response(
                id,
                format!("受限节点拒绝未知的操作类型: {other}"),
            )),
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct ListDirRequest {
    pub(crate) id: Option<u64>,
    #[serde(default)]
    pub(crate) path: Option<String>,
}

#[cfg(windows)]
fn list_system_roots() -> Vec<(String, String)> {
    // SAFETY: GetLogicalDrives 无入参且无内存别名风险，仅返回 26 个盘符位掩码。
    let mask = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
    let mut drives = Vec::new();
    for i in 0..26u32 {
        if (mask & (1u32 << i)) != 0 {
            let letter = (b'A' + i as u8) as char;
            let root = format!("{letter}:/");
            drives.push((root.clone(), root));
        }
    }
    drives
}

#[cfg(not(windows))]
fn list_system_roots() -> Vec<(String, String)> {
    let mut roots = vec![("/".to_string(), "/".to_string())];
    if let Some(home) = std::env::var_os("HOME") {
        let p = PathBuf::from(home);
        if p.is_dir() {
            let s = to_slash_path(&p);
            if s != "/" {
                roots.push((format!("~ ({s})"), s));
            }
        }
    }
    roots
}

fn compute_parent_slash(dir: &Path, grant_floor: Option<&Path>) -> Option<String> {
    if let Some(floor) = grant_floor
        && classify(floor, dir) == Containment::RootItself
    {
        // 已到授权根目录顶层：返回空串表示退回授权根目录列表
        return Some(String::new());
    }
    match dir.parent() {
        Some(parent) if !parent.as_os_str().is_empty() && parent != dir => {
            if let Some(floor) = grant_floor
                && classify(floor, parent) == Containment::Outside
            {
                return Some(String::new());
            }
            Some(to_slash_path(parent))
        }
        _ => {
            // 位于盘符根（如 D:/）：Windows 下允许退回 "" 盘符列表，Unix 根 "/" 无上级
            if cfg!(windows) || grant_floor.is_some() {
                Some(String::new())
            } else {
                None
            }
        }
    }
}

/// 枚举目录树直属子文件夹（供 WebUI 新建项目时远程浏览节点目录树）。
pub(crate) fn run_list_dir(request: &ListDirRequest, policy: Option<&CompiledPathPolicy>) -> Value {
    let id = request.id;
    let raw_path = request.path.as_deref().map(str::trim).unwrap_or("");

    if raw_path.is_empty() {
        if let Some(pol) = policy
            && pol.is_restricted()
        {
            let entries: Vec<Value> = pol
                .entries
                .iter()
                .map(|e| {
                    let display_name = match &e.label {
                        Some(lbl) if !lbl.trim().is_empty() => format!("{} ({})", lbl.trim(), e.raw_path),
                        _ => e.raw_path.clone(),
                    };
                    json!({
                        "name": display_name,
                        "path": e.raw_path,
                        "readonly": e.readonly,
                        "is_dir": true
                    })
                })
                .collect();
            return json!({
                "id": id,
                "ok": true,
                "current": "",
                "parent": Value::Null,
                "restricted": true,
                "entries": entries
            });
        }

        let roots = list_system_roots();
        let entries: Vec<Value> = roots
            .into_iter()
            .map(|(name, path)| {
                json!({
                    "name": name,
                    "path": path,
                    "readonly": false,
                    "is_dir": true
                })
            })
            .collect();
        return json!({
            "id": id,
            "ok": true,
            "current": "",
            "parent": Value::Null,
            "restricted": false,
            "entries": entries
        });
    }

    let target = Path::new(raw_path);
    if !target.is_absolute() {
        return error_response(id, format!("浏览目录需要绝对路径，收到: {raw_path}"));
    }
    let Some(clean_target) = lexical_clean(target) else {
        return error_response(id, format!("目录路径非法: {raw_path}"));
    };

    let mut grant_floor: Option<PathBuf> = None;
    let mut current_readonly = false;
    if let Some(pol) = policy
        && pol.is_restricted()
    {
        match pol.match_best_grant(&clean_target) {
            Some(grant) => {
                grant_floor = grant.canonical.clone().or_else(|| Some(grant.lexical.clone()));
                current_readonly = grant.readonly;
            }
            None => {
                return error_response(
                    id,
                    format!("节点本地路径白名单拒绝浏览该目录: {}", to_slash_path(&clean_target)),
                );
            }
        }
    }

    let canonical_dir = match fs::canonicalize(&clean_target) {
        Ok(p) => PathBuf::from(display_path(&p)),
        Err(err) => {
            return error_response(
                id,
                format!("目录不存在或不可访问: {} ({err})", to_slash_path(&clean_target)),
            );
        }
    };
    if !fs::metadata(&canonical_dir).map(|m| m.is_dir()).unwrap_or(false) {
        return error_response(
            id,
            format!("路径不是文件夹: {}", to_slash_path(&canonical_dir)),
        );
    }
    if let Some(ref floor) = grant_floor
        && classify(floor, &canonical_dir) == Containment::Outside
    {
        return error_response(
            id,
            format!("目录符号链接超出节点授权范围: {}", to_slash_path(&canonical_dir)),
        );
    }

    let read_dir = match fs::read_dir(&canonical_dir) {
        Ok(rd) => rd,
        Err(err) => {
            return error_response(
                id,
                format!("读取目录失败: {} ({err})", to_slash_path(&canonical_dir)),
            );
        }
    };

    let mut subdirs: Vec<(String, String, String)> = Vec::new();
    for entry_res in read_dir {
        let Ok(entry) = entry_res else {
            continue;
        };
        if let Ok(ft) = entry.file_type()
            && !ft.is_dir()
            && !ft.is_symlink()
        {
            continue;
        }
        let Ok(real) = fs::canonicalize(entry.path()) else {
            continue;
        };
        let real = PathBuf::from(display_path(&real));
        let Ok(meta) = fs::metadata(&real) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        if let Some(ref floor) = grant_floor
            && classify(floor, &real) == Containment::Outside
        {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.is_empty() {
            continue;
        }
        let lower = name.to_lowercase();
        let child_slash = to_slash_path(&PathBuf::from(display_path(&canonical_dir)).join(&name));
        subdirs.push((lower, name, child_slash));
        if subdirs.len() >= 5_000 {
            break;
        }
    }

    subdirs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let entries: Vec<Value> = subdirs
        .into_iter()
        .map(|(_, name, path)| {
            json!({
                "name": name,
                "path": path,
                "readonly": current_readonly,
                "is_dir": true
            })
        })
        .collect();

    let clean_current = PathBuf::from(display_path(&canonical_dir));
    let clean_floor = grant_floor.map(|f| PathBuf::from(display_path(&f)));
    let parent = compute_parent_slash(&clean_current, clean_floor.as_deref());

    json!({
        "id": id,
        "ok": true,
        "current": to_slash_path(&clean_current),
        "parent": parent,
        "restricted": policy.is_some_and(CompiledPathPolicy::is_restricted),
        "readonly": current_readonly,
        "entries": entries
    })
}

#[derive(Deserialize)]
pub(crate) struct FileCopyRequest {
    pub(crate) id: u64,
    pub(crate) src_root: String,
    pub(crate) src_path: String,
    pub(crate) dst_root: String,
    pub(crate) dst_path: String,
    #[serde(default)]
    pub(crate) overwrite: bool,
    #[serde(default)]
    pub(crate) delete_source: bool,
}

#[derive(Deserialize)]
pub(crate) struct FileMovePrecheckRequest {
    pub(crate) id: Option<u64>,
    pub(crate) root: String,
    pub(crate) path: String,
}

#[derive(Deserialize)]
pub(crate) struct FileUnlinkVerifiedRequest {
    pub(crate) id: Option<u64>,
    pub(crate) root: String,
    pub(crate) path: String,
    pub(crate) fingerprint: SourceFileFingerprint,
    pub(crate) expected_bytes: u64,
}

pub fn format_partial_move_failure(bytes: u64, sha256: &str, reason: &str) -> String {
    format!(
        "目标文件已写入并完成校验（{bytes} 字节，SHA-256: {sha256}），但源文件未能删除（已保留有效目标文件）：{reason}"
    )
}

fn metadata_mtime_parts(meta: &fs::Metadata) -> (Option<i64>, Option<u32>) {
    let Ok(mtime) = meta.modified() else {
        return (None, None);
    };
    match mtime.duration_since(UNIX_EPOCH) {
        Ok(d) => (Some(d.as_secs() as i64), Some(d.subsec_nanos())),
        Err(e) => {
            let d = e.duration();
            if d.subsec_nanos() == 0 {
                (Some(-(d.as_secs() as i64)), Some(0))
            } else {
                (
                    Some(-(d.as_secs() as i64) - 1),
                    Some(1_000_000_000 - d.subsec_nanos()),
                )
            }
        }
    }
}

#[cfg(windows)]
fn win_handle_identity_and_attrs(file: &File) -> Option<(u64, u64, u32)> {
    use std::mem::MaybeUninit;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::zeroed();
    // SAFETY: `file` 为当前存活的已打开文件句柄，`info.as_mut_ptr()` 为栈上对齐且已清零的可写结构体指针。
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, info.as_mut_ptr()) };
    if ok == 0 {
        return None;
    }
    // SAFETY: `GetFileInformationByHandle` 返回非零表示内核已完整写入结构体字段。
    let info = unsafe { info.assume_init() };
    let dev = info.dwVolumeSerialNumber as u64;
    let ino = ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64);
    Some((dev, ino, info.dwFileAttributes))
}

fn open_file_os_identity(file: &File, meta: &fs::Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = file;
        Some((meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        let _ = meta;
        win_handle_identity_and_attrs(file).map(|(dev, ino, _)| (dev, ino))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (file, meta);
        None
    }
}

fn query_path_os_identity(path: &Path, no_follow_reparse: bool) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = if no_follow_reparse {
            fs::symlink_metadata(path).ok()?
        } else {
            fs::metadata(path).ok()?
        };
        Some((meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        let mut flags = FILE_FLAG_BACKUP_SEMANTICS;
        if no_follow_reparse {
            flags |= FILE_FLAG_OPEN_REPARSE_POINT;
        }
        let handle = OpenOptions::new()
            .access_mode(0)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(flags)
            .open(path)
            .ok()?;
        let (dev, ino, attrs) = win_handle_identity_and_attrs(&handle)?;
        if no_follow_reparse && (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return None;
        }
        Some((dev, ino))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, no_follow_reparse);
        None
    }
}

fn open_no_follow_regular_file(raw_leaf_path: &Path, rel_path: &str) -> Result<(File, SourceFileFingerprint), String> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        opts.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = opts
        .open(raw_leaf_path)
        .map_err(|e| format!("打开源文件失败: {rel_path} ({e})"))?;
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        };
        if let Some((_, _, attrs)) = win_handle_identity_and_attrs(&file) {
            if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                return Err(format!(
                    "源路径是符号链接或重解析点，delete_source 仅允许移动常规文件: {rel_path}"
                ));
            }
            if (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                return Err(format!("源路径是目录而非普通文件: {rel_path}"));
            }
        }
    }
    let meta = file
        .metadata()
        .map_err(|e| format!("读取源文件元信息失败: {rel_path} ({e})"))?;
    if !meta.is_file() {
        return Err(format!("源路径不是常规文件: {rel_path}"));
    }
    let (os_dev, os_ino) = match open_file_os_identity(&file, &meta) {
        Some((d, i)) => (Some(d), Some(i)),
        None => (None, None),
    };
    let (mtime_sec, mtime_nanos) = metadata_mtime_parts(&meta);
    let fp = SourceFileFingerprint {
        bytes: meta.len(),
        mtime_sec,
        mtime_nanos,
        os_dev,
        os_ino,
    };
    Ok((file, fp))
}

fn is_same_physical_file_target(
    src_path: &Path,
    src_id: Option<(u64, u64)>,
    dst_write_path: &Path,
) -> bool {
    if fs::metadata(dst_write_path).is_ok() {
        if let (Some(s_id), Some(d_id)) = (src_id, query_path_os_identity(dst_write_path, false)) {
            return s_id == d_id;
        }
        if let (Ok(s_canon), Ok(d_canon)) =
            (fs::canonicalize(src_path), fs::canonicalize(dst_write_path))
        {
            return classify(&s_canon, &d_canon) == Containment::RootItself;
        }
        return dst_write_path == src_path;
    }

    let (Some(src_parent), Some(dst_parent)) = (src_path.parent(), dst_write_path.parent()) else {
        return false;
    };
    let (Some(src_name), Some(dst_name)) = (src_path.file_name(), dst_write_path.file_name()) else {
        return false;
    };
    let same_parent = match (
        query_path_os_identity(src_parent, false),
        query_path_os_identity(dst_parent, false),
    ) {
        (Some(sp), Some(dp)) => sp == dp,
        _ => match (fs::canonicalize(src_parent), fs::canonicalize(dst_parent)) {
            (Ok(sc), Ok(dc)) => classify(&sc, &dc) == Containment::RootItself,
            _ => src_parent == dst_parent,
        },
    };
    if !same_parent {
        return false;
    }
    if root_is_case_insensitive(dst_parent) {
        src_name.to_string_lossy().to_lowercase() == dst_name.to_string_lossy().to_lowercase()
    } else {
        src_name == dst_name
    }
}

fn verify_and_unlink_regular_source(
    raw_leaf_path: &Path,
    expected_fp: &SourceFileFingerprint,
    expected_bytes: u64,
) -> Result<(), String> {
    let sym_meta = fs::symlink_metadata(raw_leaf_path)
        .map_err(|e| format!("复核源文件状态失败: {e}"))?;
    if sym_meta.file_type().is_symlink() || !sym_meta.file_type().is_file() {
        return Err("源文件在传输期间已被替换为符号链接或非普通文件，已拒绝删除".to_string());
    }
    let cur_bytes = sym_meta.len();
    let (cur_sec, cur_nanos) = metadata_mtime_parts(&sym_meta);
    let mtime_changed = (expected_fp.mtime_sec.is_some() && cur_sec != expected_fp.mtime_sec)
        || (expected_fp.mtime_nanos.is_some() && cur_nanos != expected_fp.mtime_nanos);
    if cur_bytes != expected_bytes || cur_bytes != expected_fp.bytes || mtime_changed {
        return Err("源文件在传输期间已被并发改写（大小或修改时间变更），已拒绝删除新文件".to_string());
    }
    if let (Some(exp_dev), Some(exp_ino)) = (expected_fp.os_dev, expected_fp.os_ino) {
        match query_path_os_identity(raw_leaf_path, true) {
            Some((cur_dev, cur_ino)) if cur_dev == exp_dev && cur_ino == exp_ino => {}
            Some(_) => {
                return Err("源文件在传输期间已被替换为其他文件（物理文件标识变更），已拒绝删除新文件".to_string());
            }
            None => {
                return Err("无法复核源文件物理身份标识，已保守拒绝删除".to_string());
            }
        }
    }
    fs::remove_file(raw_leaf_path).map_err(|e| format!("删除源文件失败: {e}"))
}

pub(crate) fn run_file_move_precheck(request: &FileMovePrecheckRequest) -> Value {
    let id = request.id;
    let strict = match resolve_strict_regular_source(&request.root, &request.path, id) {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    let (file, fp) = match open_no_follow_regular_file(&strict.raw_leaf_path, &strict.rel_path) {
        Ok(pair) => pair,
        Err(msg) => return error_response(id, msg),
    };
    drop(file);
    json!({
        "id": id,
        "ok": true,
        "rel_path": strict.rel_path,
        "fingerprint": fp,
    })
}

pub(crate) fn run_file_unlink_verified(request: &FileUnlinkVerifiedRequest) -> Value {
    let id = request.id;
    let strict = match resolve_strict_regular_source(&request.root, &request.path, id) {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    if let Err(msg) = verify_and_unlink_regular_source(
        &strict.raw_leaf_path,
        &request.fingerprint,
        request.expected_bytes,
    ) {
        return error_response(id, msg);
    }
    json!({
        "id": id,
        "ok": true,
        "deleted": true,
    })
}

/// 同节点流式文件对拷或校验后移动（64 KiB 分块 + SHA-256 摘要 + `.part` 临时文件原子替换）。
pub(crate) fn run_file_copy(request: &FileCopyRequest, cancel: &AtomicBool) -> Value {
    let id = Some(request.id);
    let (src_read_path, mut opened_move_src): (PathBuf, Option<(File, SourceFileFingerprint)>) =
        if request.delete_source {
            let strict =
                match resolve_strict_regular_source(&request.src_root, &request.src_path, id) {
                    Ok(t) => t,
                    Err(resp) => return resp,
                };
            let (file, fp) =
                match open_no_follow_regular_file(&strict.raw_leaf_path, &strict.rel_path) {
                    Ok(pair) => pair,
                    Err(msg) => return error_response(id, msg),
                };
            (strict.raw_leaf_path, Some((file, fp)))
        } else {
            let canonical = match open_read_target(&request.src_root, &request.src_path, id) {
                Ok(ReadTarget::File { canonical, .. }) => canonical,
                Ok(ReadTarget::Dir { rel_path, .. }) => {
                    return error_response(id, format!("源路径是目录而非普通文件: {rel_path}"));
                }
                Err(resp) => return resp,
            };
            (canonical, None)
        };

    let dst_target = match resolve_write_target(&request.dst_root, &request.dst_path, id) {
        Ok(t) => t,
        Err(resp) => return resp,
    };

    let src_os_id = match opened_move_src.as_ref() {
        Some((_, fp)) => fp.os_dev.zip(fp.os_ino),
        None => query_path_os_identity(&src_read_path, false),
    };
    if is_same_physical_file_target(&src_read_path, src_os_id, &dst_target.write_path) {
        return error_response(
            id,
            if request.delete_source {
                "源文件与目标文件指向同一物理文件，已拒绝移动以防误删数据"
            } else {
                "源文件与目标文件指向同一物理路径，无需复制"
            },
        );
    }

    let _guard = file_lock::acquire(&dst_target.lock_path);
    let existed = dst_target.write_path.exists();
    if existed && !request.overwrite {
        return error_response(
            id,
            format!(
                "目标文件已存在且未开启 overwrite: {}；如需覆盖请传 overwrite: true",
                dst_target.rel_path
            ),
        );
    }

    let (mut src_file, frozen_move_fp) = match opened_move_src.take() {
        Some((f, fp)) => (f, Some(fp)),
        None => match File::open(&src_read_path) {
            Ok(f) => (f, None),
            Err(err) => return error_response(id, format!("打开源文件失败: {err}")),
        },
    };

    let part_path = make_part_path(&dst_target.write_path);
    let mut part_file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part_path)
    {
        Ok(f) => f,
        Err(err) => return error_response(id, format!("创建目标临时文件失败: {err}")),
    };

    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; COPY_CHUNK_BYTES];
    let mut total_bytes: u64 = 0;

    loop {
        if cancel.load(Ordering::Acquire) {
            drop(part_file);
            let _ = fs::remove_file(&part_path);
            return error_response(id, "文件复制已取消");
        }
        match src_file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if let Err(err) = part_file.write_all(&buf[..n]) {
                    drop(part_file);
                    let _ = fs::remove_file(&part_path);
                    return error_response(id, format!("写入目标文件失败: {err}"));
                }
                hasher.update(&buf[..n]);
                total_bytes += n as u64;
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => {
                drop(part_file);
                let _ = fs::remove_file(&part_path);
                return error_response(id, format!("读取源文件失败: {err}"));
            }
        }
    }

    if let Err(err) = part_file.flush() {
        drop(part_file);
        let _ = fs::remove_file(&part_path);
        return error_response(id, format!("刷新目标文件缓冲失败: {err}"));
    }
    drop(part_file);

    drop(src_file);

    if let Err(err) = atomic_replace_file(&part_path, &dst_target.write_path) {
        let _ = fs::remove_file(&part_path);
        return error_response(id, format!("替换目标文件失败: {err}"));
    }

    let sha256_hex = format!("{:x}", hasher.finalize());
    if let Some(ref fp) = frozen_move_fp
        && let Err(unlink_reason) =
            verify_and_unlink_regular_source(&src_read_path, fp, total_bytes)
    {
        return error_response(
            id,
            format_partial_move_failure(total_bytes, &sha256_hex, &unlink_reason),
        );
    }

    json!({
        "id": request.id,
        "ok": true,
        "bytes": total_bytes,
        "sha256": sha256_hex,
        "created": !existed,
        "rel_path": dst_target.rel_path
    })
}

fn make_part_path(write_path: &Path) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let pid = std::process::id();
    let seq = STREAM_PART_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = write_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "transfer".to_string());
    write_path.with_file_name(format!(".{file_name}.nexus-part.{pid}.{ts}.{seq}"))
}

fn atomic_replace_file(src_part: &Path, dst: &Path) -> std::io::Result<()> {
    let attempts = if cfg!(windows) { 5 } else { 1 };
    let mut last_err = None;
    for i in 0..attempts {
        match fs::rename(src_part, dst) {
            Ok(()) => return Ok(()),
            Err(err) => {
                if i + 1 < attempts {
                    std::thread::sleep(std::time::Duration::from_millis(25));
                    last_err = Some(err);
                    continue;
                }
                return Err(err);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("rename failed")))
}

/// 经双道沙箱验根并完成魔数嗅探的流式读取文件句柄（零整文件读入内存）。
pub struct VerifiedReadStream {
    pub file: File,
    pub bytes: u64,
    pub rel_path: String,
    pub sniffed_mime: Option<&'static str>,
}

/// 为数据面流式上行（远端 `/media/:token` 或跨节点 `file_transfer` 源端）打开并校验文件。
/// 当 `strict_move_fingerprint` 为 `Some` 时，强制执行写权限校验、禁用模糊匹配、校验未解引用 `symlink_metadata` 并核对指纹一致。
pub fn open_verified_file_for_stream(
    root: &str,
    path: &str,
    policy: Option<&CompiledPathPolicy>,
    strict_move_fingerprint: Option<&SourceFileFingerprint>,
) -> Result<VerifiedReadStream, String> {
    if let Some(expected_fp) = strict_move_fingerprint {
        let (stream, actual_fp) = open_strict_move_file_for_stream(root, path, policy)?;
        if &actual_fp != expected_fp {
            return Err("源文件在预检后打开流前已被并发修改或替换（指纹不匹配），已中止移动传输".to_string());
        }
        return Ok(stream);
    }
    if let Some(pol) = policy {
        pol.verify_access(root, Some(path), false)?;
    }
    let (canonical, rel_path) = match open_read_target(root, path, None) {
        Ok(ReadTarget::File {
            canonical,
            rel_path,
            ..
        }) => (canonical, rel_path),
        Ok(ReadTarget::Dir { rel_path, .. }) => {
            return Err(format!("路径是目录而非普通文件: {rel_path}"));
        }
        Err(val) => {
            let msg = val
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("沙箱路径校验失败");
            return Err(msg.to_string());
        }
    };

    let mut file = File::open(&canonical).map_err(|e| format!("读取文件失败: {rel_path} ({e})"))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("读取文件元信息失败: {rel_path} ({e})"))?;
    if !meta.is_file() {
        return Err(format!("路径不是常规文件: {rel_path}"));
    }
    let mut header = [0u8; 16];
    let n = file
        .read(&mut header)
        .map_err(|e| format!("读取文件头失败: {rel_path} ({e})"))?;
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("重置文件偏移失败: {rel_path} ({e})"))?;

    Ok(VerifiedReadStream {
        file,
        bytes: meta.len(),
        rel_path,
        sniffed_mime: sniff_media_mime(&header[..n]),
    })
}

/// 为跨节点 `file_transfer(delete_source: true)` 源端单句柄打开常规文件并冻结 `SourceFileFingerprint`（禁用模糊匹配与符号链接跟随）。
pub fn open_strict_move_file_for_stream(
    root: &str,
    path: &str,
    policy: Option<&CompiledPathPolicy>,
) -> Result<(VerifiedReadStream, SourceFileFingerprint), String> {
    if let Some(pol) = policy {
        pol.verify_access(root, Some(path), true)?;
    }
    let strict = resolve_strict_regular_source(root, path, None).map_err(|val| {
        val.get("error")
            .and_then(Value::as_str)
            .unwrap_or("源路径校验失败")
            .to_string()
    })?;
    let (mut file, fp) = open_no_follow_regular_file(&strict.raw_leaf_path, &strict.rel_path)?;
    let mut header = [0u8; 16];
    let n = file
        .read(&mut header)
        .map_err(|e| format!("读取文件头失败: {} ({e})", strict.rel_path))?;
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("重置文件偏移失败: {} ({e})", strict.rel_path))?;
    Ok((
        VerifiedReadStream {
            file,
            bytes: fp.bytes,
            rel_path: strict.rel_path,
            sniffed_mime: sniff_media_mime(&header[..n]),
        },
        fp,
    ))
}

/// 经双道沙箱验根的流式写入目标描述（先写 `part_path`，校验完成后调用 `commit_stream_write` 原子落盘）。
pub struct VerifiedWriteStreamTarget {
    pub lock_path: PathBuf,
    pub write_path: PathBuf,
    pub part_path: PathBuf,
    pub rel_path: String,
    pub overwrite: bool,
}

pub fn prepare_verified_write_for_stream(
    root: &str,
    path: &str,
    overwrite: bool,
    policy: Option<&CompiledPathPolicy>,
) -> Result<VerifiedWriteStreamTarget, String> {
    if let Some(pol) = policy {
        pol.verify_access(root, Some(path), true)?;
    }
    let target = resolve_write_target(root, path, None).map_err(|val| {
        val.get("error")
            .and_then(Value::as_str)
            .unwrap_or("目标写入路径校验失败")
            .to_string()
    })?;

    if target.write_path.exists() && !overwrite {
        return Err(format!(
            "目标文件已存在且未开启 overwrite: {}；如需覆盖请传 overwrite: true",
            target.rel_path
        ));
    }
    let part_path = make_part_path(&target.write_path);
    Ok(VerifiedWriteStreamTarget {
        lock_path: target.lock_path,
        write_path: target.write_path,
        part_path,
        rel_path: target.rel_path,
        overwrite,
    })
}

/// 在文件级互斥锁保护下复核 `overwrite` 并将流式写入完毕的 `.part` 临时文件原子替换为目标文件。
pub fn commit_verified_write_stream(target: &VerifiedWriteStreamTarget) -> Result<bool, String> {
    let _guard = file_lock::acquire(&target.lock_path);
    let existed = target.write_path.exists();
    if existed && !target.overwrite {
        let _ = fs::remove_file(&target.part_path);
        return Err(format!(
            "目标文件已存在且未开启 overwrite: {}",
            target.rel_path
        ));
    }
    if let Err(err) = atomic_replace_file(&target.part_path, &target.write_path) {
        let _ = fs::remove_file(&target.part_path);
        return Err(format!("替换目标文件失败: {} ({err})", target.rel_path));
    }
    Ok(!existed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiled_path_policy_enforces_grants_and_readonly() {
        let base = std::env::temp_dir().join(format!("nexus-nodeops-pol-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let ro_dir = base.join("ro");
        let rw_dir = base.join("rw");
        let out_dir = base.join("outside");
        fs::create_dir_all(&ro_dir).unwrap();
        fs::create_dir_all(&rw_dir).unwrap();
        fs::create_dir_all(&out_dir).unwrap();

        let policy = CompiledPathPolicy::restricted(&[
            PathGrant {
                path: ro_dir.to_string_lossy().into_owned(),
                readonly: true,
                label: Some("只读目录".into()),
            },
            PathGrant {
                path: rw_dir.to_string_lossy().into_owned(),
                readonly: false,
                label: Some("读写目录".into()),
            },
        ]);

        assert!(policy.verify_access(&ro_dir.to_string_lossy(), Some("a.txt"), false).is_ok());
        assert!(policy.verify_access(&ro_dir.to_string_lossy(), Some("a.txt"), true).is_err());
        assert!(policy.verify_access(&rw_dir.to_string_lossy(), Some("a.txt"), true).is_ok());
        assert!(policy.verify_access(&out_dir.to_string_lossy(), None, false).is_err());

        let top_browse = run_list_dir(&ListDirRequest { id: Some(1), path: None }, Some(&policy));
        assert_eq!(top_browse["ok"], json!(true));
        assert_eq!(top_browse["entries"].as_array().unwrap().len(), 2);

        let deny_browse = run_list_dir(
            &ListDirRequest {
                id: Some(2),
                path: Some(out_dir.to_string_lossy().into_owned()),
            },
            Some(&policy),
        );
        assert_eq!(deny_browse["ok"], json!(false));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn file_copy_streams_and_verifies_sha256_and_overwrite() {
        let base = std::env::temp_dir().join(format!("nexus-nodeops-copy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let root_str = base.to_string_lossy().into_owned();
        let src = base.join("src.bin");
        let dst = base.join("sub").join("dst.bin");
        let payload = b"hello pure rust multi-node stream transfer!";
        fs::write(&src, payload).unwrap();

        let res = run_file_copy(
            &FileCopyRequest {
                id: 10,
                src_root: root_str.clone(),
                src_path: src.to_string_lossy().into_owned(),
                dst_root: root_str.clone(),
                dst_path: dst.to_string_lossy().into_owned(),
                overwrite: false,
                delete_source: false,
            },
            &AtomicBool::new(false),
        );
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["bytes"], json!(payload.len() as u64));
        assert_eq!(res["created"], json!(true));
        assert_eq!(fs::read(&dst).unwrap(), payload);

        // 第二次不带 overwrite 应拒绝覆盖
        let res_no_ow = run_file_copy(
            &FileCopyRequest {
                id: 11,
                src_root: root_str.clone(),
                src_path: src.to_string_lossy().into_owned(),
                dst_root: root_str,
                dst_path: dst.to_string_lossy().into_owned(),
                overwrite: false,
                delete_source: false,
            },
            &AtomicBool::new(false),
        );
        assert_eq!(res_no_ow["ok"], json!(false));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn verified_move_enforces_exact_regular_file_same_inode_guard_and_toctou_fingerprint() {
        let base = std::env::temp_dir().join(format!(
            "nexus-nodeops-move-{}-{}",
            std::process::id(),
            crate::jobs::now_epoch_ms()
        ));
        let _ = fs::remove_dir_all(&base);
        let ro_dir = base.join("ro");
        let rw_src = base.join("rw_src");
        let rw_dst = base.join("rw_dst");
        fs::create_dir_all(&ro_dir).unwrap();
        fs::create_dir_all(&rw_src).unwrap();
        fs::create_dir_all(&rw_dst).unwrap();

        let ro_str = ro_dir.to_string_lossy().into_owned();
        let src_root = rw_src.to_string_lossy().into_owned();
        let dst_root = rw_dst.to_string_lossy().into_owned();
        let cancel = AtomicBool::new(false);

        let policy = CompiledPathPolicy::restricted(&[
            PathGrant {
                path: ro_str.clone(),
                readonly: true,
                label: None,
            },
            PathGrant {
                path: src_root.clone(),
                readonly: false,
                label: None,
            },
            PathGrant {
                path: dst_root.clone(),
                readonly: false,
                label: None,
            },
        ]);

        // 1) 受限节点只读源目录：file_copy(delete_source=true) 与 file_move_precheck 均前置拒绝且无残留
        fs::write(ro_dir.join("ro.txt"), b"readonly-data").unwrap();
        let ro_copy = crate::handle_value_with_policy(
            json!({
                "id": 1,
                "op": "file_copy",
                "src_root": ro_str,
                "src_path": ro_dir.join("ro.txt").to_string_lossy(),
                "dst_root": dst_root,
                "dst_path": rw_dst.join("from_ro.txt").to_string_lossy(),
                "overwrite": true,
                "delete_source": true
            }),
            &cancel,
            Some(&policy),
        );
        assert_eq!(ro_copy["ok"], json!(false), "只读源目录必须拒绝 delete_source: {ro_copy}");
        assert!(ro_copy["error"].as_str().unwrap_or("").contains("只读"));
        assert!(ro_dir.join("ro.txt").exists());
        assert!(!rw_dst.join("from_ro.txt").exists());

        let ro_pre = crate::handle_value_with_policy(
            json!({
                "id": 2,
                "op": "file_move_precheck",
                "root": ro_str,
                "path": ro_dir.join("ro.txt").to_string_lossy()
            }),
            &cancel,
            Some(&policy),
        );
        assert_eq!(ro_pre["ok"], json!(false));

        // 2) 禁用相似文件名模糊匹配（例如 NBSP vs 普通空格）：普通 read 会自动恢复，delete_source=true 必须拒绝
        fs::write(rw_src.join("report\u{00A0}v1.txt"), b"fuzzy-content").unwrap();
        let fuzzy_move = crate::handle_value_with_policy(
            json!({
                "id": 3,
                "op": "file_copy",
                "src_root": src_root,
                "src_path": rw_src.join("report v1.txt").to_string_lossy(),
                "dst_root": dst_root,
                "dst_path": rw_dst.join("fuzzy_out.txt").to_string_lossy(),
                "delete_source": true
            }),
            &cancel,
            Some(&policy),
        );
        assert_eq!(fuzzy_move["ok"], json!(false), "delete_source 必须禁用模糊匹配: {fuzzy_move}");
        assert!(rw_src.join("report\u{00A0}v1.txt").exists());
        assert!(!rw_dst.join("fuzzy_out.txt").exists());

        // 3) 同一物理文件拦截：硬链接别名（及 Windows/macOS 大小写变体）在写入前立即拒绝，原文件完好保留
        let orig = rw_src.join("Alpha.bin");
        let hard_alias = rw_src.join("alpha_hardlink.bin");
        fs::write(&orig, b"important-bytes").unwrap();
        fs::hard_link(&orig, &hard_alias).unwrap();

        let hard_self_move = crate::handle_value_with_policy(
            json!({
                "id": 4,
                "op": "file_copy",
                "src_root": src_root,
                "src_path": orig.to_string_lossy(),
                "dst_root": src_root,
                "dst_path": hard_alias.to_string_lossy(),
                "overwrite": true,
                "delete_source": true
            }),
            &cancel,
            Some(&policy),
        );
        assert_eq!(
            hard_self_move["ok"],
            json!(false),
            "源与目标指向同一硬链接物理文件时必须拒绝: {hard_self_move}"
        );
        assert_eq!(fs::read(&orig).unwrap(), b"important-bytes");
        let _ = fs::remove_file(&hard_alias);

        #[cfg(any(windows, target_os = "macos"))]
        {
            let case_self_move = crate::handle_value_with_policy(
                json!({
                    "id": 5,
                    "op": "file_copy",
                    "src_root": src_root,
                    "src_path": orig.to_string_lossy(),
                    "dst_root": src_root,
                    "dst_path": rw_src.join("alpha.BIN").to_string_lossy(),
                    "overwrite": true,
                    "delete_source": true
                }),
                &cancel,
                Some(&policy),
            );
            assert_eq!(case_self_move["ok"], json!(false));
            assert_eq!(fs::read(&orig).unwrap(), b"important-bytes");
        }

        // 4) 符号链接源路径拦截（未解引用 symlink_metadata 拒绝删除或读取符号链接本体）
        let sym_path = rw_src.join("sym_to_orig.bin");
        #[cfg(windows)]
        let sym_created = std::os::windows::fs::symlink_file(&orig, &sym_path).is_ok();
        #[cfg(unix)]
        let sym_created = std::os::unix::fs::symlink(&orig, &sym_path).is_ok();
        if sym_created {
            let sym_move = crate::handle_value_with_policy(
                json!({
                    "id": 6,
                    "op": "file_copy",
                    "src_root": src_root,
                    "src_path": sym_path.to_string_lossy(),
                    "dst_root": dst_root,
                    "dst_path": rw_dst.join("sym_dst.bin").to_string_lossy(),
                    "delete_source": true
                }),
                &cancel,
                Some(&policy),
            );
            assert_eq!(sym_move["ok"], json!(false), "符号链接源必须拒绝: {sym_move}");
            assert!(sym_path.symlink_metadata().is_ok());
            assert!(orig.exists());
            assert!(!rw_dst.join("sym_dst.bin").exists());

            let sym_pre = crate::handle_value_with_policy(
                json!({
                    "id": 7,
                    "op": "file_move_precheck",
                    "root": src_root,
                    "path": sym_path.to_string_lossy()
                }),
                &cancel,
                Some(&policy),
            );
            assert_eq!(sym_pre["ok"], json!(false));
        }

        // 5) 跨节点原语闭环：file_move_precheck -> 并发改写源文件 -> file_unlink_verified 识别 TOCTOU 指纹不匹配并拒绝删新文件
        let pre_ok = crate::handle_value_with_policy(
            json!({
                "id": 8,
                "op": "file_move_precheck",
                "root": src_root,
                "path": orig.to_string_lossy()
            }),
            &cancel,
            Some(&policy),
        );
        assert_eq!(pre_ok["ok"], json!(true), "常规文件预检应通过: {pre_ok}");
        let frozen_fp = pre_ok["fingerprint"].clone();

        // 模拟传输期间外部进程改写了 Alpha.bin（同步验证带旧指纹的流打开入口直接拒绝）
        fs::write(&orig, b"modified-after-precheck-payload!").unwrap();
        let frozen_fp_typed: SourceFileFingerprint =
            serde_json::from_value(frozen_fp.clone()).unwrap();
        let stream_toctou = open_verified_file_for_stream(
            &src_root,
            &orig.to_string_lossy(),
            Some(&policy),
            Some(&frozen_fp_typed),
        );
        assert!(stream_toctou.is_err(), "预检后开流前源文件已被修改时应拒绝开流");

        let unlink_mismatch = crate::handle_value_with_policy(
            json!({
                "id": 9,
                "op": "file_unlink_verified",
                "root": src_root,
                "path": orig.to_string_lossy(),
                "fingerprint": frozen_fp,
                "expected_bytes": 15
            }),
            &cancel,
            Some(&policy),
        );
        assert_eq!(unlink_mismatch["ok"], json!(false), "指纹变更必须拒绝删源: {unlink_mismatch}");
        assert_eq!(fs::read(&orig).unwrap(), b"modified-after-precheck-payload!");

        // 6) Windows 句柄占用部分失败诊断：目标写入与 SHA-256 校验完成并保留目标文件，返回含字节数、SHA-256 与删源失败原因的错误
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let locked_holder = OpenOptions::new()
                .read(true)
                .share_mode(0x0000_0001) // FILE_SHARE_READ only, blocks DELETE
                .open(&orig)
                .unwrap();
            let partial_dst = rw_dst.join("locked_partial/Alpha.bin");
            let partial_res = crate::handle_value_with_policy(
                json!({
                    "id": 99,
                    "op": "file_copy",
                    "src_root": src_root,
                    "src_path": orig.to_string_lossy(),
                    "dst_root": dst_root,
                    "dst_path": partial_dst.to_string_lossy(),
                    "overwrite": true,
                    "delete_source": true
                }),
                &cancel,
                Some(&policy),
            );
            drop(locked_holder);
            assert_eq!(partial_res["ok"], json!(false));
            let err_txt = partial_res["error"].as_str().unwrap();
            assert!(
                err_txt.contains("32 字节") && err_txt.contains("SHA-256:") && err_txt.contains("删除源文件失败"),
                "部分失败诊断应携带目标字节数、SHA-256 与未删除原因: {err_txt}"
            );
            assert_eq!(
                fs::read(&partial_dst).unwrap(),
                b"modified-after-precheck-payload!",
                "部分失败时必须保留已校验的目标文件"
            );
            assert!(orig.exists());
        }

        // 重新预检并在未变更情况下执行同节点移动成功：目标落盘且源文件已删除
        let move_ok = crate::handle_value_with_policy(
            json!({
                "id": 10,
                "op": "file_copy",
                "src_root": src_root,
                "src_path": orig.to_string_lossy(),
                "dst_root": dst_root,
                "dst_path": rw_dst.join("moved/Alpha.bin").to_string_lossy(),
                "overwrite": false,
                "delete_source": true
            }),
            &cancel,
            Some(&policy),
        );
        assert_eq!(move_ok["ok"], json!(true), "同节点校验后移动应成功: {move_ok}");
        assert!(!orig.exists(), "移动成功后源文件应删除");
        assert_eq!(
            fs::read(rw_dst.join("moved/Alpha.bin")).unwrap(),
            b"modified-after-precheck-payload!"
        );

        let _ = fs::remove_dir_all(&base);
    }
}
