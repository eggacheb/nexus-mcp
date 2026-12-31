use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rand::RngCore;
use serde_json::{Map, Value, json};

use super::normalize::parse_config_map;
use super::types::AppConfig;

static CONFIG_IO_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static TMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn default_data_dir() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    #[cfg(target_os = "macos")]
    {
        let s = exe_dir.to_string_lossy();
        if s.ends_with(".app/Contents/MacOS")
            && let Some(home) = std::env::var_os("HOME")
        {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("nexus-mcp");
        }
    }

    // 若位于 target/debug 或 target/release 开发目录，优先看当前工作目录是否有 config.json / package.json
    if let Ok(cwd) = std::env::current_dir()
        && (cwd.join("config.json").exists() || cwd.join("crates").is_dir())
    {
        return cwd;
    }
    exe_dir
}

pub fn config_file_path() -> PathBuf {
    if let Ok(override_path) = std::env::var("NEXUS_MCP_CONFIG") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    default_data_dir().join("config.json")
}

pub fn resolve_data_dir_from_config(cfg_path: &Path) -> PathBuf {
    cfg_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(default_data_dir)
}

pub fn resolve_log_dir(cfg_path: &Path) -> PathBuf {
    if let Ok(override_dir) = std::env::var("NEXUS_MCP_LOG_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    resolve_data_dir_from_config(cfg_path).join("logs")
}

pub fn write_private_file_atomic(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建目录失败 ({}): {e}", parent.display()))?;
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "data.json".to_string());
    let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!("{file_name}.tmp.{}.{ts}.{seq}", std::process::id()));

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("写入临时文件失败: {e}"))?;
        f.write_all(content.as_bytes())
            .map_err(|e| format!("写入临时文件失败: {e}"))?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&tmp, content.as_bytes()).map_err(|e| format!("写入临时文件失败: {e}"))?;
    }

    let attempts = if cfg!(windows) { 5 } else { 1 };
    let mut last_err = None;
    for i in 0..attempts {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(err) => {
                if i + 1 < attempts {
                    std::thread::sleep(Duration::from_millis(30));
                    last_err = Some(err);
                    continue;
                }
                let _ = fs::remove_file(&tmp);
                return Err(format!("替换文件失败 ({}): {err}", path.display()));
            }
        }
    }
    let _ = fs::remove_file(&tmp);
    Err(format!(
        "替换文件失败: {}",
        last_err.map(|e| e.to_string()).unwrap_or_default()
    ))
}

pub(super) fn generate_hex_token(bytes_len: usize) -> String {
    let mut buf = vec![0u8; bytes_len];
    rand::thread_rng().fill_bytes(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn load_config_from_path_inner(file: &Path, apply_env_overrides: bool) -> Result<AppConfig, String> {
    let raw_map: Map<String, Value> = if file.exists() {
        let content = fs::read_to_string(file)
            .map_err(|e| format!("读取 config.json 失败 ({}): {e}", file.display()))?;
        let val: Value = serde_json::from_str(&content)
            .map_err(|e| format!("config.json 解析失败 ({}): {e}", file.display()))?;
        val.as_object()
            .cloned()
            .ok_or_else(|| format!("config.json 顶层必须是 JSON 对象 ({})", file.display()))?
    } else {
        let data_dir = resolve_data_dir_from_config(file);
        let default_root = data_dir.join("workspace");
        let _ = fs::create_dir_all(&default_root);
        let token = generate_hex_token(16);
        let initial = json!({
            "root": default_root.to_string_lossy(),
            "transport": "http",
            "port": 8787,
            "panelPort": 8788,
            "token": token,
            "shell": "auto",
            "maxOutputBytes": 65536,
            "defaultTimeoutMs": 45000,
            "historyRetentionDays": 7,
            "logRetentionDays": 7,
            "autoArchiveIdleHours": 24,
            "commandPolicy": { "allow": [], "deny": [], "onUnmatched": "deny" }
        });
        let _ = write_private_file_atomic(
            file,
            &format!("{}\n", serde_json::to_string_pretty(&initial).unwrap_or_default()),
        );
        initial.as_object().cloned().unwrap_or_default()
    };

    parse_config_map(&raw_map, file, apply_env_overrides)
}

pub fn load_config_from_path(file: &Path) -> Result<AppConfig, String> {
    load_config_from_path_inner(file, true)
}

/// 严格按文件加载配置（不套用进程级环境变量覆盖），供多租户隔离空间使用以防根级密钥或入口变量污染租户。
pub fn load_config_from_path_without_env(file: &Path) -> Result<AppConfig, String> {
    load_config_from_path_inner(file, false)
}

pub fn load_config() -> Result<AppConfig, String> {
    load_config_from_path(&config_file_path())
}

pub fn save_config_to_path(file: &Path, config: &AppConfig) -> Result<(), String> {
    let _io_guard = CONFIG_IO_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let mut map: Map<String, Value> = match fs::read_to_string(file) {
        Ok(raw) if raw.trim().is_empty() => Map::new(),
        Ok(raw) => {
            let val: Value = serde_json::from_str(&raw).map_err(|e| {
                format!(
                    "既有 config.json 解析失败，拒绝覆盖以防丢失未知扩展字段 ({}): {e}",
                    file.display()
                )
            })?;
            val.as_object().cloned().ok_or_else(|| {
                format!(
                    "既有 config.json 顶层必须是 JSON 对象，拒绝覆盖 ({})",
                    file.display()
                )
            })?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(e) => {
            return Err(format!(
                "读取既有 config.json 失败，拒绝覆盖 ({}): {e}",
                file.display()
            ));
        }
    };

    map.insert("root".into(), json!(config.root));
    map.insert("transport".into(), json!(config.transport));
    map.insert("port".into(), json!(config.port));
    map.insert("panelPort".into(), json!(config.panel_port));
    map.insert("token".into(), json!(config.token));
    map.insert("shell".into(), json!(config.shell));
    map.insert("maxOutputBytes".into(), json!(config.max_output_bytes));
    map.insert("defaultTimeoutMs".into(), json!(config.default_timeout_ms));
    map.insert("logLevel".into(), json!(config.log_level.as_str()));
    map.insert("ingressMode".into(), json!(config.ingress_mode.as_str()));
    map.insert(
        "toolAnnotationMode".into(),
        json!(config.tool_annotation_mode.as_str()),
    );
    map.insert(
        "commandPolicy".into(),
        serde_json::to_value(&config.command_policy).unwrap_or_else(|_| json!({})),
    );
    map.insert(
        "historyRetentionDays".into(),
        json!(config.effective_history_retention_days()),
    );
    map.insert(
        "logRetentionDays".into(),
        json!(config.effective_log_retention_days()),
    );
    map.insert(
        "autoArchiveIdleHours".into(),
        json!(config.effective_auto_archive_idle_hours()),
    );
    map.insert(
        "localAutoAllowNonSensitive".into(),
        Value::Bool(config.local_auto_allow_non_sensitive),
    );

    let set_or_remove = |m: &mut Map<String, Value>, key: &str, opt: Option<Value>| {
        if let Some(v) = opt {
            m.insert(key.to_string(), v);
        } else {
            m.remove(key);
        }
    };

    set_or_remove(
        &mut map,
        "remoteAdminToken",
        config
            .remote_admin_token
            .as_ref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| json!(s)),
    );
    set_or_remove(
        &mut map,
        "adminUsername",
        config
            .admin_username
            .as_ref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| json!(s)),
    );
    set_or_remove(
        &mut map,
        "adminPasswordHash",
        config
            .admin_password_hash
            .as_ref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| json!(s)),
    );
    set_or_remove(&mut map, "tunnelUrl", config.tunnel_url.as_ref().map(|s| json!(s)));
    set_or_remove(
        &mut map,
        "tailscaleUrl",
        config.tailscale_url.as_ref().map(|s| json!(s)),
    );
    set_or_remove(
        &mut map,
        "tunnelMode",
        config.tunnel_mode.map(|m| json!(m.as_str())),
    );
    set_or_remove(
        &mut map,
        "tunnel",
        config
            .tunnel
            .as_ref()
            .and_then(|t| serde_json::to_value(t).ok()),
    );
    set_or_remove(
        &mut map,
        "relay",
        config
            .relay
            .as_ref()
            .and_then(|r| serde_json::to_value(r).ok()),
    );
    set_or_remove(
        &mut map,
        "upstreams",
        if config.upstreams.is_empty() {
            None
        } else {
            serde_json::to_value(&config.upstreams).ok()
        },
    );
    set_or_remove(
        &mut map,
        "upstreamMedia",
        config
            .upstream_media
            .as_ref()
            .and_then(|u| serde_json::to_value(u).ok()),
    );
    set_or_remove(
        &mut map,
        "targets",
        if config.targets.is_empty() {
            None
        } else {
            serde_json::to_value(&config.targets).ok()
        },
    );
    set_or_remove(
        &mut map,
        "allowedPaths",
        if config.allowed_paths.is_empty() {
            None
        } else {
            serde_json::to_value(&config.allowed_paths).ok()
        },
    );
    set_or_remove(
        &mut map,
        "requireTargetBinding",
        config.require_target_binding.map(|b| json!(b)),
    );
    set_or_remove(
        &mut map,
        "disableLocalExecutor",
        config.disable_local_executor.map(|b| json!(b)),
    );
    set_or_remove(
        &mut map,
        "disableNodeDist",
        config.disable_node_dist.map(|b| json!(b)),
    );
    set_or_remove(
        &mut map,
        "trustedProxies",
        if config.trusted_proxies.is_empty() {
            None
        } else {
            serde_json::to_value(&config.trusted_proxies).ok()
        },
    );
    set_or_remove(
        &mut map,
        "lanDiscovery",
        config.lan_discovery.map(|b| json!(b)),
    );
    set_or_remove(&mut map, "publicUrl", config.public_url.as_ref().map(|s| json!(s)));
    set_or_remove(
        &mut map,
        "nodes",
        if config.nodes.is_empty() {
            None
        } else {
            serde_json::to_value(&config.nodes).ok()
        },
    );

    let serialized = serde_json::to_string_pretty(&Value::Object(map))
        .map_err(|e| format!("序列化 config.json 失败: {e}"))?;
    write_private_file_atomic(file, &format!("{serialized}\n"))
}
