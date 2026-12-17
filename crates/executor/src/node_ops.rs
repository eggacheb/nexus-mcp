//! 多节点扩展原语：统一路径授权策略（`CompiledPathPolicy`）、远程目录树枚举（`list_dir`）、
//! 同节点零内存流式对拷（`file_copy`）以及数据面 HTTP 流式直通管道的双道沙箱验根句柄。

use std::fs::{self, File};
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
    Containment, ReadTarget, classify, display_path, open_read_target, resolve_write_target,
};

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
                self.verify_access(src_root, src_path, false)
                    .and_then(|()| self.verify_access(dst_root, dst_path, true))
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
}

/// 同节点流式文件对拷（64 KiB 分块 + SHA-256 摘要 + `.part` 临时文件原子替换）。
pub(crate) fn run_file_copy(request: &FileCopyRequest, cancel: &AtomicBool) -> Value {
    let id = Some(request.id);
    let src_canonical = match open_read_target(&request.src_root, &request.src_path, id) {
        Ok(ReadTarget::File { canonical, .. }) => canonical,
        Ok(ReadTarget::Dir { rel_path, .. }) => {
            return error_response(id, format!("源路径是目录而非普通文件: {rel_path}"));
        }
        Err(resp) => return resp,
    };

    let dst_target = match resolve_write_target(&request.dst_root, &request.dst_path, id) {
        Ok(t) => t,
        Err(resp) => return resp,
    };

    if dst_target.lock_path == src_canonical {
        return error_response(id, "源文件与目标文件指向同一物理路径，无需复制");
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

    let mut src_file = match File::open(&src_canonical) {
        Ok(f) => f,
        Err(err) => return error_response(id, format!("打开源文件失败: {err}")),
    };

    let part_path = make_part_path(&dst_target.write_path);
    let mut part_file = match File::create(&part_path) {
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

    if let Err(err) = atomic_replace_file(&part_path, &dst_target.write_path) {
        let _ = fs::remove_file(&part_path);
        return error_response(id, format!("替换目标文件失败: {err}"));
    }

    let sha256_hex = format!("{:x}", hasher.finalize());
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
pub fn open_verified_file_for_stream(
    root: &str,
    path: &str,
    policy: Option<&CompiledPathPolicy>,
) -> Result<VerifiedReadStream, String> {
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
            },
            &AtomicBool::new(false),
        );
        assert_eq!(res_no_ow["ok"], json!(false));

        let _ = fs::remove_dir_all(&base);
    }
}
