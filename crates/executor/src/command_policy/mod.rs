//! 命令闸门：bash / job_start 执行前的策略检查，拦截发生在 spawn 之前。
//!
//! 三层判定，顺序固定：
//! 1. 内置危险表（兜底 deny，不依赖用户配置）
//! 2. 黑名单（config deny 模式，命中即拒绝并说明规则）
//! 3. 白名单（config allow 模式，非空时未命中的子命令按 onUnmatched 处理，默认拒绝）
//!
//! 命令先拆成简单命令段再逐段判定：顶层运算符（`;` `\n` `&&` `||` `|` `&`）切段、
//! 子 shell `( ... )` 与 `$()`/反引号/进程替换内部递归检查、花括号组与控制流前导词剥离、
//! sudo/env 前导剥离、`VAR=value` 赋值剥离、trap 的 action 当 shell 源码递归。
//! 引号/括号不闭合或命令名是变量时按 fail-closed 拒绝。
//!
//! 已知局限（与 codex 的字面匹配哲学一致）：字面量判定看不见动态展开后的命令内容，
//! 动态命令名（首词含 `$`）一律 fail-closed；复杂数据流（管道输入喂给 rm 等）不在字面判定范围内。
//!
//! 复用来源（见票 08 与 NOTICE）：
//! - 通配匹配：opencode `packages/core/src/util/wildcard.ts`（MIT）零依赖改写
//! - 可执行名归一化：codex `shell-command/src/command_safety` 的 `executable_name_lookup_key` 形状
//! - 危险规则表：codex `command_safety/is_dangerous_command.rs` 与 `windows_dangerous_commands.rs`
//!   的 rm 谓词、cmd/PowerShell 删除类规则；format/diskpart/reg delete 为自写（codex 无对应规则）

use serde::{Deserialize, Serialize};

mod danger;
mod parser;
mod wrappers;
#[cfg(test)]
mod tests;

use self::danger::builtin_danger;
use self::parser::{SegmentCollector, ShellKind};

/// wrapper/替换体递归深度上限，超限按 fail-closed 拒绝（codex 同款上限）。
pub(super) const MAX_WRAPPER_DEPTH: usize = 8;

/// 命令策略（来自 config.json 的 commandPolicy，TS/Rust 侧原样透传进 bash/job_start 请求）。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CommandPolicySpec {
    /// 白名单：通配模式（如 "git push *"），非空时启用白名单
    pub allow: Vec<String>,
    /// 黑名单：通配模式，任一子命令命中即拒绝
    pub deny: Vec<String>,
    /// 白名单非空且子命令未命中时的处理
    pub on_unmatched: OnUnmatched,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnUnmatched {
    #[default]
    Deny,
    Allow,
}

/// 闸门判定结果。Deny 携带写给模型看的完整话术（被拦命令、命中规则、替代方案）。
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny(String),
}

/// 一条简单命令段：wrapper/赋值剥离后的词序列（首词是待执行的可执行名）。
pub(super) struct Segment {
    pub(super) words: Vec<String>,
}

// ── 通配匹配 ─────────────────────────────────────────────────────────────────

/// opencode util/wildcard.ts 的零依赖 Rust 移植。
/// `*` 匹配任意序列（含空格与空串）、`?` 匹配单个字符、其余字面量；
/// `\` 在两侧统一归一成 `/`；Windows 与 macOS（默认大小写不敏感 APFS）上 ASCII 大小写折叠。
/// 模式以 " *" 结尾时，裸前缀（无参数）也命中——对应 opencode 的 `" *" → "( .*)?"` 特例。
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
    // 末尾 " *" 拆成两个候选：裸前缀（无参数）与完整模式（带参数）
    if pattern.len() >= 2 && pattern[pattern.len() - 2] == ' ' && pattern[pattern.len() - 1] == '*' {
        let prefix = &pattern[..pattern.len() - 2];
        return match_wildcard(&text, prefix) || match_wildcard(&text, &pattern);
    }
    match_wildcard(&text, &pattern)
}

/// 经典单回溯通配匹配（贪心推进，失配回退到最后一个 `*` 的消费点）。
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

/// 可执行名归一化（borrowed from codex shell-command/src/command_safety）：
/// Windows 剥路径与盘符 → ASCII 小写 → 去 `.exe/.cmd/.bat/.com` 后缀；
/// macOS 剥 `/` 前缀并做 ASCII 小写折叠（防大小写不敏感 APFS 上 `RM -rf` 绕过危险表）。
pub fn executable_lookup_key(raw: &str) -> Option<String> {
    executable_lookup_key_for_platform(raw, cfg!(windows), cfg!(any(windows, target_os = "macos")))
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

// ── 命令拆分 ─────────────────────────────────────────────────────────────────


fn match_target(words: &[String]) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(words.len());
    for (index, word) in words.iter().enumerate() {
        if index == 0 {
            parts.push(executable_lookup_key(word).unwrap_or_else(|| word.clone()));
        } else {
            parts.push(word.clone());
        }
    }
    parts.join(" ")
}

/// 拒绝话术里最多列出多少条白名单前缀，防止话术过长
const MAX_ALLOW_PATTERNS_SHOWN: usize = 8;

/// 闸门入口：对一条 shell 命令行做内置危险检查与白/黑名单判定。
/// shell_kind 为 "git-bash" 或 "pwsh"（与 ShellSpec.kind 一致）。
pub fn evaluate(spec: &CommandPolicySpec, command: &str, shell_kind: &str) -> Decision {
    let shell = ShellKind::parse(shell_kind);
    let mut segments: Vec<Segment> = Vec::new();
    let mut collector = SegmentCollector {
        shell,
        out: &mut segments,
    };
    if let Err(reason) = collector.collect_segments(command, 0) {
        return Decision::Deny(fail_closed_message(command, &reason));
    }

    // 1. 内置危险表：兜底 deny，优先于任何用户配置
    for segment in &segments {
        if let Some((rule, why, alternative)) = builtin_danger(&segment.words, shell) {
            return Decision::Deny(danger_message(command, rule, why, alternative));
        }
    }

    // 2. 黑名单：任一子命令命中任一模式即拒绝
    for segment in &segments {
        let target = match_target(&segment.words);
        for pattern in &spec.deny {
            if wildcard_match(&target, pattern) {
                return Decision::Deny(deny_message(command, pattern));
            }
        }
    }

    // 3. 白名单：非空时每条子命令都必须命中
    if !spec.allow.is_empty() {
        let mut unmatched: Option<String> = None;
        for segment in &segments {
            let target = match_target(&segment.words);
            if !spec.allow.iter().any(|pattern| wildcard_match(&target, pattern)) {
                unmatched = Some(target);
                break;
            }
        }
        if let Some(target) = unmatched {
            return match spec.on_unmatched {
                OnUnmatched::Deny => {
                    Decision::Deny(unmatched_message(command, &target, &spec.allow))
                }
                OnUnmatched::Allow => Decision::Allow,
            };
        }
    }

    Decision::Allow
}

/// 协议层闸门入口：放行返回 None；拒绝返回统一格式的协议错误响应（ok:false），
/// bash 与 job_start 共用，保证拒绝行为与话术一致。
pub fn gate(
    policy: Option<&CommandPolicySpec>,
    command: &str,
    shell_kind: &str,
    id: Option<u64>,
) -> Option<serde_json::Value> {
    let default_policy = CommandPolicySpec::default();
    match evaluate(policy.unwrap_or(&default_policy), command, shell_kind) {
        Decision::Allow => None,
        Decision::Deny(message) => Some(crate::error_response(id, message)),
    }
}

// ── 话术 ─────────────────────────────────────────────────────────────────────

fn fail_closed_message(command: &str, reason: &str) -> String {
    format!(
        "命令被命令策略拒绝: {command}\n\
         原因: 命令无法解析（{reason}）。闸门按 fail-closed 原则拒绝执行无法判定的命令。\n\
         替代方案: 检查引号、括号与反引号是否配对；不要用变量或命令替换拼接命令名，直接写命令字面量。"
    )
}

fn danger_message(command: &str, rule: &str, why: &str, alternative: &str) -> String {
    format!(
        "命令被命令策略拦截: {command}\n\
         命中规则: {rule}（内置危险命令拦截，不依赖用户配置）\n\
         原因: {why}\n\
         替代方案: {alternative}"
    )
}

fn deny_message(command: &str, pattern: &str) -> String {
    format!(
        "命令被命令策略拦截: {command}\n\
         命中规则: 黑名单模式 \"{pattern}\"（config.json 的 commandPolicy.deny）\n\
         替代方案: 如认为该命令应当放行，请让用户调整 config.json：从 commandPolicy.deny 移除该模式，或把更精确的安全前缀加入 commandPolicy.allow。"
    )
}

fn unmatched_message(command: &str, target: &str, allow: &[String]) -> String {
    let shown = allow.len().min(MAX_ALLOW_PATTERNS_SHOWN);
    let listed = allow[..shown].join("、");
    let more = if allow.len() > shown {
        format!("（另有 {} 条未列出）", allow.len() - shown)
    } else {
        String::new()
    };
    let first_word = target.split(' ').next().unwrap_or(target);
    format!(
        "命令被命令策略拦截: {command}\n\
         原因: 子命令 \"{target}\" 未命中白名单（config.json 的 commandPolicy.allow），按 onUnmatched=deny 拒绝。\n\
         可用白名单前缀: {listed}{more}\n\
         替代方案: 请让用户在 commandPolicy.allow 里加入对应前缀（例如 \"{first_word} *\"），或把 onUnmatched 改为 \"allow\"。"
    )
}
