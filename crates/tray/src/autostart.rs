//! 跨平台开机自启管理：
//! - Windows：仅读写当前用户启动文件夹里的 `nexus-mcp.lnk`，不触碰系统注册表；
//! - macOS：读写 `~/Library/LaunchAgents/com.nexus-mcp.tray.plist` 并经 `launchctl bootstrap/bootout` 生效。

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};

pub const SHORTCUT_NAME: &str = "nexus-mcp.lnk";
pub const LAUNCH_AGENT_LABEL: &str = "com.nexus-mcp.tray";
pub const LAUNCH_AGENT_PLIST: &str = "com.nexus-mcp.tray.plist";
pub const LINUX_DESKTOP_ENTRY: &str = "nexus-mcp.desktop";
/// 开机自启附带静默参数，避免开机自动弹出桌面端面板
pub const AUTOSTART_ARGS: &str = "--minimized";

/// 生成 Linux freedesktop `.desktop` 开机自启文件（遵循 Desktop Entry 两阶段转义规范，
/// 拒绝包含 `\r`、`\n`、`\0` 或为空的可执行路径）。
pub fn render_linux_desktop_entry(target_exe: &Path) -> io::Result<String> {
    let raw = target_exe.to_string_lossy();
    if raw.is_empty() || raw.contains(['\r', '\n', '\0']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "开机自启路径不能为空或包含控制字符（CR/LF/NUL）",
        ));
    }
    let mut escaped = String::with_capacity(raw.len() + 16);
    for ch in raw.chars() {
        match ch {
            // freedesktop Desktop Entry 规范：string 值先解一层 `\\` 再按 Exec 双引号内规则解 `\"`/`\$`/`\``/`\\`
            '\\' => escaped.push_str(r"\\\\"),
            '"' => escaped.push_str(r#"\\""#),
            '$' => escaped.push_str(r"\\$"),
            '`' => escaped.push_str(r"\\`"),
            '%' => escaped.push_str("%%"),
            other => escaped.push(other),
        }
    }
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName=Nexus MCP\nExec=\"{escaped}\" {AUTOSTART_ARGS}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
    ))
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// 生成 macOS LaunchAgents plist 内容（带 `--minimized` 与 `RunAtLoad`）。
pub fn render_launch_agent_plist(target_exe: &Path) -> String {
    let exe_escaped = xml_escape(&target_exe.to_string_lossy());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LAUNCH_AGENT_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe_escaped}</string>
    <string>{AUTOSTART_ARGS}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
</dict>
</plist>
"#
    )
}

/// 解析当前用户自启目录；允许 NEXUS_TRAY_STARTUP_DIR 覆盖以便测试隔离。
pub fn startup_dir() -> io::Result<PathBuf> {
    if let Ok(override_dir) = env::var("NEXUS_TRAY_STARTUP_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    #[cfg(windows)]
    {
        let appdata = env::var("APPDATA")
            .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "找不到 APPDATA 环境变量"))?;
        Ok(PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("Startup"))
    }
    #[cfg(target_os = "macos")]
    {
        let home = env::var("HOME")
            .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "找不到 HOME 环境变量"))?;
        Ok(PathBuf::from(home).join("Library").join("LaunchAgents"))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let home = env::var("HOME")
            .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "找不到 HOME 环境变量"))?;
        Ok(PathBuf::from(home).join(".config").join("autostart"))
    }
}

pub fn shortcut_path(dir: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        dir.join(LAUNCH_AGENT_PLIST)
    } else if cfg!(windows) {
        dir.join(SHORTCUT_NAME)
    } else {
        dir.join(LINUX_DESKTOP_ENTRY)
    }
}

pub fn is_enabled_in(dir: &Path) -> bool {
    shortcut_path(dir).exists()
}

pub fn set_enabled_in(dir: &Path, target_exe: &Path, enabled: bool) -> io::Result<()> {
    let entry = shortcut_path(dir);
    if !enabled {
        // 先删除 plist 文件，再禁用 LaunchAgent：绝不向被 launchd 托管的自身进程同步发 bootout，避免自杀
        if entry.exists() {
            fs::remove_file(&entry)?;
        }
        #[cfg(target_os = "macos")]
        if should_invoke_launchctl(dir) {
            run_launchctl_disable();
        }
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    #[cfg(windows)]
    {
        create_windows_shortcut(&entry, target_exe)
    }
    #[cfg(target_os = "macos")]
    {
        fs::write(&entry, render_launch_agent_plist(target_exe))?;
        if should_invoke_launchctl(dir) {
            run_launchctl_bootstrap(&entry);
        }
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let content = render_linux_desktop_entry(target_exe)?;
        fs::write(&entry, content)
    }
}

#[cfg(target_os = "macos")]
fn should_invoke_launchctl(dir: &Path) -> bool {
    if cfg!(test) {
        return false;
    }
    if env::var("NEXUS_TRAY_STARTUP_DIR")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
    {
        return false;
    }
    env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join("Library").join("LaunchAgents") == dir)
        .unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn launchctl_domain() -> String {
    // SAFETY: getuid 无副作用且永不失败
    let uid = unsafe { libc::getuid() };
    format!("gui/{uid}")
}

#[cfg(target_os = "macos")]
const LAUNCHCTL_BIN: &str = "/bin/launchctl";

#[cfg(target_os = "macos")]
fn run_launchctl_bootstrap(plist: &Path) {
    let domain = launchctl_domain();
    let service = format!("{domain}/{LAUNCH_AGENT_LABEL}");
    match Command::new(LAUNCHCTL_BIN)
        .args(["enable", &service])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(st) if st.success() => {}
        Ok(st) => eprintln!("[nexus-tray] launchctl enable 退出码非零: {st}"),
        Err(err) => eprintln!("[nexus-tray] 执行 launchctl enable 失败: {err}"),
    }
    match Command::new(LAUNCHCTL_BIN)
        .args(["bootstrap", &domain])
        .arg(plist)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(st) if st.success() => {}
        Ok(st) => eprintln!("[nexus-tray] launchctl bootstrap 退出码非零: {st}"),
        Err(err) => eprintln!("[nexus-tray] 执行 launchctl bootstrap 失败: {err}"),
    }
}

#[cfg(target_os = "macos")]
fn run_launchctl_disable() {
    let service = format!("{}/{LAUNCH_AGENT_LABEL}", launchctl_domain());
    match Command::new(LAUNCHCTL_BIN)
        .args(["disable", &service])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(st) if st.success() => {}
        Ok(st) => eprintln!("[nexus-tray] launchctl disable 退出码非零: {st}"),
        Err(err) => eprintln!("[nexus-tray] 执行 launchctl disable 失败: {err}"),
    }
}

#[cfg(windows)]
mod win_lnk {
    use std::ffi::{OsStr, c_void};
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows_sys::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows_sys::core::{GUID, HRESULT};

    // 标准 Win32 ShellLink / IPersistFile COM GUID（自 Windows 95 起 ABI 稳定）
    const CLSID_SHELL_LINK: GUID = GUID::from_u128(0x00021401_0000_0000_c000_000000000046);
    const IID_ISHELL_LINK_W: GUID = GUID::from_u128(0x000214f9_0000_0000_c000_000000000046);
    const IID_IPERSIST_FILE: GUID = GUID::from_u128(0x0000010b_0000_0000_c000_000000000046);

    #[repr(C)]
    struct IUnknownVtbl {
        query_interface:
            unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
        add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
    }

    #[repr(C)]
    struct IShellLinkWVtbl {
        base: IUnknownVtbl,
        get_path: unsafe extern "system" fn(
            *mut c_void,
            *mut u16,
            i32,
            *mut c_void,
            u32,
        ) -> HRESULT,
        get_id_list: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
        set_id_list: unsafe extern "system" fn(*mut c_void, *const c_void) -> HRESULT,
        get_description: unsafe extern "system" fn(*mut c_void, *mut u16, i32) -> HRESULT,
        set_description: unsafe extern "system" fn(*mut c_void, *const u16) -> HRESULT,
        get_working_directory: unsafe extern "system" fn(*mut c_void, *mut u16, i32) -> HRESULT,
        set_working_directory: unsafe extern "system" fn(*mut c_void, *const u16) -> HRESULT,
        get_arguments: unsafe extern "system" fn(*mut c_void, *mut u16, i32) -> HRESULT,
        set_arguments: unsafe extern "system" fn(*mut c_void, *const u16) -> HRESULT,
        get_hotkey: unsafe extern "system" fn(*mut c_void, *mut u16) -> HRESULT,
        set_hotkey: unsafe extern "system" fn(*mut c_void, u16) -> HRESULT,
        get_show_cmd: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
        set_show_cmd: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT,
        get_icon_location:
            unsafe extern "system" fn(*mut c_void, *mut u16, i32, *mut i32) -> HRESULT,
        set_icon_location: unsafe extern "system" fn(*mut c_void, *const u16, i32) -> HRESULT,
        set_relative_path: unsafe extern "system" fn(*mut c_void, *const u16, u32) -> HRESULT,
        resolve: unsafe extern "system" fn(*mut c_void, *mut c_void, u32) -> HRESULT,
        set_path: unsafe extern "system" fn(*mut c_void, *const u16) -> HRESULT,
    }

    #[repr(C)]
    struct IPersistFileVtbl {
        base: IUnknownVtbl,
        get_class_id: unsafe extern "system" fn(*mut c_void, *mut GUID) -> HRESULT,
        is_dirty: unsafe extern "system" fn(*mut c_void) -> HRESULT,
        load: unsafe extern "system" fn(*mut c_void, *const u16, u32) -> HRESULT,
        save: unsafe extern "system" fn(*mut c_void, *const u16, i32) -> HRESULT,
        save_completed: unsafe extern "system" fn(*mut c_void, *const u16) -> HRESULT,
        get_cur_file: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> HRESULT,
    }

    struct ComGuard {
        should_uninit: bool,
    }

    impl ComGuard {
        fn init() -> io::Result<Self> {
            let hr = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
            if hr == S_OK || hr == S_FALSE {
                Ok(Self {
                    should_uninit: true,
                })
            } else if hr == RPC_E_CHANGED_MODE {
                Ok(Self {
                    should_uninit: false,
                })
            } else {
                Err(hr_err("CoInitializeEx", hr))
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                unsafe { CoUninitialize() };
            }
        }
    }

    struct ComPtr {
        ptr: std::ptr::NonNull<c_void>,
    }

    impl ComPtr {
        fn new(action: &str, raw: *mut c_void) -> io::Result<Self> {
            std::ptr::NonNull::new(raw)
                .map(|ptr| Self { ptr })
                .ok_or_else(|| io::Error::other(format!("{action} 返回了空 COM 指针")))
        }

        fn as_ptr(&self) -> *mut c_void {
            self.ptr.as_ptr()
        }

        unsafe fn vtbl<V>(&self) -> &V {
            unsafe { &*(*(self.ptr.as_ptr() as *const *const V)) }
        }
    }

    impl Drop for ComPtr {
        fn drop(&mut self) {
            unsafe {
                let vtbl = self.vtbl::<IUnknownVtbl>();
                (vtbl.release)(self.ptr.as_ptr());
            }
        }
    }

    fn hr_err(action: &str, hr: HRESULT) -> io::Error {
        io::Error::other(format!("{action} 失败 (HRESULT=0x{:08X})", hr as u32))
    }

    fn check_hr(action: &str, hr: HRESULT) -> io::Result<()> {
        if hr >= 0 {
            Ok(())
        } else {
            Err(hr_err(action, hr))
        }
    }

    pub(super) fn to_wide_null(s: &OsStr) -> io::Result<Vec<u16>> {
        let mut wide: Vec<u16> = s.encode_wide().collect();
        if wide.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "快捷方式路径或参数不能包含内嵌 NUL 字符",
            ));
        }
        wide.push(0);
        Ok(wide)
    }

    fn create_shell_link() -> io::Result<(ComPtr, ComPtr)> {
        let mut raw_link: *mut c_void = null_mut();
        let hr = unsafe {
            CoCreateInstance(
                &CLSID_SHELL_LINK,
                null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_ISHELL_LINK_W,
                &mut raw_link,
            )
        };
        check_hr("CoCreateInstance(CLSID_ShellLink)", hr)?;
        let link = ComPtr::new("CoCreateInstance(CLSID_ShellLink)", raw_link)?;

        let mut raw_pf: *mut c_void = null_mut();
        let hr = unsafe {
            let vtbl = link.vtbl::<IShellLinkWVtbl>();
            (vtbl.base.query_interface)(link.as_ptr(), &IID_IPERSIST_FILE, &mut raw_pf)
        };
        check_hr("QueryInterface(IPersistFile)", hr)?;
        let pf = ComPtr::new("QueryInterface(IPersistFile)", raw_pf)?;
        Ok((link, pf))
    }

    pub(super) fn create_shortcut(lnk: &Path, target_exe: &Path, args: &str) -> io::Result<()> {
        let _com = ComGuard::init()?;
        let (link, pf) = create_shell_link()?;

        let target_w = to_wide_null(target_exe.as_os_str())?;
        let args_w = to_wide_null(OsStr::new(args))?;
        let workdir_w = target_exe
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| to_wide_null(p.as_os_str()))
            .transpose()?;
        let lnk_w = to_wide_null(lnk.as_os_str())?;

        unsafe {
            let link_vtbl = link.vtbl::<IShellLinkWVtbl>();
            check_hr(
                "IShellLinkW::SetPath",
                (link_vtbl.set_path)(link.as_ptr(), target_w.as_ptr()),
            )?;
            check_hr(
                "IShellLinkW::SetArguments",
                (link_vtbl.set_arguments)(link.as_ptr(), args_w.as_ptr()),
            )?;
            if let Some(ref wd) = workdir_w {
                check_hr(
                    "IShellLinkW::SetWorkingDirectory",
                    (link_vtbl.set_working_directory)(link.as_ptr(), wd.as_ptr()),
                )?;
            }

            let pf_vtbl = pf.vtbl::<IPersistFileVtbl>();
            check_hr(
                "IPersistFile::Save",
                (pf_vtbl.save)(pf.as_ptr(), lnk_w.as_ptr(), 1),
            )?;
        }

        if !lnk.exists() {
            return Err(io::Error::other("快捷方式保存成功但未生成 .lnk 文件"));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn read_shortcut(lnk: &Path) -> io::Result<(String, String, String)> {
        let _com = ComGuard::init()?;
        let (link, pf) = create_shell_link()?;
        let lnk_w = to_wide_null(lnk.as_os_str())?;

        let mut target_buf = vec![0u16; 1024];
        let mut args_buf = vec![0u16; 1024];
        let mut wd_buf = vec![0u16; 1024];

        unsafe {
            let pf_vtbl = pf.vtbl::<IPersistFileVtbl>();
            // STGM_READ = 0
            check_hr(
                "IPersistFile::Load",
                (pf_vtbl.load)(pf.as_ptr(), lnk_w.as_ptr(), 0),
            )?;

            let link_vtbl = link.vtbl::<IShellLinkWVtbl>();
            check_hr(
                "IShellLinkW::GetPath",
                (link_vtbl.get_path)(
                    link.as_ptr(),
                    target_buf.as_mut_ptr(),
                    target_buf.len() as i32,
                    null_mut(),
                    0,
                ),
            )?;
            check_hr(
                "IShellLinkW::GetArguments",
                (link_vtbl.get_arguments)(
                    link.as_ptr(),
                    args_buf.as_mut_ptr(),
                    args_buf.len() as i32,
                ),
            )?;
            check_hr(
                "IShellLinkW::GetWorkingDirectory",
                (link_vtbl.get_working_directory)(
                    link.as_ptr(),
                    wd_buf.as_mut_ptr(),
                    wd_buf.len() as i32,
                ),
            )?;
        }

        let decode = |buf: &[u16]| {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            String::from_utf16_lossy(&buf[..end])
        };
        Ok((decode(&target_buf), decode(&args_buf), decode(&wd_buf)))
    }
}

#[cfg(windows)]
fn create_windows_shortcut(lnk: &Path, target_exe: &Path) -> io::Result<()> {
    win_lnk::create_shortcut(lnk, target_exe, AUTOSTART_ARGS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_autostart_creates_and_removes_entry_in_temp_dir() {
        let dir = env::temp_dir().join(format!(
            "nexus-tray-startup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let fake_exe = dir.join(crate::platform::bin_name("nexus-mcp"));
        fs::write(&fake_exe, b"stub").unwrap();

        assert!(!is_enabled_in(&dir));
        set_enabled_in(&dir, &fake_exe, true).expect("应成功创建自启项");
        assert!(is_enabled_in(&dir));
        let entry = shortcut_path(&dir);
        assert!(entry.metadata().unwrap().len() > 0);

        #[cfg(windows)]
        {
            let (target, args, workdir) =
                win_lnk::read_shortcut(&entry).expect("应能通过原生 COM 读取快捷方式字段");
            assert_eq!(args, AUTOSTART_ARGS);
            // IShellLinkW::GetPath 会将 Windows 8.3 短路径（如 ADMINI~1）规范化为长路径，统一 canonicalize 比对
            assert_eq!(
                fs::canonicalize(&target).unwrap(),
                fs::canonicalize(&fake_exe).unwrap(),
                "快捷方式目标路径应匹配"
            );
            assert_eq!(
                fs::canonicalize(&workdir).unwrap(),
                fs::canonicalize(&dir).unwrap(),
                "快捷方式工作目录应匹配"
            );
        }

        #[cfg(target_os = "macos")]
        {
            let content = fs::read_to_string(&entry).unwrap();
            assert!(content.contains(LAUNCH_AGENT_LABEL));
            assert!(content.contains(AUTOSTART_ARGS));
            assert!(content.contains("<key>RunAtLoad</key>"));
        }

        set_enabled_in(&dir, &fake_exe, false).expect("应成功删除自启项");
        assert!(!is_enabled_in(&dir));

        // 幂等删除不报错
        set_enabled_in(&dir, &fake_exe, false).expect("重复关闭不应报错");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn render_launch_agent_plist_contains_label_minimized_and_run_at_load() {
        let plist = render_launch_agent_plist(Path::new(
            "/Users/dev/Applications/Nexus MCP.app/Contents/MacOS/nexus-mcp",
        ));
        assert!(plist.contains("<string>com.nexus-mcp.tray</string>"));
        assert!(plist.contains("<string>--minimized</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>"));
        assert!(plist.contains("<true/>"));
        assert!(plist.contains("Nexus MCP.app/Contents/MacOS/nexus-mcp"));
    }

    #[test]
    fn render_linux_desktop_entry_escapes_special_chars_per_freedesktop_spec() {
        let entry = render_linux_desktop_entry(Path::new(
            r#"/opt/a\b"c$HOME`id`%f/nexus-mcp"#,
        ))
        .expect("合法路径应成功生成 .desktop");
        let exec_line = entry
            .lines()
            .find(|line| line.starts_with("Exec="))
            .expect("应包含 Exec= 行");
        assert_eq!(
            exec_line,
            r#"Exec="/opt/a\\\\b\\"c\\$HOME\\`id\\`%%f/nexus-mcp" --minimized"#
        );
    }

    #[test]
    fn render_linux_desktop_entry_rejects_control_chars_and_empty_path() {
        for bad in ["", "/opt/nexus\nExec=evil", "/opt/nexus\rmcp", "/opt/nexus\0mcp"] {
            let err = render_linux_desktop_entry(Path::new(bad)).unwrap_err();
            assert_eq!(
                err.kind(),
                io::ErrorKind::InvalidInput,
                "应拒绝非法路径 {bad:?}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_shortcut_supports_unicode_spaces_overwrite_and_rejects_invalid_inputs() {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStringExt;

        let base = env::temp_dir().join(format!(
            "nexus-tray-中文 路径-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&base).unwrap();
        let exe_v1 = base.join("nexus mcp v1.exe");
        let exe_v2 = base.join("nexus mcp v2.exe");
        fs::write(&exe_v1, b"v1").unwrap();
        fs::write(&exe_v2, b"v2").unwrap();

        set_enabled_in(&base, &exe_v1, true).expect("含中文与空格路径应成功创建 .lnk");
        let lnk = shortcut_path(&base);
        let (t1, args1, wd1) = win_lnk::read_shortcut(&lnk).expect("应能读回中文路径 .lnk");
        assert_eq!(args1, AUTOSTART_ARGS);
        assert_eq!(fs::canonicalize(&t1).unwrap(), fs::canonicalize(&exe_v1).unwrap());
        assert_eq!(fs::canonicalize(&wd1).unwrap(), fs::canonicalize(&base).unwrap());

        // 覆盖已有 .lnk 指向新目标
        set_enabled_in(&base, &exe_v2, true).expect("应能覆盖已有 .lnk");
        let (t2, args2, _) = win_lnk::read_shortcut(&lnk).expect("应能读回覆盖后的 .lnk");
        assert_eq!(args2, AUTOSTART_ARGS);
        assert_eq!(fs::canonicalize(&t2).unwrap(), fs::canonicalize(&exe_v2).unwrap());

        // 内嵌 NUL 字符应被拒绝
        let nul_os = std::ffi::OsString::from_wide(&['a' as u16, 0, 'b' as u16]);
        let err = win_lnk::to_wide_null(OsStr::new(&nul_os)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        // 不存在的 .lnk 读取应报错
        assert!(win_lnk::read_shortcut(&base.join("missing.lnk")).is_err());

        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn windows_shortcut_works_on_preinitialized_mta_thread() {
        use std::ptr::null;
        use windows_sys::Win32::System::Com::{
            COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
        };

        let base = env::temp_dir().join(format!(
            "nexus-tray-mta-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&base).unwrap();
        let fake_exe = base.join("nexus-mcp.exe");
        fs::write(&fake_exe, b"stub").unwrap();
        let lnk = shortcut_path(&base);

        let base_c = base.clone();
        let exe_c = fake_exe.clone();
        let lnk_c = lnk.clone();
        let handle = std::thread::spawn(move || {
            let hr = unsafe { CoInitializeEx(null(), COINIT_MULTITHREADED as u32) };
            assert!(hr >= 0, "新线程初始化 MTA 应成功: 0x{:08X}", hr as u32);
            // ComGuard 遇 RPC_E_CHANGED_MODE 时不得误调 CoUninitialize，连续读写均应正常
            win_lnk::create_shortcut(&lnk_c, &exe_c, AUTOSTART_ARGS)
                .expect("MTA 线程应能创建快捷方式");
            let (target, args, _) =
                win_lnk::read_shortcut(&lnk_c).expect("MTA 线程应能继续读回快捷方式");
            assert_eq!(args, AUTOSTART_ARGS);
            assert_eq!(fs::canonicalize(&target).unwrap(), fs::canonicalize(&exe_c).unwrap());
            unsafe { CoUninitialize() };
            let _ = fs::remove_dir_all(&base_c);
        });
        handle.join().expect("MTA 测试线程不应 panic");
    }
}
