use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::process::Command;

use crate::config::AppConfig;
use crate::log_store::LogStore;
use crate::oauth::now_ms;

pub const CLOUDFLARED_VERSION: &str = "2026.11.2";
pub const CLOUDFLARED_WIN_AMD64_URL: &str =
    "https://github.com/cloudflare/cloudflared/releases/download/2026.11.2/cloudflared-windows-amd64.exe";
pub const CLOUDFLARED_WIN_AMD64_SHA256: &str =
    "555b46c85582461d189cac30d14ad05480d612613801be9f110b8ce08c5b2113";
pub const CLOUDFLARED_DARWIN_ARM64_URL: &str =
    "https://github.com/cloudflare/cloudflared/releases/download/2026.11.2/cloudflared-darwin-arm64.tgz";
pub const CLOUDFLARED_DARWIN_ARM64_SHA256: &str =
    "8654fbdc9057f3e13e95f7892f417f8643113bee1b91ee2388fd0acb05210d55";

pub(super) const TAIL_LINES: usize = 8;
const TAIL_BYTES: u64 = 4096;

#[cfg(windows)]
pub(super) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub(super) fn configure_hidden_command(cmd: &mut Command) {
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = cmd;
}

pub(super) fn home_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(p) = std::env::var("USERPROFILE")
            && !p.trim().is_empty()
        {
            return PathBuf::from(p);
        }
    }
    if let Ok(p) = std::env::var("HOME")
        && !p.trim().is_empty()
    {
        return PathBuf::from(p);
    }
    PathBuf::from(".")
}

pub fn default_cloudflared_cache_dir() -> PathBuf {
    if let Ok(ov) = std::env::var("NEXUS_CLOUDFLARED_CACHE_DIR")
        && !ov.trim().is_empty()
    {
        return PathBuf::from(ov.trim());
    }
    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA")
            && !local.trim().is_empty()
        {
            return PathBuf::from(local).join("nexus-mcp").join("bin");
        }
        home_dir().join("AppData").join("Local").join("nexus-mcp").join("bin")
    }
    #[cfg(target_os = "macos")]
    {
        home_dir()
            .join("Library")
            .join("Application Support")
            .join("nexus-mcp")
            .join("bin")
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        home_dir()
            .join(".local")
            .join("share")
            .join("nexus-mcp")
            .join("bin")
    }
}

fn cloudflared_bin_name() -> &'static str {
    if cfg!(windows) {
        "cloudflared.exe"
    } else {
        "cloudflared"
    }
}

pub(super) fn resolve_cloudflared_binary(config: &AppConfig) -> Option<PathBuf> {
    if let Ok(ov) = std::env::var("NEXUS_QUICK_TUNNEL_EXE")
        && !ov.trim().is_empty()
    {
        let p = PathBuf::from(ov.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(ref tun) = config.tunnel
        && let Some(ref cfg_path) = tun.cloudflared_path
        && !cfg_path.trim().is_empty()
    {
        let p = PathBuf::from(cfg_path.trim());
        if p.is_file() {
            return Some(p);
        }
    }

    if std::env::var("NEXUS_CLOUDFLARED_SKIP_SYSTEM").ok().as_deref() != Some("1") {
        let mut candidates: Vec<PathBuf> = Vec::new();
        #[cfg(windows)]
        {
            let pf86 = std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into());
            let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
            candidates.push(PathBuf::from(pf86).join("cloudflared").join(cloudflared_bin_name()));
            candidates.push(PathBuf::from(pf).join("cloudflared").join(cloudflared_bin_name()));
        }
        #[cfg(target_os = "macos")]
        {
            candidates.push(PathBuf::from("/opt/homebrew/bin/cloudflared"));
            candidates.push(PathBuf::from("/usr/local/bin/cloudflared"));
        }
        if let Some(path_os) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_os) {
                if !dir.as_os_str().is_empty() {
                    candidates.push(dir.join(cloudflared_bin_name()));
                }
            }
        }
        for c in candidates {
            if c.is_file() {
                return Some(c);
            }
        }
    }

    let cached = default_cloudflared_cache_dir().join(cloudflared_bin_name());
    if cached.is_file() {
        return Some(cached);
    }
    None
}

pub(super) async fn download_cloudflared(logs: &LogStore) -> Result<PathBuf, String> {
    let custom_url = std::env::var("NEXUS_CLOUDFLARED_DOWNLOAD_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if cfg!(target_os = "macos") && std::env::consts::ARCH != "aarch64" && custom_url.is_none() {
        return Err(format!(
            "内置按需下载仅提供 macOS Apple Silicon (arm64) 版 cloudflared（当前架构：{}）；请先通过 brew install cloudflared 安装。",
            std::env::consts::ARCH
        ));
    }
    if !cfg!(windows) && !cfg!(target_os = "macos") && custom_url.is_none() {
        return Err("Linux 环境请先安装 cloudflared（或放到 PATH 中）后再开启临时隧道".to_string());
    }

    let (default_url, default_sha) = if cfg!(target_os = "macos") {
        (CLOUDFLARED_DARWIN_ARM64_URL, CLOUDFLARED_DARWIN_ARM64_SHA256)
    } else {
        (CLOUDFLARED_WIN_AMD64_URL, CLOUDFLARED_WIN_AMD64_SHA256)
    };
    let url = custom_url.unwrap_or_else(|| default_url.to_string());
    let expected_sha = std::env::var("NEXUS_CLOUDFLARED_SHA256")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_sha.to_string());

    let target = default_cloudflared_cache_dir().join(cloudflared_bin_name());
    let Some(dir) = target.parent() else {
        return Err("无法解析 cloudflared 缓存目录".to_string());
    };
    fs::create_dir_all(dir).map_err(|e| format!("创建 cloudflared 缓存目录失败: {e}"))?;

    logs.info(
        "quick_tunnel.download_start",
        &[("version", json!(CLOUDFLARED_VERSION))],
    );

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| format!("构建下载客户端失败: {e}"))?;
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("下载 cloudflared 失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("下载 cloudflared 失败：HTTP {}", resp.status().as_u16()));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("读取 cloudflared 下载流失败: {e}"))?;

    let is_tgz = url.ends_with(".tgz") || url.ends_with(".tar.gz");
    if is_tgz {
        let tmp_dir = dir.join(format!(".cloudflared-extract-{}-{}", std::process::id(), now_ms()));
        fs::create_dir_all(&tmp_dir).map_err(|e| format!("创建临时解压目录失败: {e}"))?;
        let archive = tmp_dir.join("cloudflared.tgz");
        let res: Result<PathBuf, String> = async {
            fs::write(&archive, &bytes).map_err(|e| format!("写入临时归档失败: {e}"))?;
            let mut cmd = Command::new("tar");
            cmd.args([
                "-xzf",
                &archive.to_string_lossy(),
                "-C",
                &tmp_dir.to_string_lossy(),
                "cloudflared",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
            configure_hidden_command(&mut cmd);
            let out = tokio::time::timeout(Duration::from_secs(60), cmd.output())
                .await
                .map_err(|_| "解压 cloudflared 超时".to_string())?
                .map_err(|e| format!("调用 tar 解压失败: {e}"))?;
            if !out.status.success() {
                let err_txt = String::from_utf8_lossy(&out.stderr);
                return Err(format!("解压 cloudflared 失败: {}", err_txt.trim()));
            }
            let extracted = tmp_dir.join("cloudflared");
            let bin_bytes = fs::read(&extracted).map_err(|e| format!("读取解压产物失败: {e}"))?;
            let mut hasher = Sha256::new();
            hasher.update(&bin_bytes);
            let actual_sha = format!("{:x}", hasher.finalize());
            if actual_sha != expected_sha {
                return Err(format!(
                    "cloudflared 校验和不符（期望 {}…，实际 {}…），已拒绝落盘",
                    &expected_sha[..expected_sha.len().min(12)],
                    &actual_sha[..actual_sha.len().min(12)]
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&extracted, fs::Permissions::from_mode(0o755));
            }
            fs::rename(&extracted, &target).map_err(|e| format!("落盘 cloudflared 失败: {e}"))?;
            logs.info("quick_tunnel.download_ok", &[("bytes", json!(bin_bytes.len()))]);
            Ok(target.clone())
        }
        .await;
        let _ = fs::remove_dir_all(&tmp_dir);
        return res;
    }

    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let actual_sha = format!("{:x}", hasher.finalize());
    if actual_sha != expected_sha {
        return Err(format!(
            "cloudflared 校验和不符（期望 {}…，实际 {}…），已拒绝落盘",
            &expected_sha[..expected_sha.len().min(12)],
            &actual_sha[..actual_sha.len().min(12)]
        ));
    }

    let tmp_path = dir.join(format!(
        ".cloudflared.tmp.{}.{}",
        std::process::id(),
        now_ms()
    ));
    fs::write(&tmp_path, &bytes).map_err(|e| format!("写入 cloudflared 临时文件失败: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o755));
    }
    if let Err(e) = fs::rename(&tmp_path, &target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("原子落盘 cloudflared 失败: {e}"));
    }
    logs.info("quick_tunnel.download_ok", &[("bytes", json!(bytes.len()))]);
    Ok(target)
}

pub(super) fn read_logfile_tail(path: &Path) -> Vec<String> {
    let Ok(meta) = fs::metadata(path) else {
        return Vec::new();
    };
    let size = meta.len();
    if size == 0 {
        return Vec::new();
    }
    let start = size.saturating_sub(TAIL_BYTES);
    let Ok(mut file) = fs::File::open(path) else {
        return Vec::new();
    };
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let lines: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    let skip = lines.len().saturating_sub(TAIL_LINES);
    lines.into_iter().skip(skip).collect()
}

pub(super) async fn is_external_cloudflared_running() -> bool {
    if std::env::var("NEXUS_TUNNEL_EXTERNAL")
        .ok()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("off"))
    {
        return false;
    }
    #[cfg(windows)]
    {
        let mut cmd = Command::new("tasklist");
        cmd.args([
            "/FI",
            "IMAGENAME eq cloudflared.exe",
            "/FO",
            "CSV",
            "/NH",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
        configure_hidden_command(&mut cmd);
        if let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(3), cmd.output()).await {
            return String::from_utf8_lossy(&out.stdout)
                .to_ascii_lowercase()
                .contains("cloudflared.exe");
        }
        false
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("pgrep");
        cmd.args(["-x", "cloudflared"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(3), cmd.output()).await {
            return out.status.success() && !String::from_utf8_lossy(&out.stdout).trim().is_empty();
        }
        false
    }
}
