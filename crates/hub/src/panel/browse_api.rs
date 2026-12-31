use std::path::Path;
#[cfg(any(windows, target_os = "macos"))]
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(any(windows, target_os = "macos"))]
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};
#[cfg(any(windows, target_os = "macos"))]
use tokio::process::Command;

use crate::config::save_config_to_path;

use super::PanelDeps;
use super::guards::{panel_json, parse_write_json, reject_if_remote, validate_safe_directory_path};

static NATIVE_PICKER_ACTIVE: AtomicBool = AtomicBool::new(false);

struct PickerSingleFlightGuard;

impl PickerSingleFlightGuard {
    fn try_acquire() -> Option<Self> {
        NATIVE_PICKER_ACTIVE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for PickerSingleFlightGuard {
    fn drop(&mut self) {
        NATIVE_PICKER_ACTIVE.store(false, Ordering::Release);
    }
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const DEFAULT_BROWSE_TITLE: &str = "选择文件夹";

fn normalize_browse_title(raw: Option<&str>) -> String {
    let cleaned = raw
        .unwrap_or("")
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>();
    let normalized = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        DEFAULT_BROWSE_TITLE.to_string()
    } else {
        normalized
    }
}

#[cfg(windows)]
fn build_windows_folder_dialog_script() -> String {
    [
        "[Console]::OutputEncoding = [Text.Encoding]::UTF8",
        "Add-Type -AssemblyName System.Windows.Forms",
        "Add-Type -TypeDefinition @'",
        "using System;",
        "using System.Runtime.InteropServices;",
        "using System.Windows.Forms;",
        "public static class NexusWin32 {",
        "  [DllImport(\"user32.dll\")]",
        "  public static extern IntPtr GetForegroundWindow();",
        "}",
        "public class NexusOwner : IWin32Window {",
        "  private readonly IntPtr handle;",
        "  public NexusOwner(IntPtr h) { handle = h; }",
        "  public IntPtr Handle { get { return handle; } }",
        "}",
        "'@ -ReferencedAssemblies System.Windows.Forms",
        "$dialog = New-Object System.Windows.Forms.FolderBrowserDialog",
        "$dialog.Description = if ($env:NEXUS_BROWSE_TITLE) { $env:NEXUS_BROWSE_TITLE } else { \"选择文件夹\" }",
        "if ($env:NEXUS_BROWSE_INITIAL) { $dialog.SelectedPath = $env:NEXUS_BROWSE_INITIAL }",
        "$dialog.ShowNewFolderButton = $true",
        "$owner = [NexusWin32]::GetForegroundWindow()",
        "if ($owner -ne [IntPtr]::Zero) {",
        "  $result = $dialog.ShowDialog([NexusOwner]::new($owner))",
        "} else {",
        "  $result = $dialog.ShowDialog()",
        "}",
        "if ($result -eq [System.Windows.Forms.DialogResult]::OK) { Write-Output $dialog.SelectedPath }",
    ]
    .join("\n")
}

async fn pick_folder_for_platform(initial: &str, title: &str) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        let mut args: Vec<String> = vec![
            "-e".into(),
            "on run argv".into(),
            "-e".into(),
            "set promptText to item 1 of argv".into(),
            "-e".into(),
            "if (count of argv) > 1 then".into(),
            "-e".into(),
            "  try".into(),
            "-e".into(),
            "    return POSIX path of (choose folder with prompt promptText default location POSIX file (item 2 of argv))".into(),
            "-e".into(),
            "  on error number -128".into(),
            "-e".into(),
            "    error number -128".into(),
            "-e".into(),
            "  on error".into(),
            "-e".into(),
            "    return POSIX path of (choose folder with prompt promptText)".into(),
            "-e".into(),
            "  end try".into(),
            "-e".into(),
            "else".into(),
            "-e".into(),
            "  return POSIX path of (choose folder with prompt promptText)".into(),
            "-e".into(),
            "end if".into(),
            "-e".into(),
            "end run".into(),
            "--".into(),
            title.to_string(),
        ];
        if initial.starts_with('/') {
            args.push(initial.to_string());
        }
        let child = Command::new("osascript")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| e.to_string())?;
        let out = tokio::time::timeout(Duration::from_secs(180), child.wait_with_output())
            .await
            .map_err(|_| "目录选择框等待超时".to_string())?
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return Ok(if s.len() > 1 {
                s.trim_end_matches('/').to_string()
            } else {
                s
            });
        }
        let err_txt = String::from_utf8_lossy(&out.stderr);
        if err_txt.contains("-128") || err_txt.to_ascii_lowercase().contains("user cancel") {
            return Ok(String::new());
        }
        return Err(err_txt.trim().to_string());
    }

    #[cfg(windows)]
    {
        let win_initial = initial.replace('/', "\\");
        let script = build_windows_folder_dialog_script();

        let args = [
            "-NoProfile",
            "-STA",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &script,
        ];
        let mut last_err: Option<String> = None;
        for prog in ["pwsh.exe", "powershell.exe"] {
            let mut cmd = Command::new(prog);
            cmd.args(args)
                .env("NEXUS_BROWSE_INITIAL", &win_initial)
                .env("NEXUS_BROWSE_TITLE", title)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .creation_flags(CREATE_NO_WINDOW);
            match cmd.spawn() {
                Ok(child) => {
                    let out = tokio::time::timeout(Duration::from_secs(180), child.wait_with_output())
                        .await
                        .map_err(|_| "系统文件夹选择框等待超时".to_string())?
                        .map_err(|e| e.to_string())?;
                    if out.status.success() {
                        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_string());
                    }
                    let err_txt = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    last_err = Some(if err_txt.is_empty() {
                        format!("{prog} 退出码 {:?}", out.status.code())
                    } else {
                        err_txt
                    });
                    continue;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    last_err = Some(e.to_string());
                    continue;
                }
            }
        }
        Err(last_err.unwrap_or_else(|| "未找到 pwsh.exe 或 powershell.exe".to_string()))
    }

    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = (initial, title);
        Err("当前无头环境不支持原生弹窗选目录，已自动切换为远程目录树浏览".to_string())
    }
}

pub(super) async fn handle_browse_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    // 4. 目录选择与默认根目录切换
    if method == Method::POST && pathname == "/api/browse" {
        if !deps.router.is_local_enabled() {
            return panel_json(
                StatusCode::FORBIDDEN,
                &json!({ "error": "当前主控已禁用本机执行器，禁止访问宿主机目录" }),
            );
        }
        if let Err(r) = reject_if_remote("弹出主控本地文件选择框") {
            return r;
        }
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(_picker_guard) = PickerSingleFlightGuard::try_acquire() else {
            return panel_json(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({ "error": "当前已有一个系统目录选择框处于打开状态，请先完成或关闭后再试" }),
            );
        };
        let default_root = deps.config.read().await.root.clone();
        let start = body_map
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && Path::new(s).is_absolute())
            .map(String::from)
            .unwrap_or(default_root);
        let title = normalize_browse_title(body_map.get("title").and_then(Value::as_str));
        return match pick_folder_for_platform(&start, &title).await {
            Ok(picked) => panel_json(StatusCode::OK, &json!({ "path": picked })),
            Err(e) => panel_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({ "error": format!("打开目录选择框失败：{e}") }),
            ),
        };
    }

    if method == Method::POST && pathname == "/api/root" {
        if !deps.router.is_local_enabled() {
            return panel_json(
                StatusCode::FORBIDDEN,
                &json!({ "error": "当前主控已禁用本机执行器，禁止修改宿主机目录" }),
            );
        }
        if let Err(r) = reject_if_remote("修改沙箱根") {
            return r;
        }
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let input = body_map
            .get("root")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let canonical = match validate_safe_directory_path(input, true) {
            Ok(c) => c,
            Err(e) => return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": e })),
        };
        {
            let _lock = deps.config_write_lock.lock().await;
            let mut cfg = deps.config.write().await;
            let mut next = cfg.clone();
            next.root = canonical.clone();
            if let Err(e) = save_config_to_path(&deps.config_path, &next) {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": format!("保存配置失败: {e}") }),
                );
            }
            *cfg = next;
        }
        deps.logs.info("panel.root", &[("root", json!(canonical))]);
        return panel_json(StatusCode::OK, &deps.status_payload().await);
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个接口: {pathname}") }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_browse_title_sanitizes_and_defaults() {
        assert_eq!(normalize_browse_title(None), "选择文件夹");
        assert_eq!(normalize_browse_title(Some("")), "选择文件夹");
        assert_eq!(normalize_browse_title(Some("   \t\r\n  ")), "选择文件夹");
        assert_eq!(
            normalize_browse_title(Some("  选择默认工作区目录  ")),
            "选择默认工作区目录"
        );
        assert_eq!(
            normalize_browse_title(Some("选择目录\r\n第二行")),
            "选择目录 第二行"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_browse_script_uses_env_title_without_legacy_hardcoded_copy() {
        let script = build_windows_folder_dialog_script();
        assert!(script.contains("$env:NEXUS_BROWSE_TITLE"));
        assert!(!script.contains("沙箱根目录"));
    }
}
