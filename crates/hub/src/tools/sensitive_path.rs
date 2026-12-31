//! 敏感文件与敏感目录检测器（纯函数，无磁盘 I/O）：
//! - 统一将反斜杠转为斜杠并按小写路径段匹配；
//! - 对 .env.example / .env.sample 等模板文件显式豁免；
//! - 普通项目目录绝不误触发。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SensitiveMatch {
    pub reason: &'static str,
    pub risk_level: &'static str,
}

const EXEMPT_ENV_FILES: &[&str] = &[
    ".env.example", ".env.sample", ".env.template",
    ".env.dist", ".env.defaults", ".env.schema",
];

const SENSITIVE_SINGLE_DIRS: &[(&str, &str)] = &[
    (".ssh", "SSH 密钥与配置目录 (.ssh)"),
    (".gnupg", "GPG 密钥目录 (.gnupg)"),
    (".aws", "AWS 云凭据目录 (.aws)"),
    (".azure", "Azure 云凭据目录 (.azure)"),
    (".kube", "Kubernetes 集群配置目录 (.kube)"),
    (".password-store", "本地密码库目录 (.password-store)"),
];

const SENSITIVE_MULTI_SEG_DIRS: &[(&[&str], &str)] = &[
    (&[".config", "gcloud"], "Google Cloud 凭据目录 (.config/gcloud)"),
    (&["library", "keychains"], "macOS 钥匙串目录 (Library/Keychains)"),
    (&["google", "chrome", "user data"], "Chrome 浏览器用户数据与凭据目录"),
    (&["microsoft", "edge", "user data"], "Edge 浏览器用户数据与凭据目录"),
    (&["brave-browser", "user data"], "Brave 浏览器用户数据与凭据目录"),
    (&["mozilla", "firefox", "profiles"], "Firefox 浏览器配置与凭据目录"),
    (&["user data", "default"], "浏览器默认用户数据与凭据目录"),
    (&["windows", "system32", "config"], "Windows 系统注册表配置单元目录"),
    (&["windows", "repair"], "Windows 系统修复凭据目录"),
    (&[".docker", "config.json"], "Docker 登录凭据配置文件"),
    (&[".git", "hooks"], "Git 钩子目录（可能触发代码执行）"),
    (&[".git", "config"], "Git 仓库配置（可能含凭据或钩子命令）"),
    (&["start menu", "programs", "startup"], "Windows 启动项目录（持久化自启）"),
    (&[".config", "gh"], "GitHub CLI 凭据目录 (.config/gh)"),
    (&[".claude", ".credentials.json"], "Claude CLI 凭据文件 (.claude/.credentials.json)"),
];
const SENSITIVE_ETC_SEGS: &[(&str, &str)] = &[
    ("shadow", "Linux 系统密码哈希文件 (/etc/shadow)"),
    ("gshadow", "Linux 系统组密码哈希文件 (/etc/gshadow)"),
    ("sudoers", "Linux sudo 提权配置 (/etc/sudoers)"),
    ("sudoers.d", "Linux sudo 提权配置目录 (/etc/sudoers.d)"),
];

const SENSITIVE_EXACT_FILES: &[(&str, &str)] = &[
    ("id_rsa", "SSH 私钥文件 (id_rsa)"),
    ("id_ed25519", "SSH 私钥文件 (id_ed25519)"),
    ("id_ecdsa", "SSH 私钥文件 (id_ecdsa)"),
    ("id_dsa", "SSH 私钥文件 (id_dsa)"),
    (".npmrc", "npm 认证配置文件 (.npmrc)"),
    (".pypirc", "PyPI 认证配置文件 (.pypirc)"),
    (".netrc", "网络认证凭据文件 (.netrc)"),
    ("_netrc", "网络认证凭据文件 (_netrc)"),
    (".git-credentials", "Git 凭据存储文件 (.git-credentials)"),
    ("credentials.json", "凭据配置文件 (credentials.json)"),
    ("dist-secret.key", "分发签名私钥文件 (dist-secret.key)"),
    ("relay-users.json", "中继用户凭据文件 (relay-users.json)"),
    (".gitconfig", "Git 全局配置 (.gitconfig)"),
    (".bashrc", "Bash 启动脚本 (.bashrc)"),
    (".bash_profile", "Bash 登录启动脚本 (.bash_profile)"),
    (".zshrc", "Zsh 启动脚本 (.zshrc)"),
    (".zprofile", "Zsh 登录启动脚本 (.zprofile)"),
    (".profile", "Shell 登录启动脚本 (.profile)"),
    ("microsoft.powershell_profile.ps1", "PowerShell 启动脚本"),
    ("login data", "浏览器保存密码数据库 (Login Data)"),
    ("local state", "浏览器加密主密钥状态 (Local State)"),
    ("cookies.sqlite", "Firefox Cookie 数据库 (cookies.sqlite)"),
    ("key4.db", "Firefox 密钥数据库 (key4.db)"),
    ("hosts.yml", "GitHub CLI Token 配置 (hosts.yml)"),
    (".credentials.json", "CLI 凭据文件 (.credentials.json)"),
    ("auth.json", "认证令牌文件 (auth.json)"),
];

const SENSITIVE_EXTENSIONS: &[(&str, &str)] = &[
    (".pem", "PEM 私钥/证书文件 (*.pem)"),
    (".key", "私钥文件 (*.key)"),
    (".p12", "PKCS#12 密钥库文件 (*.p12)"),
    (".pfx", "PFX 证书密钥文件 (*.pfx)"),
    (".kdbx", "KeePass 密码库文件 (*.kdbx)"),
    (".jks", "Java 密钥库文件 (*.jks)"),
    (".keystore", "密钥库文件 (*.keystore)"),
];

fn contains_seg_sequence(segs: &[&str], pattern: &[&str]) -> bool {
    !pattern.is_empty() && segs.len() >= pattern.len() && segs.windows(pattern.len()).any(|w| w == pattern)
}
pub fn detect_sensitive_path(path_str: &str) -> Option<SensitiveMatch> {
    let normalized = path_str.trim().replace('\\', "/").to_ascii_lowercase();
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "." {
        return None;
    }
    let segs: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if segs.is_empty() {
        return None;
    }
    for seg in &segs {
        for &(dir_name, reason) in SENSITIVE_SINGLE_DIRS {
            if *seg == dir_name {
                return Some(SensitiveMatch { reason, risk_level: "critical" });
            }
        }
    }
    for &(pattern, reason) in SENSITIVE_MULTI_SEG_DIRS {
        if contains_seg_sequence(&segs, pattern) {
            return Some(SensitiveMatch { reason, risk_level: "critical" });
        }
    }
    for pair in segs.windows(2) {
        if pair[0] == "etc" {
            for &(name, reason) in SENSITIVE_ETC_SEGS {
                if pair[1] == name {
                    return Some(SensitiveMatch { reason, risk_level: "critical" });
                }
            }
        }
    }
    let file_name = *segs.last()?;
    if file_name == ".env" || (file_name.starts_with(".env.") && !EXEMPT_ENV_FILES.contains(&file_name)) {
        return Some(SensitiveMatch { reason: "环境变量密钥文件 (.env)", risk_level: "critical" });
    }
    for &(exact, reason) in SENSITIVE_EXACT_FILES {
        if file_name == exact {
            return Some(SensitiveMatch { reason, risk_level: "critical" });
        }
    }
    if file_name.starts_with("service-account") && file_name.ends_with(".json") {
        return Some(SensitiveMatch { reason: "服务账号密钥文件 (service-account*.json)", risk_level: "critical" });
    }
    if file_name == "config.json" && segs[..segs.len() - 1].iter().any(|s| *s == ".nexus-mcp" || *s == ".nexus") {
        return Some(SensitiveMatch { reason: "Nexus MCP 主配置与凭据文件 (config.json)", risk_level: "critical" });
    }
    for &(ext, reason) in SENSITIVE_EXTENSIONS {
        if file_name.ends_with(ext) && file_name.len() > ext.len() {
            return Some(SensitiveMatch { reason, risk_level: "critical" });
        }
    }
    None
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detects_sensitive_dirs_and_files_without_false_positives() {
        assert!(detect_sensitive_path(".").is_none());
        assert!(detect_sensitive_path("D:/Github/nexus-mcp").is_none());
        assert!(detect_sensitive_path("/home/alice/project/src/main.rs").is_none());
        assert!(detect_sensitive_path("D:/projects/app/config.json").is_none());
        for exempt in [".env.example", "D:/app/.env.sample", "/srv/app/.env.template", ".env.dist", ".env.defaults", ".env.schema"] {
            assert!(detect_sensitive_path(exempt).is_none(), "should exempt: {exempt}");
        }
        for sensitive in [
            ".env", "D:/app/.env.local", "D:\\app\\.env.production",
            "C:/Users/alice/.ssh", "C:/Users/alice/.ssh/id_ed25519",
            "/home/alice/.aws/credentials", "/home/alice/.kube/config",
            "/home/alice/.config/gcloud/application_default_credentials.json",
            "/Users/alice/Library/Keychains/login.keychain-db",
            "C:/Users/alice/AppData/Local/Google/Chrome/User Data/Default/Login Data",
            "/etc/shadow", "/etc/sudoers.d/alice", "C:/Windows/System32/config/SAM",
            "/home/alice/.docker/config.json", "D:/keys/server.pem", "D:/keys/private.key",
            "D:/keys/cert.pfx", "D:/vault/passwords.kdbx", "D:/app/service-account-prod.json",
            "D:/app/.npmrc", "D:/app/.git-credentials", "C:/Users/alice/.nexus-mcp/config.json",
            "D:/nexus/relay-users.json", "D:/nexus/dist-secret.key", "D:/app/.git/hooks/pre-commit", "D:/app/.git/config", "/home/alice/.bashrc", "/home/alice/.zshrc", "/home/alice/.gitconfig", "/home/alice/.config/gh/hosts.yml", "/home/alice/.claude/.credentials.json", "/home/alice/.codex/auth.json", "C:/Users/alice/AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Startup/run.bat", "/home/alice/.mozilla/firefox/abc/cookies.sqlite", "/home/alice/.mozilla/firefox/abc/key4.db",
        ] {
            let m = detect_sensitive_path(sensitive).unwrap_or_else(|| panic!("should detect: {sensitive}"));
            assert_eq!(m.risk_level, "critical");
        }
    }
}
