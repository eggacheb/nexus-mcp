//! 命令闸门：bash / job_start 执行前的三态策略检查（`Allow` / `Ask` / `Deny`），拦截发生在 spawn 之前。
//!
//! 六层判定，严格遵循 `Deny > Ask > Allow`（扫描全部命令段，绝不在首条 `Ask` 处短路漏检后续 `Deny`）：
//! 1. 内置绝对禁止表（`builtin_deny`：磁盘格式化、分区、引导、注册表删除、裸设备写入）
//! 2. 用户黑名单（`config.commandPolicy.deny`）
//! 3. 用户白名单（`config.commandPolicy.allow` 非空且 `onUnmatched == deny` 时未命中即拒绝）
//! 4. 用户自定义弹窗授权规则（`config.commandPolicy.ask`）
//! 5. 内置审批表（`builtin_ask_enabled` 默认开启：递归/批量/越界删除、`shred`、`find -delete`、`git reset --hard`、`git clean -f`、`git push --force` 等）
//! 6. 其余放行（`Allow`）

use serde::{Deserialize, Serialize};

mod danger;
mod parser;
mod shell_wrappers;
mod wrappers;
#[cfg(test)]
mod tests;

use self::danger::{builtin_ask, builtin_deny};
use self::parser::{SegmentCollector, ShellKind};
use self::shell_wrappers::expand_nested_segments;

pub(super) const MAX_WRAPPER_DEPTH: usize = 8;

fn default_true() -> bool {
    true
}

fn default_approval_timeout_sec() -> u64 {
    120
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetPlatform {
    pub is_windows: bool,
    pub fold_case: bool,
}

impl TargetPlatform {
    pub const fn current() -> Self {
        Self {
            is_windows: cfg!(windows),
            fold_case: cfg!(any(windows, target_os = "macos")),
        }
    }

    pub fn from_os_name(os: &str) -> Self {
        let lower = os.trim().to_ascii_lowercase();
        if lower.contains("win") {
            Self {
                is_windows: true,
                fold_case: true,
            }
        } else if lower.contains("mac") || lower.contains("darwin") {
            Self {
                is_windows: false,
                fold_case: true,
            }
        } else {
            Self {
                is_windows: false,
                fold_case: false,
            }
        }
    }
}

/// 命令策略（来自 `config.json` 的 `commandPolicy`，向后兼容旧三字段结构）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CommandPolicySpec {
    /// 白名单：通配模式（如 "git status *"），非空时启用白名单
    pub allow: Vec<String>,
    /// 需客户端弹窗授权的通配模式（如 "docker rm *"、"kubectl delete *"）
    pub ask: Vec<String>,
    /// 黑名单：通配模式，任一子命令命中即硬拒绝
    pub deny: Vec<String>,
    /// 白名单非空且子命令未命中时的处理
    pub on_unmatched: OnUnmatched,
    /// 是否启用内置审批表（递归/批量/越界删除、shred、git reset --hard 等，命中触发审批小窗，默认 true）
    #[serde(default = "default_true")]
    pub builtin_ask_enabled: bool,
    /// 审批小窗等待超时秒数（默认 120 秒，范围 15..=600）
    #[serde(default = "default_approval_timeout_sec")]
    pub approval_timeout_sec: u64,
}

impl Default for CommandPolicySpec {
    fn default() -> Self {
        Self {
            allow: Vec::new(),
            ask: Vec::new(),
            deny: Vec::new(),
            on_unmatched: OnUnmatched::Deny,
            builtin_ask_enabled: true,
            approval_timeout_sec: 120,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnUnmatched {
    #[default]
    Deny,
    Allow,
}

/// 单条命中弹窗授权的子命令详情（一条复合命令可能包含多个命中项，会话级放行须逐项绑定 `grant_key`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AskHit {
    pub rule: String,
    pub grant_key: String,
    pub executable: String,
    pub why: String,
    pub segment: String,
}

/// 闸门三态判定结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Ask {
        reason: String,
        matched_rule: String,
        hits: Vec<AskHit>,
    },
    Deny(String),
}

/// 不可静态审计调用的分类，确保会话级 `grant_key` 与审批文案语义严格隔离。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UninspectableKind {
    Shell,
    PwshMethodCall,
    PwshEnvHijack,
}

/// 一条简单命令段：wrapper/赋值剥离后的词序列（首词是待执行的可执行名）。
pub(super) struct Segment {
    pub(super) words: Vec<String>,
    /// 若该段无法静态展开内部命令（嵌套 Shell 或 PowerShell .NET/COM 方法调用），记录原因以便 fail-closed 要求审批小窗授权。
    pub(super) uninspectable_reason: Option<String>,
    pub(super) uninspectable_kind: UninspectableKind,
    /// 该段是否由 `xargs` 或 `find -exec`（含嵌套 wrapper 与子 Shell）批量驱动展开而来。
    pub(super) batch_driven: bool,
    /// 非 PowerShell 词法阶段检测到包含未引号花括号 `{...}` 的词值集合（用于精准识别花括号展开而非引号字面名）。
    pub(super) unquoted_brace_words: Vec<String>,
    /// 跨 Shell 嵌套展开时记录子段自身的真实 Shell（如 `git-bash` 下调用 `pwsh -Command` 或 `pwsh` 下调用 `cmd /c`）。
    effective_shell: Option<ShellKind>,
}

impl Segment {
    pub(super) fn new(words: Vec<String>) -> Self {
        Self {
            words,
            uninspectable_reason: None,
            uninspectable_kind: UninspectableKind::Shell,
            batch_driven: false,
            unquoted_brace_words: Vec::new(),
            effective_shell: None,
        }
    }
}

// ── 通配匹配 ─────────────────────────────────────────────────────────────────

#[cfg(test)]
pub fn wildcard_match(text: &str, pattern: &str) -> bool {
    wildcard_match_with_case(text, pattern, cfg!(any(windows, target_os = "macos")))
}

pub fn wildcard_match_with_case(text: &str, pattern: &str, fold_case: bool) -> bool {
    let normalize = |s: &str| -> Vec<char> {
        let s = s.replace('\\', "/");
        if fold_case {
            s.chars().map(|c| c.to_ascii_lowercase()).collect()
        } else {
            s.chars().collect()
        }
    };
    let text = normalize(text);
    let pattern = normalize(pattern);
    if pattern.len() >= 2 && pattern[pattern.len() - 2] == ' ' && pattern[pattern.len() - 1] == '*' {
        let prefix = &pattern[..pattern.len() - 2];
        return match_wildcard(&text, prefix) || match_wildcard(&text, &pattern);
    }
    match_wildcard(&text, &pattern)
}

fn match_wildcard(text: &[char], pattern: &[char]) -> bool {
    let (mut ti, mut pi) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;
    while ti < text.len() {
        if pi < pattern.len() && (pattern[pi] == '?' || pattern[pi] == text[ti]) {
            ti += 1;
            pi += 1;
        } else if pi < pattern.len() && pattern[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == '*' {
        pi += 1;
    }
    pi == pattern.len()
}

// ── 可执行名归一化 ───────────────────────────────────────────────────────────

#[cfg(test)]
#[allow(dead_code)]
pub fn executable_lookup_key(raw: &str) -> Option<String> {
    let p = TargetPlatform::current();
    executable_lookup_key_for_platform(raw, p.is_windows, p.fold_case)
}

pub fn executable_lookup_key_for_platform(
    raw: &str,
    is_windows: bool,
    fold_case: bool,
) -> Option<String> {
    if is_windows {
        let name = raw.rsplit(['/', '\\']).next().filter(|name| !name.is_empty())?;
        let name = match name.as_bytes() {
            [drive, b':', ..] if drive.is_ascii_alphabetic() => &name[2..],
            _ => name,
        };
        let name = if fold_case {
            name.to_ascii_lowercase()
        } else {
            name.to_string()
        };
        for suffix in [".exe", ".cmd", ".bat", ".com"] {
            if let Some(stripped) = name.strip_suffix(suffix) {
                return (!stripped.is_empty()).then(|| stripped.to_string());
            }
        }
        (!name.is_empty()).then_some(name)
    } else {
        let name = raw.rsplit('/').next().filter(|name| !name.is_empty())?;
        Some(if fold_case {
            name.to_ascii_lowercase()
        } else {
            name.to_string()
        })
    }
}

fn match_target_for_platform(words: &[String], platform: TargetPlatform) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(words.len());
    for (index, word) in words.iter().enumerate() {
        if index == 0 {
            parts.push(
                executable_lookup_key_for_platform(word, platform.is_windows, platform.fold_case)
                    .unwrap_or_else(|| word.clone()),
            );
        } else {
            parts.push(word.clone());
        }
    }
    parts.join(" ")
}

const MAX_ALLOW_PATTERNS_SHOWN: usize = 8;

/// 沙箱内短脚本静态审计上下文：用于解析 `sh <script>` 相对路径并强制校验脚本位于沙箱根内。
#[derive(Debug, Clone, Copy)]
pub struct ScriptInspectionContext<'a> {
    pub root: &'a std::path::Path,
    pub cwd: &'a std::path::Path,
}

/// 按当前宿主平台评估一条 shell 命令行（测试辅助）。
#[cfg(test)]
pub fn evaluate(spec: &CommandPolicySpec, command: &str, shell_kind: &str) -> Decision {
    evaluate_for_platform(spec, command, shell_kind, TargetPlatform::current())
}

/// 按指定目标节点平台评估一条 shell 命令行（供 Hub 跨平台预检远程 Windows/macOS/Linux 节点复用）。
pub fn evaluate_for_platform(
    spec: &CommandPolicySpec,
    command: &str,
    shell_kind: &str,
    platform: TargetPlatform,
) -> Decision {
    evaluate_for_platform_with_scripts(spec, command, shell_kind, platform, None)
}

/// 按指定目标节点平台评估一条 shell 命令行，并在提供 `script_ctx` 时对沙箱内短 `.sh`/shebang 脚本静态展开审计。
pub fn evaluate_for_platform_with_scripts(
    spec: &CommandPolicySpec,
    command: &str,
    shell_kind: &str,
    platform: TargetPlatform,
    script_ctx: Option<ScriptInspectionContext<'_>>,
) -> Decision {
    let shell = ShellKind::parse(shell_kind);
    let mut raw_segments: Vec<Segment> = Vec::new();
    let mut collector = SegmentCollector {
        shell,
        platform,
        out: &mut raw_segments,
    };
    if let Err(reason) = collector.collect_segments(command, 0) {
        return Decision::Deny(fail_closed_message(command, &reason));
    }
    let segments = match expand_nested_segments(raw_segments, shell, platform, script_ctx) {
        Ok(segs) => segs,
        Err(reason) => return Decision::Deny(fail_closed_message(command, &reason)),
    };

    // 1. 内置绝对禁止表（优先于一切用户配置与弹窗授权）
    for segment in &segments {
        if let Some((rule, why, alternative)) = builtin_deny(&segment.words, platform) {
            return Decision::Deny(danger_message(command, rule, why, alternative));
        }
    }

    // 2. 用户黑名单：任一子命令命中任一模式即硬拒绝
    for segment in &segments {
        let target = match_target_for_platform(&segment.words, platform);
        for pattern in &spec.deny {
            if wildcard_match_with_case(&target, pattern, platform.fold_case) {
                return Decision::Deny(deny_message(command, pattern));
            }
        }
    }

    // 3. 用户白名单：非空且 on_unmatched == Deny 时未命中即硬拒绝
    if !spec.allow.is_empty() && spec.on_unmatched == OnUnmatched::Deny {
        for segment in &segments {
            let target = match_target_for_platform(&segment.words, platform);
            if !spec
                .allow
                .iter()
                .any(|pattern| wildcard_match_with_case(&target, pattern, platform.fold_case))
            {
                return Decision::Deny(unmatched_message(command, &target, &spec.allow));
            }
        }
    }

    // 4 & 5. 收集自定义 ask 规则与内置高危 ask 规则（同时保留两者，杜绝宽泛自定义规则掩盖细粒度内置 grant_key，并统一脱敏）
    let mut hits: Vec<AskHit> = Vec::new();
    for segment in &segments {
        let target = match_target_for_platform(&segment.words, platform);
        let safe_target = crate::jobs::redact_command(&target);
        let exec = segment
            .words
            .first()
            .and_then(|w| {
                executable_lookup_key_for_platform(w, platform.is_windows, platform.fold_case)
            })
            .unwrap_or_else(|| {
                safe_target
                    .split(' ')
                    .next()
                    .unwrap_or(&safe_target)
                    .to_string()
            });

        for pattern in &spec.ask {
            if wildcard_match_with_case(&target, pattern, platform.fold_case) {
                let grant_key = format!("custom:{}", pattern.trim());
                if !hits
                    .iter()
                    .any(|h| h.grant_key == grant_key && h.segment == safe_target)
                {
                    hits.push(AskHit {
                        rule: format!("自定义授权规则 \"{pattern}\""),
                        grant_key,
                        executable: exec.clone(),
                        why: format!(
                            "子命令 \"{safe_target}\" 命中 commandPolicy.ask 模式 \"{pattern}\"，需客户端确认后执行。"
                        ),
                        segment: safe_target.clone(),
                    });
                }
                break;
            }
        }

        if let Some(ref why) = segment.uninspectable_reason {
            let (grant_key, rule) = match segment.uninspectable_kind {
                UninspectableKind::Shell => (
                    "builtin:uninspectable_shell".to_string(),
                    "不可静态审计的嵌套 Shell 调用".to_string(),
                ),
                UninspectableKind::PwshMethodCall => (
                    "builtin:pwsh_method_call".to_string(),
                    "PowerShell .NET/COM 方法调用".to_string(),
                ),
                UninspectableKind::PwshEnvHijack => (
                    "builtin:pwsh_env_hijack".to_string(),
                    "修改 PowerShell 可执行搜索路径环境变量".to_string(),
                ),
            };
            if !hits
                .iter()
                .any(|h| h.grant_key == grant_key && h.segment == safe_target)
            {
                hits.push(AskHit {
                    rule,
                    grant_key,
                    executable: exec.clone(),
                    why: why.clone(),
                    segment: safe_target.clone(),
                });
            }
        }

        if spec.builtin_ask_enabled
            && let Some(b) = builtin_ask(segment, segment.effective_shell.unwrap_or(shell), platform)
        {
            let grant_key = b.grant_key.to_string();
            if !hits
                .iter()
                .any(|h| h.grant_key == grant_key && h.segment == safe_target)
            {
                hits.push(AskHit {
                    rule: b.rule.to_string(),
                    grant_key,
                    executable: b.executable,
                    why: b.why.to_string(),
                    segment: safe_target,
                });
            }
        }
    }

    if !hits.is_empty() {
        let matched_rule = if hits.len() == 1 {
            hits[0].rule.clone()
        } else {
            let mut rules: Vec<&str> = Vec::new();
            for h in &hits {
                if !rules.contains(&h.rule.as_str()) {
                    rules.push(&h.rule);
                }
            }
            rules.join(" + ")
        };
        let reason = hits
            .iter()
            .map(|h| format!("{}（{}）", h.rule, h.why))
            .collect::<Vec<_>>()
            .join("；");
        return Decision::Ask {
            reason,
            matched_rule,
            hits,
        };
    }

    Decision::Allow
}

/// 协议层闸门入口：
/// - `Allow` -> `None`
/// - `Ask` 且 `approved_by_user == true` -> `None`（已通过客户端弹窗授权）
/// - `Ask` 且 `approved_by_user == false` -> 返回拒绝响应（防止绕过主控直接投递执行器）
/// - `Deny` -> 始终返回拒绝响应
#[cfg(test)]
pub fn gate(
    policy: Option<&CommandPolicySpec>,
    command: &str,
    shell_kind: &str,
    id: Option<u64>,
    approved_by_user: bool,
) -> Option<serde_json::Value> {
    gate_with_scripts(policy, command, shell_kind, id, approved_by_user, None)
}

pub fn gate_with_scripts(
    policy: Option<&CommandPolicySpec>,
    command: &str,
    shell_kind: &str,
    id: Option<u64>,
    approved_by_user: bool,
    script_ctx: Option<ScriptInspectionContext<'_>>,
) -> Option<serde_json::Value> {
    let default_policy = CommandPolicySpec::default();
    match evaluate_for_platform_with_scripts(
        policy.unwrap_or(&default_policy),
        command,
        shell_kind,
        TargetPlatform::current(),
        script_ctx,
    ) {
        Decision::Allow => None,
        Decision::Ask { .. } if approved_by_user => None,
        Decision::Ask {
            reason,
            matched_rule,
            ..
        } => Some(crate::error_response(
            id,
            ask_unapproved_message(command, &matched_rule, &reason),
        )),
        Decision::Deny(message) => Some(crate::error_response(id, message)),
    }
}

// ── 话术 ─────────────────────────────────────────────────────────────────────

const GATE_COMMAND_ECHO_MAX_CHARS: usize = 200;

fn format_gate_command_echo(command: &str) -> String {
    let line_count = command.lines().count().max(1);
    let safe_full = crate::redact::redact_command(command);
    let single_line = if line_count > 1 || safe_full.contains(['\r', '\n']) {
        safe_full
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ↵ ")
    } else {
        safe_full
    };
    let mut chars = single_line.chars();
    let mut excerpt: String = chars.by_ref().take(GATE_COMMAND_ECHO_MAX_CHARS).collect();
    let truncated = chars.next().is_some();
    if truncated {
        excerpt.push_str("...");
    }
    match (line_count > 1, truncated) {
        (true, true) => format!(
            "命令摘要（共 {line_count} 行，前 {GATE_COMMAND_ECHO_MAX_CHARS} 字符）: {excerpt}"
        ),
        (true, false) => format!("命令摘要（共 {line_count} 行）: {excerpt}"),
        (false, true) => {
            format!("命令摘要（前 {GATE_COMMAND_ECHO_MAX_CHARS} 字符）: {excerpt}")
        }
        (false, false) => format!("命令摘要: {excerpt}"),
    }
}

fn fail_closed_message(command: &str, reason: &str) -> String {
    let cmd_echo = format_gate_command_echo(command);
    let safe_reason = crate::redact::redact_command(reason);
    format!(
        "命令被命令策略拒绝\n\
         原因: 命令无法解析（{safe_reason}）。闸门按 fail-closed 原则拒绝执行无法判定的命令。\n\
         替代方案: 请改写为直白命令——检查引号、括号与反引号是否配对，避免复杂引号嵌套、未知包装开关或动态变量拼接命令名。\n\
         {cmd_echo}"
    )
}

fn danger_message(command: &str, rule: &str, why: &str, alternative: &str) -> String {
    let cmd_echo = format_gate_command_echo(command);
    format!(
        "命令被命令策略拦截\n\
         命中规则: {rule}（内置危险命令硬拦截，不依赖用户配置）\n\
         原因: {why}\n\
         替代方案: {alternative}\n\
         {cmd_echo}"
    )
}

fn ask_unapproved_message(command: &str, rule: &str, reason: &str) -> String {
    let cmd_echo = format_gate_command_echo(command);
    let safe_reason = crate::redact::redact_command(reason);
    format!(
        "命令需客户端授权确认但未获批准\n\
         命中规则: {rule}\n\
         原因: {safe_reason}\n\
         替代方案: 请通过 Nexus MCP 桌面端审批小窗确认放行，或改用非破坏性替代方案。\n\
         {cmd_echo}"
    )
}

fn deny_message(command: &str, pattern: &str) -> String {
    let cmd_echo = format_gate_command_echo(command);
    format!(
        "命令被命令策略拦截\n\
         命中规则: 黑名单模式 \"{pattern}\"（config.json 的 commandPolicy.deny）\n\
         原因: 命令命中用户配置的黑名单规则。\n\
         替代方案: 如认为该命令应当放行，请让用户在系统设置中从 commandPolicy.deny 移除该模式。\n\
         {cmd_echo}"
    )
}

fn unmatched_message(command: &str, target: &str, allow: &[String]) -> String {
    let cmd_echo = format_gate_command_echo(command);
    let safe_target = crate::redact::redact_command(target);
    let shown = allow.len().min(MAX_ALLOW_PATTERNS_SHOWN);
    let listed = allow[..shown].join("、");
    let more = if allow.len() > shown {
        format!("（另有 {} 条未列出）", allow.len() - shown)
    } else {
        String::new()
    };
    let first_word = safe_target.split(' ').next().unwrap_or(&safe_target);
    format!(
        "命令被命令策略拦截\n\
         命中规则: 白名单未命中（onUnmatched=deny）\n\
         原因: 子命令 \"{safe_target}\" 未命中白名单（config.json 的 commandPolicy.allow），按 onUnmatched=deny 拒绝。\n\
         可用白名单前缀: {listed}{more}\n\
         替代方案: 请让用户在 commandPolicy.allow 里加入对应前缀（例如 \"{first_word} *\"），或把 onUnmatched 改为 \"allow\"。\n\
         {cmd_echo}"
    )
}

#[cfg(test)]
mod ticket05_gate_tests {
    use super::*;

    #[test]
    fn posix_short_flag_combos_and_c_followed_by_flags_do_not_bypass_gate() {
        let spec = CommandPolicySpec::default();
        let linux = TargetPlatform {
            is_windows: false,
            fold_case: false,
        };
        for cmd in [
            "bash -ce 'rm -rf /tmp/foo'",
            "sh -c -e 'rm -rf /tmp/foo'",
            "zsh -lc 'rm -rf /tmp/foo'",
            "bash -co pipefail 'rm -rf /tmp/foo'",
            "bash --command 'rm -rf /tmp/foo'",
            "bash --command='rm -rf /tmp/foo'",
            "bash -c -- 'rm -rf /tmp/foo'",
        ] {
            let dec = evaluate_for_platform(&spec, cmd, "bash", linux);
            assert!(
                matches!(dec, Decision::Ask { .. } | Decision::Deny(_)),
                "POSIX 包装绕过未被拦截: {cmd} => {dec:?}"
            );
        }
    }

    #[test]
    fn windows_cmd_splits_operators_and_retokenizes_subsegments() {
        let spec = CommandPolicySpec::default();
        let win = TargetPlatform {
            is_windows: true,
            fold_case: true,
        };
        for cmd in [
            r#"cmd /c echo "ok&del /s /q a.txt""#,
            r#"cmd /r "echo ok" "&& del /f *.txt""#,
            r#"cmd /k "echo ok|rmdir /s /q foo""#,
            r#"cmd /c "echo ok || del /f ../a.txt""#,
        ] {
            let dec = evaluate_for_platform(&spec, cmd, "git-bash", win);
            assert!(
                matches!(dec, Decision::Ask { .. } | Decision::Deny(_)),
                "Windows cmd 拆分后子段未被识别拦截: {cmd} => {dec:?}"
            );
        }
    }

    #[test]
    fn fail_closed_denies_unknown_switches_and_nested_quotes_with_redacted_error() {
        let spec = CommandPolicySpec::default();
        let win = TargetPlatform {
            is_windows: true,
            fold_case: true,
        };

        let nested_cmd = r#"TOKEN="top secret 123" cmd /c '""del a.txt""'"#;
        let dec1 = evaluate_for_platform(&spec, nested_cmd, "git-bash", win);
        match dec1 {
            Decision::Deny(msg) => {
                assert!(msg.contains("直白命令"), "报错应引导改写为直白命令: {msg}");
                assert!(!msg.contains("top secret 123"), "报错中命令未脱敏: {msg}");
            }
            other => panic!("复杂引号嵌套必须 fail-closed 拒绝，实际: {other:?}"),
        }

        let unknown_flag_cmd = r#"bash -Z -c 'echo sk-proj-1234567890abcdefghij'"#;
        let dec2 = evaluate_for_platform(&spec, unknown_flag_cmd, "git-bash", win);
        match dec2 {
            Decision::Deny(msg) => {
                assert!(msg.contains("直白命令"), "报错应引导改写为直白命令: {msg}");
                assert!(
                    !msg.contains("sk-proj-1234567890abcdefghij"),
                    "报错中第三方密钥未脱敏: {msg}"
                );
            }
            other => panic!("未知短开关必须 fail-closed 拒绝，实际: {other:?}"),
        }
    }

    #[test]
    fn gate_messages_frontload_reason_and_truncate_multiline_command_echo_with_line_count() {
        let mut body_lines = Vec::with_capacity(120);
        body_lines.push("TOKEN=\"heredoc secret 999\" sk-proj-1234567890abcdefghij".to_string());
        for i in 2..=119 {
            body_lines.push(format!("print('heredoc payload line {i:03} padding text')"));
        }
        body_lines.push("HEREDOC_TAIL_LINE_120".to_string());
        let body = body_lines.join("\n");

        // 1) fail-closed（未闭合 heredoc，共 121 行）
        let unclosed_cmd = format!("cat << 'EOF'\n{body}");
        let Decision::Deny(fail_closed_msg) =
            evaluate(&CommandPolicySpec::default(), &unclosed_cmd, "git-bash")
        else {
            panic!("未闭合长 heredoc 应 fail-closed 拒绝");
        };

        // 2) 内置危险表硬拦截
        let danger_cmd = format!("format c: && cat << 'EOF'\n{body}\nEOF");
        let Decision::Deny(danger_msg) =
            evaluate(&CommandPolicySpec::default(), &danger_cmd, "git-bash")
        else {
            panic!("format c: 应命中内置危险表");
        };

        // 3) 待审未获批（gate approved_by_user=false）
        let ask_cmd = format!("sh << 'EOF'\n{body}\nEOF");
        let ask_resp = gate(None, &ask_cmd, "git-bash", Some(1), false).expect("sh << 'EOF' 应待审拦截");
        let ask_msg = ask_resp["error"].as_str().unwrap().to_string();

        // 4) 黑名单拦截
        let mut deny_spec = CommandPolicySpec::default();
        deny_spec.deny.push("python3 *".to_string());
        let py_cmd = format!("python3 - << 'EOF'\n{body}\nEOF");
        let Decision::Deny(blacklist_msg) = evaluate(&deny_spec, &py_cmd, "git-bash") else {
            panic!("python3 应命中黑名单");
        };

        // 5) 白名单未命中拦截
        let mut allow_spec = CommandPolicySpec::default();
        allow_spec.allow.push("git *".to_string());
        let Decision::Deny(unmatched_msg) = evaluate(&allow_spec, &py_cmd, "git-bash") else {
            panic!("python3 应因未命中白名单被拦");
        };

        for (label, msg, expected_lines) in [
            ("fail_closed", &fail_closed_msg, 121usize),
            ("danger", &danger_msg, 122usize),
            ("ask_unapproved", &ask_msg, 122usize),
            ("blacklist", &blacklist_msg, 122usize),
            ("unmatched", &unmatched_msg, 122usize),
        ] {
            let reason_or_rule_pos = msg
                .find("命中规则:")
                .or_else(|| msg.find("原因:"))
                .unwrap_or_else(|| panic!("{label} 缺少原因或命中规则:\n{msg}"));
            let alt_pos = msg
                .find("替代方案:")
                .unwrap_or_else(|| panic!("{label} 缺少替代方案:\n{msg}"));
            let echo_pos = msg
                .find("命令摘要")
                .unwrap_or_else(|| panic!("{label} 缺少单行命令摘要字段:\n{msg}"));

            assert!(
                reason_or_rule_pos < echo_pos && alt_pos < echo_pos,
                "{label} 必须把原因/命中规则与替代方案置于命令回显之前:\n{msg}"
            );
            assert!(
                msg.contains(&format!("共 {expected_lines} 行")),
                "{label} 多行脚本摘要应标注总行数 {expected_lines}:\n{msg}"
            );
            assert!(
                !msg.contains("HEREDOC_TAIL_LINE_120") && msg.len() < 1_000,
                "{label} 长 heredoc 回显应单行截断，不得原样刷屏 (len={}):\n{msg}",
                msg.len()
            );
            assert!(
                !msg.contains("heredoc secret 999")
                    && !msg.contains("sk-proj-1234567890abcdefghij"),
                "{label} 命令摘要必须先完整脱敏再截断:\n{msg}"
            );
            // 命令摘要所在行本身必须是单行（其后不再有换行）
            assert!(
                !msg[echo_pos..].contains('\n'),
                "{label} 命令摘要必须是单行:\n{msg}"
            );
        }
    }
}
