//! 客户端节点零门槛自托管分发与局域网 UDP 自动发现应答器（`node_dist`）：
//!
//! 1. `GET /node/install.ps1`：Windows PowerShell 一行全自动拉取、SHA-256 校验、配对并注册无黑框开机自启；
//! 2. `GET /node/install.sh`：macOS / Linux 一行全自动拉取、配对并注册 LaunchAgents / systemd 用户守护服务；
//! 3. `GET /node/bin`：主控自托管分发 `nexus-node` 原生二进制（支持同构直出与 `<data_dir>/node-dist/` 跨平台预置包）；
//! 4. UDP `:8789` 局域网广播发现应答：让局域网电脑双击 `nexus-node` 即可零输入自动找到主控并发起敲门。
//!
//! 安全边界：公网请求必须携带有效未过期的 `?code=nxp1_...` 一次性配对码，否则一律返回隐身 404！

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::Response;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tokio_util::io::ReaderStream;

use crate::config::VERSION;
use crate::ingress::{is_lan_direct_request, is_rfc1918_or_loopback_ip};
use crate::node_hub::NodeHub;
use crate::oauth::stealth_404_response;

pub const DISCOVERY_PORT: u16 = 8789;
const DISCOVERY_REQ_MAGIC: &[u8] = b"NEXUS_NODE_DISCOVER_V1";
const DISCOVERY_RES_MAGIC: &str = "NEXUS_HUB_HERE_V1";

/// 启动局域网 UDP 自动发现应答协程（最佳努力绑定 `0.0.0.0:8789`，端口占用时静默跳过不影响主服务）。
pub fn spawn_lan_discovery_responder(
    mcp_port: Arc<AtomicU16>,
    mut stop_rx: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        let Ok(sock) = UdpSocket::bind(("0.0.0.0", DISCOVERY_PORT)).await else {
            return;
        };
        let mut buf = [0u8; 512];
        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                recv = sock.recv_from(&mut buf) => {
                    let Ok((n, peer)) = recv else {
                        continue;
                    };
                    if !is_rfc1918_or_loopback_ip(peer.ip()) {
                        continue;
                    }
                    if &buf[..n] != DISCOVERY_REQ_MAGIC {
                        continue;
                    }
                    let port = mcp_port.load(Ordering::Relaxed);
                    if port == 0 {
                        continue;
                    }
                    let payload = serde_json::to_vec(&json!({
                        "magic": DISCOVERY_RES_MAGIC,
                        "port": port,
                        "version": VERSION,
                    }))
                    .unwrap_or_default();
                    let _ = sock.send_to(&payload, peer).await;
                }
            }
        }
    });
}

fn normalize_os_tag(raw: Option<&str>) -> &'static str {
    match raw.unwrap_or(std::env::consts::OS).trim().to_ascii_lowercase().as_str() {
        "windows" | "win32" | "win" => "windows",
        "macos" | "darwin" | "mac" | "osx" => "macos",
        "linux" => "linux",
        _ => std::env::consts::OS,
    }
}

fn normalize_arch_tag(raw: Option<&str>) -> &'static str {
    match raw.unwrap_or(std::env::consts::ARCH).trim().to_ascii_lowercase().as_str() {
        "x86_64" | "amd64" | "x64" => "x86_64",
        "aarch64" | "arm64" => "aarch64",
        _ => std::env::consts::ARCH,
    }
}

fn parse_query_map(query: Option<&str>) -> Vec<(String, String)> {
    let Some(q) = query else {
        return Vec::new();
    };
    url::form_urlencoded::parse(q.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn get_q<'a>(items: &'a [(String, String)], key: &str) -> Option<&'a str> {
    items
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.trim())
        .filter(|s| !s.is_empty())
}

fn resolve_exact_node_binary_path(data_dir: &Path, target_os: &str, target_arch: &str) -> Option<PathBuf> {
    let ext = if target_os == "windows" { ".exe" } else { "" };
    let dist_name = format!("nexus-node-{target_os}-{target_arch}{ext}");

    // 1. 优先查找 <data_dir>/node-dist/ 与 <exe_dir>/node-dist/（支持跨系统分发 Windows/macOS/Linux 客户端）
    let data_dist = data_dir.join("node-dist").join(&dist_name);
    if data_dist.is_file() {
        return Some(data_dist);
    }
    let cur_exe_opt = std::env::current_exe().ok();
    if let Some(exe_dir) = cur_exe_opt.as_deref().and_then(Path::parent) {
        let exe_dist = exe_dir.join("node-dist").join(&dist_name);
        if exe_dist.is_file() {
            return Some(exe_dist);
        }
    }

    // 2. 同构平台：优先取主控目录或数据目录的独立轻量 nexus-node(.exe)，其次回退到主控自身二进制
    if target_os == std::env::consts::OS && target_arch == std::env::consts::ARCH {
        let data_node = data_dir.join(format!("nexus-node{ext}"));
        if data_node.is_file() {
            return Some(data_node);
        }
        if let Some(cur_exe) = cur_exe_opt {
            if let Some(dir) = cur_exe.parent() {
                let sibling_node = dir.join(format!("nexus-node{ext}"));
                if sibling_node.is_file() {
                    return Some(sibling_node);
                }
            }
            if cur_exe.is_file() {
                return Some(cur_exe);
            }
        }
    }
    None
}

fn resolve_node_binary_path(data_dir: &Path, target_os: &str, target_arch: &str) -> Option<PathBuf> {
    if let Some(exact) = resolve_exact_node_binary_path(data_dir, target_os, target_arch) {
        return Some(exact);
    }
    // Windows 11 ARM64 原生支持经 Prism 运行 x64 二进制；当主控未单独预置 windows-aarch64 包时自动回退到 windows-x86_64
    if target_os == "windows" && target_arch == "aarch64" {
        return resolve_exact_node_binary_path(data_dir, "windows", "x86_64");
    }
    None
}

async fn compute_file_sha256(path: &Path) -> Result<(u64, String), String> {
    let mut f = tokio::fs::File::open(path)
        .await
        .map_err(|e| format!("打开节点安装包失败: {e}"))?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f
            .read(&mut buf)
            .await
            .map_err(|e| format!("读取节点安装包失败: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, format!("{:x}", hasher.finalize())))
}

fn text_response(status: StatusCode, content_type: &'static str, body: String) -> Response {
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = status;
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

/// 严格清洗并规范化将嵌入安装脚本的 `hub_base_url`：
/// 仅允许 `http` / `https`、无内嵌账号密码与查询串、纯 ASCII 安全主机名与路径，彻底阻断任何引号/反引号/`$`/Unicode 花引号注入。
pub fn sanitize_hub_base_url(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    let host = parsed.host_str()?;
    if host.is_empty()
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '[' | ']' | '-'))
    {
        return None;
    }
    let raw_path = parsed.path().trim_end_matches('/');
    let clean_path = raw_path
        .strip_suffix("/mcp")
        .unwrap_or(raw_path)
        .trim_end_matches('/');
    if !clean_path
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-'))
    {
        return None;
    }
    let authority = match parsed.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    };
    Some(format!("{}://{}{}", parsed.scheme(), authority, clean_path))
}

fn escape_ps_single_quoted(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 8);
    for ch in raw.chars() {
        if matches!(ch, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(ch);
            out.push(ch);
        } else {
            out.push(ch);
        }
    }
    out
}

pub fn build_powershell_install_script(hub_base_url: &str, code: Option<&str>) -> String {
    let clean_hub = sanitize_hub_base_url(hub_base_url)
        .unwrap_or_else(|| "http://127.0.0.1:8787".to_string());
    let safe_hub = escape_ps_single_quoted(&clean_hub);
    let code_qs = match code {
        Some(c) => escape_ps_single_quoted(&format!(
            "&code={}",
            url::form_urlencoded::byte_serialize(c.as_bytes()).collect::<String>()
        )),
        None => String::new(),
    };
    let run_args = match code {
        Some(c) => {
            let safe_c = escape_ps_single_quoted(c);
            format!("@('--install', '--pair', '{safe_c}')")
        }
        None => {
            format!("@('--install', '--knock', '{safe_hub}')")
        }
    };

    format!(
        r#"$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
try {{
  [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
}} catch {{}}
$isArm64 = ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') -or ($env:PROCESSOR_ARCHITEW6432 -eq 'ARM64')
$arch = if ($isArm64) {{ 'aarch64' }} else {{ 'x86_64' }}
$dir = Join-Path $env:LOCALAPPDATA 'nexus-mcp-node'
New-Item -ItemType Directory -Force -Path $dir | Out-Null
$tmp = Join-Path $dir ("nexus-node.download." + $PID + ".exe")
$exe = Join-Path $dir 'nexus-node.exe'
$binUrl = '{safe_hub}/node/bin?os=windows&arch=' + $arch + '{code_qs}'

Write-Host '[1/3] 正在从主控拉取纯 Rust 节点客户端…' -ForegroundColor Cyan
try {{
  $resp = Invoke-WebRequest -Uri $binUrl -OutFile $tmp -PassThru -UseBasicParsing
}} catch {{
  Remove-Item -Force $tmp -ErrorAction SilentlyContinue
  $detail = ''
  if ($_.ErrorDetails -and $_.ErrorDetails.Message) {{
    $detail = $_.ErrorDetails.Message.Trim()
  }} elseif ($_.Exception.Response) {{
    try {{
      $sr = New-Object System.IO.StreamReader($_.Exception.Response.GetResponseStream(), [System.Text.Encoding]::UTF8)
      $detail = $sr.ReadToEnd().Trim()
      $sr.Close()
    }} catch {{}}
  }}
  if ($detail) {{ throw "拉取客户端失败：$detail" }}
  throw
}}
$expectedSha = $resp.Headers['X-Nexus-Sha256']
if ($expectedSha -is [array]) {{ $expectedSha = $expectedSha[0] }}
if ([string]::IsNullOrWhiteSpace($expectedSha)) {{
  Remove-Item -Force $tmp -ErrorAction SilentlyContinue
  throw '缺少 X-Nexus-Sha256 校验头，出于安全策略已中止安装'
}}
$actualSha = (Get-FileHash -Algorithm SHA256 -Path $tmp).Hash.ToLowerInvariant()
if ($actualSha -ne $expectedSha.Trim().ToLowerInvariant()) {{
  Remove-Item -Force $tmp -ErrorAction SilentlyContinue
  throw "SHA-256 完整性校验失败（期望 $expectedSha，实际 $actualSha）"
}}

Write-Host '[2/3] 正在部署本地常驻程序…' -ForegroundColor Cyan
$pidFile = Join-Path $dir 'node.pid'
if (Test-Path $pidFile) {{
  $rawPid = Get-Content $pidFile -ErrorAction SilentlyContinue | Select-Object -First 1
  $oldPid = if ($null -ne $rawPid) {{ "$rawPid".Trim() }} else {{ '' }}
  if ($oldPid -match '^\d+$') {{
    $proc = Get-Process -Id ([int]$oldPid) -ErrorAction SilentlyContinue
    if ($proc -and ($proc.ProcessName -eq 'nexus-node' -or $proc.ProcessName -eq 'nexus-server')) {{
      Stop-Process -Id ([int]$oldPid) -Force -ErrorAction SilentlyContinue
      Start-Sleep -Milliseconds 300
    }}
  }}
}}
try {{
  Get-Process -Name 'nexus-node' -ErrorAction SilentlyContinue | Where-Object {{ $_.Path -eq $exe }} | ForEach-Object {{
    Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue
  }}
  Start-Sleep -Milliseconds 200
}} catch {{}}
$moved = $false
for ($i = 0; $i -lt 8; $i++) {{
  try {{
    Move-Item -Force -Path $tmp -Destination $exe
    $moved = $true
    break
  }} catch {{
    if ($i -eq 7) {{
      Remove-Item -Force $tmp -ErrorAction SilentlyContinue
      throw
    }}
    Start-Sleep -Milliseconds 250
  }}
}}
if (-not $moved) {{ throw "替换 $exe 失败" }}

Write-Host '[3/3] 正在完成配对并注册无黑框后台常驻服务…' -ForegroundColor Cyan
$nodeArgs = {run_args}
& $exe @nodeArgs
if ($LASTEXITCODE -ne 0) {{ throw "节点配对或安装失败（退出码 $LASTEXITCODE）" }}
Write-Host '✓ Nexus MCP 节点已接入并在后台静默运行（支持开机自启）！' -ForegroundColor Green
"#
    )
}

pub fn build_posix_install_script(hub_base_url: &str, code: Option<&str>) -> String {
    let clean_hub = sanitize_hub_base_url(hub_base_url)
        .unwrap_or_else(|| "http://127.0.0.1:8787".to_string());
    let safe_hub = clean_hub.replace('\'', "'\\''");
    let code_qs = match code {
        Some(c) => format!(
            "&code={}",
            url::form_urlencoded::byte_serialize(c.as_bytes()).collect::<String>()
        )
        .replace('\'', "'\\''"),
        None => String::new(),
    };
    let invoke_tail = match code {
        Some(c) => {
            let safe_c = c.replace('\'', "'\\''");
            format!("--install --pair '{safe_c}'")
        }
        None => {
            format!("--install --knock '{safe_hub}'")
        }
    };

    format!(
        r#"#!/bin/sh
set -eu

RAW_OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
case "$RAW_OS" in
  darwin*) OS="macos" ;;
  linux*)  OS="linux" ;;
  *) echo "暂不支持的系统: $RAW_OS" >&2; exit 1 ;;
esac

RAW_ARCH="$(uname -m)"
case "$RAW_ARCH" in
  x86_64|amd64) ARCH="x86_64" ;;
  arm64|aarch64) ARCH="aarch64" ;;
  *) echo "暂不支持的架构: $RAW_ARCH" >&2; exit 1 ;;
esac
# Apple Silicon Mac 若运行在 Rosetta 2 终端中，uname -m 会回报 x86_64，需纠正为原生 arm64 (aarch64)
if [ "$OS" = "macos" ] && [ "$ARCH" = "x86_64" ]; then
  if [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = "1" ]; then
    ARCH="aarch64"
  fi
fi

if [ "$OS" = "macos" ]; then
  INSTALL_DIR="$HOME/Library/Application Support/nexus-mcp-node"
else
  INSTALL_DIR="$HOME/.local/share/nexus-mcp-node"
fi
mkdir -p "$INSTALL_DIR"
TMP_BIN="$INSTALL_DIR/nexus-node.tmp.$$"
HDR_TMP="$INSTALL_DIR/nexus-node.hdr.$$"
TARGET_BIN="$INSTALL_DIR/nexus-node"
trap 'rm -f "$TMP_BIN" "$HDR_TMP"' EXIT

BIN_URL='{safe_hub}/node/bin?os='"$OS"'&arch='"$ARCH"'{code_qs}'
echo "[1/3] 正在从主控拉取纯 Rust 节点客户端 ($OS/$ARCH)…"
curl -fsSL -D "$HDR_TMP" "$BIN_URL" -o "$TMP_BIN"

EXPECTED_SHA="$(awk 'tolower($1)=="x-nexus-sha256:" {{gsub(/\r/,"",$2); print tolower($2)}}' "$HDR_TMP" | tail -n 1)"
if [ -z "$EXPECTED_SHA" ]; then
  echo "缺少 X-Nexus-Sha256 校验头，出于安全策略已中止安装" >&2
  exit 1
fi
if command -v sha256sum >/dev/null 2>&1; then
  ACTUAL_SHA="$(sha256sum "$TMP_BIN" | awk '{{print tolower($1)}}')"
elif command -v shasum >/dev/null 2>&1; then
  ACTUAL_SHA="$(shasum -a 256 "$TMP_BIN" | awk '{{print tolower($1)}}')"
else
  echo "未找到 sha256sum 或 shasum，无法校验二进制完整性，已中止安装" >&2
  exit 1
fi
if [ "$ACTUAL_SHA" != "$EXPECTED_SHA" ]; then
  echo "SHA-256 校验失败: 期望 $EXPECTED_SHA, 实际 $ACTUAL_SHA" >&2
  exit 1
fi

chmod 755 "$TMP_BIN"
mv -f "$TMP_BIN" "$TARGET_BIN"

echo "[2/3] 正在完成配对并注册后台常驻服务…"
"$TARGET_BIN" {invoke_tail}
echo "[3/3] ✓ Nexus MCP 节点已接入并在后台常驻运行！"
"#
    )
}

fn resolve_script_hub_base_url(
    code_opt: Option<&str>,
    is_lan: bool,
    headers: &HeaderMap,
    fallback_hub_base_url: &str,
) -> String {
    if let Some(code) = code_opt
        && let Ok(decoded) = nexus_executor::wire::decode_pair_code(code)
        && let Some(clean) = sanitize_hub_base_url(&decoded.u)
    {
        return clean;
    }
    if is_lan
        && let Some(raw_host) = headers.get(header::HOST).and_then(|v| v.to_str().ok())
        && let Some(clean) = sanitize_hub_base_url(&format!("http://{}", raw_host.trim()))
    {
        return clean;
    }
    sanitize_hub_base_url(fallback_hub_base_url)
        .unwrap_or_else(|| "http://127.0.0.1:8787".to_string())
}

#[allow(clippy::too_many_arguments)]
pub async fn handle_node_dist_request(
    pathname: &str,
    query: Option<&str>,
    remote_addr: Option<SocketAddr>,
    headers: &HeaderMap,
    hub_base_url: &str,
    data_dir: &Path,
    node_hub: &NodeHub,
) -> Response {
    let q_items = parse_query_map(query);
    let code_opt = get_q(&q_items, "code");
    let is_lan = is_lan_direct_request(remote_addr, headers);
    let has_valid_code = code_opt.is_some_and(|c| node_hub.has_valid_pair_code(c));

    // 公网访问无合法有效配对码时，一律返回零指纹隐身 404！
    if !is_lan && !has_valid_code {
        return stealth_404_response();
    }
    // 即使在局域网，若显式带了已过期/错误的 code 也明确报错提示用户刷新配对码
    if is_lan && code_opt.is_some() && !has_valid_code {
        return text_response(
            StatusCode::UNAUTHORIZED,
            "text/plain; charset=utf-8",
            "配对码无效或已过期，请在主控面板重新点击「刷新配对码」获取最新命令。\n".to_string(),
        );
    }

    let script_hub_base = resolve_script_hub_base_url(code_opt, is_lan, headers, hub_base_url);

    match pathname {
        "/node/install.ps1" => {
            let script = build_powershell_install_script(&script_hub_base, code_opt);
            text_response(StatusCode::OK, "text/plain; charset=utf-8", script)
        }
        "/node/install.sh" => {
            let script = build_posix_install_script(&script_hub_base, code_opt);
            text_response(StatusCode::OK, "text/x-shellscript; charset=utf-8", script)
        }
        "/node/bin" => {
            let target_os = normalize_os_tag(get_q(&q_items, "os"));
            let target_arch = normalize_arch_tag(get_q(&q_items, "arch"));
            let Some(bin_path) = resolve_node_binary_path(data_dir, target_os, target_arch) else {
                let ext = if target_os == "windows" { ".exe" } else { "" };
                let msg = format!(
                    "主控当前运行于 {}/{}，尚未预置目标平台 {}/{} 的客户端包（可将编译好的 nexus-node-{}-{}{} 放入主控 node-dist 目录以开启跨系统自动分发）。\n",
                    std::env::consts::OS,
                    std::env::consts::ARCH,
                    target_os,
                    target_arch,
                    target_os,
                    target_arch,
                    ext
                );
                return text_response(StatusCode::NOT_FOUND, "text/plain; charset=utf-8", msg);
            };

            let Ok((size, sha256)) = compute_file_sha256(&bin_path).await else {
                return text_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "text/plain; charset=utf-8",
                    "读取客户端二进制并计算校验和失败\n".to_string(),
                );
            };
            let Ok(file) = tokio::fs::File::open(&bin_path).await else {
                return text_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "text/plain; charset=utf-8",
                    "打开客户端二进制失败\n".to_string(),
                );
            };

            let dl_name = if target_os == "windows" {
                "nexus-node.exe"
            } else {
                "nexus-node"
            };
            let stream = ReaderStream::with_capacity(file, 64 * 1024);
            let mut resp = Response::new(Body::from_stream(stream));
            *resp.status_mut() = StatusCode::OK;
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            );
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            if let Ok(cd) = HeaderValue::from_str(&format!("attachment; filename=\"{dl_name}\"")) {
                resp.headers_mut().insert(header::CONTENT_DISPOSITION, cd);
            }
            if let Ok(cl) = HeaderValue::from_str(&size.to_string()) {
                resp.headers_mut().insert(header::CONTENT_LENGTH, cl);
            }
            if let Ok(sh) = HeaderValue::from_str(&sha256) {
                resp.headers_mut()
                    .insert(HeaderName::from_static("x-nexus-sha256"), sh);
            }
            resp
        }
        _ => stealth_404_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_hub_base_url_blocks_shell_injection_and_strips_mcp_suffix() {
        assert_eq!(
            sanitize_hub_base_url("https://hub.example.com:8443/mcp/"),
            Some("https://hub.example.com:8443".to_string())
        );
        assert_eq!(
            sanitize_hub_base_url("http://192.168.1.25:8787/"),
            Some("http://192.168.1.25:8787".to_string())
        );
        assert!(sanitize_hub_base_url("http://evil.com'; calc.exe #").is_none());
        assert!(sanitize_hub_base_url("http://evil.com/$(whoami)").is_none());
        assert!(sanitize_hub_base_url("http://user:pass@192.168.1.25:8787").is_none());
        assert!(sanitize_hub_base_url("javascript:alert(1)").is_none());
    }

    #[test]
    fn lan_zero_code_install_uses_lan_host_instead_of_public_tunnel() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("192.168.1.10:8787"));
        let resolved = resolve_script_hub_base_url(
            None,
            true,
            &headers,
            "https://random-quick.trycloudflare.com",
        );
        assert_eq!(resolved, "http://192.168.1.10:8787");
        let ps1 = build_powershell_install_script(&resolved, None);
        assert!(ps1.contains("http://192.168.1.10:8787/node/bin"));
        assert!(!ps1.contains("trycloudflare.com"));
        assert!(ps1.contains("PROCESSOR_ARCHITEW6432"));
        assert!(ps1.contains("$ProgressPreference = 'SilentlyContinue'"));
        assert!(ps1.contains("$null -ne $rawPid"));
    }

    #[test]
    fn posix_install_script_corrects_macos_rosetta_to_aarch64() {
        let sh = build_posix_install_script("https://hub.example.com", None);
        assert!(sh.contains("sysctl.proc_translated"));
        assert!(sh.contains("ARCH=\"aarch64\""));
    }

    #[test]
    fn resolve_node_binary_windows_arm64_falls_back_to_x64_only() {
        let tmp = std::env::temp_dir().join(format!(
            "nexus-node-dist-test-{}-{}",
            std::process::id(),
            crate::oauth::now_ms()
        ));
        let dist_dir = tmp.join("node-dist");
        std::fs::create_dir_all(&dist_dir).unwrap();
        let win_x64 = dist_dir.join("nexus-node-windows-x86_64.exe");
        let mac_arm64 = dist_dir.join("nexus-node-macos-aarch64");
        std::fs::write(&win_x64, b"win-x64").unwrap();
        std::fs::write(&mac_arm64, b"mac-arm64").unwrap();

        assert_eq!(
            resolve_node_binary_path(&tmp, "windows", "aarch64"),
            Some(win_x64.clone())
        );
        assert_eq!(
            resolve_node_binary_path(&tmp, "macos", "aarch64"),
            Some(mac_arm64)
        );
        assert_eq!(resolve_node_binary_path(&tmp, "macos", "x86_64"), None);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
