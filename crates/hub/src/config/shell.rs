use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;

use nexus_executor::ShellSpec;

pub fn supported_shells_for_platform() -> Vec<&'static str> {
    if cfg!(windows) {
        vec!["auto", "git-bash", "pwsh", "cmd"]
    } else if cfg!(target_os = "macos") {
        vec!["auto", "zsh", "bash"]
    } else {
        vec!["auto", "bash", "zsh", "sh"]
    }
}

pub fn validate_shell(shell: &str) -> Result<(), String> {
    let supported = supported_shells_for_platform();
    if supported.contains(&shell) {
        Ok(())
    } else {
        Err(format!(
            "当前平台不支持 shell={shell:?}，可选值：{}",
            supported.join(" / ")
        ))
    }
}

#[cfg(windows)]
fn find_git_bash_windows() -> Option<String> {
    if let Ok(override_path) = std::env::var("NEXUS_GIT_BASH") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() && Path::new(trimmed).is_file() {
            return Some(trimmed.to_string());
        }
    }
    let candidates = [
        r"C:\Program Files\Git\bin\bash.exe",
        r"C:\Program Files\Git\usr\bin\bash.exe",
        r"D:\Program Files\Git\bin\bash.exe",
        r"C:\Program Files (x86)\Git\bin\bash.exe",
    ];
    for c in candidates {
        if Path::new(c).is_file() {
            return Some(c.to_string());
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let p = PathBuf::from(local).join(r"Programs\Git\bin\bash.exe");
        if p.is_file() {
            return Some(p.to_string_lossy().into_owned());
        }
    }
    None
}

fn find_in_path(binary: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

/// 解析传给 `nexus_executor` 的具体 Shell 二进制与种类。
pub fn resolve_shell_spec(configured: &str) -> ShellSpec {
    #[cfg(windows)]
    {
        match configured {
            "git-bash" => {
                let prog = find_git_bash_windows().unwrap_or_else(|| "bash.exe".to_string());
                ShellSpec {
                    kind: "git-bash".to_string(),
                    program: prog,
                }
            }
            "pwsh" => {
                let prog =
                    find_in_path("pwsh.exe").unwrap_or_else(|| "powershell.exe".to_string());
                ShellSpec {
                    kind: "pwsh".to_string(),
                    program: prog,
                }
            }
            "cmd" => {
                let prog = std::env::var("ComSpec")
                    .unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".to_string());
                ShellSpec {
                    kind: "cmd".to_string(),
                    program: prog,
                }
            }
            _ => {
                if let Some(bash) = find_git_bash_windows() {
                    ShellSpec {
                        kind: "git-bash".to_string(),
                        program: bash,
                    }
                } else if let Some(pwsh) = find_in_path("pwsh.exe") {
                    ShellSpec {
                        kind: "pwsh".to_string(),
                        program: pwsh,
                    }
                } else {
                    ShellSpec {
                        kind: "pwsh".to_string(),
                        program: "powershell.exe".to_string(),
                    }
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = find_in_path;
        match configured {
            "zsh" => ShellSpec {
                kind: "zsh".to_string(),
                program: if Path::new("/bin/zsh").exists() {
                    "/bin/zsh".to_string()
                } else {
                    "zsh".to_string()
                },
            },
            "bash" => ShellSpec {
                kind: "bash".to_string(),
                program: if Path::new("/bin/bash").exists() {
                    "/bin/bash".to_string()
                } else {
                    "bash".to_string()
                },
            },
            "sh" => ShellSpec {
                kind: "sh".to_string(),
                program: "/bin/sh".to_string(),
            },
            _ => {
                if cfg!(target_os = "macos") && Path::new("/bin/zsh").exists() {
                    ShellSpec {
                        kind: "zsh".to_string(),
                        program: "/bin/zsh".to_string(),
                    }
                } else if Path::new("/bin/bash").exists() {
                    ShellSpec {
                        kind: "bash".to_string(),
                        program: "/bin/bash".to_string(),
                    }
                } else {
                    ShellSpec {
                        kind: "sh".to_string(),
                        program: "/bin/sh".to_string(),
                    }
                }
            }
        }
    }
}

pub fn configured_shell_label(configured: &str) -> String {
    resolve_shell_spec(configured).kind
}

pub fn host_os_label() -> &'static str {
    if cfg!(windows) {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else {
        std::env::consts::OS
    }
}
