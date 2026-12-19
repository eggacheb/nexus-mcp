//! 执行层与主控共享的统一凭据脱敏引擎：
//! 覆盖配置密钥、运行期固定令牌（`local_panel_token` / `remoteAdminToken`）、Nexus 前缀、
//! `Bearer` / `Basic`、URL userinfo、JSON/YAML 冒号凭据、常见第三方密钥、SSH 私钥块及带空格的引号值。

use std::sync::OnceLock;

use regex::{Captures, Regex};

/// 任务概览与上限报错中单条命令摘要的最大字符数
const MAX_COMMAND_SUMMARY_CHARS: usize = 80;
/// 完整命令无损脱敏后的安全上限（32 KiB 字符）
const MAX_COMMAND_FULL_CHARS: usize = 32_768;

struct RedactPatterns {
    ssh_private_key_closed: Regex,
    ssh_private_key_unclosed: Regex,
    bearer: Regex,
    basic: Regex,
    url_userinfo: Regex,
    nexus_prefix: Regex,
    third_party_key: Regex,
    media_link: Regex,
    kv_equals: Regex,
    json_colon: Regex,
    yaml_colon: Regex,
    auth_word: Regex,
}

fn patterns() -> &'static RedactPatterns {
    static PATS: OnceLock<RedactPatterns> = OnceLock::new();
    PATS.get_or_init(|| RedactPatterns {
        ssh_private_key_closed: Regex::new(
            r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
        )
        .unwrap(),
        ssh_private_key_unclosed: Regex::new(
            r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[^\r\n]*(?:\r?\n[A-Za-z0-9+/=\s-]{1,})*",
        )
        .unwrap(),
        bearer: Regex::new(r"(?i)\bBearer\s+[A-Za-z0-9._~+/=-]+").unwrap(),
        basic: Regex::new(r"(?i)\bBasic\s+[A-Za-z0-9+/=]{4,}").unwrap(),
        url_userinfo: Regex::new(r#"([a-zA-Z][a-zA-Z0-9+.-]*://)([^/\s?#'"@]+)@"#).unwrap(),
        nexus_prefix: Regex::new(
            r"(?:nexus_(?:at|rt|secret|code|node)_|nxp1_|nxn_|nxs_|nxprobe_|ps_|ksec_)[A-Za-z0-9._~+/=-]+",
        )
        .unwrap(),
        third_party_key: Regex::new(
            r"(?x)
            \bsk-(?:proj-|ant-|live-|test-)?[A-Za-z0-9_-]{16,}\b
            | \b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b
            | \bgithub_pat_[A-Za-z0-9_]{20,}\b
            | \b(?:AKIA|ASIA|ABIA|ACCA)[0-9A-Z]{16}\b
            | \bAIza[0-9A-Za-z_-]{20,}\b
            | \bxox[baprs]-[0-9A-Za-z-]{10,}\b
            | \bglpat-[A-Za-z0-9_-]{16,}\b
            ",
        )
        .unwrap(),
        media_link: Regex::new(r"/media/[A-Za-z0-9_-]{16,}").unwrap(),
        kv_equals: Regex::new(
            r#"(?i)((?:--)?[A-Za-z0-9_-]*?(?:token|password|passwd|secret|api[_-]?key|apikey|access[_-]?key|private[_-]?key|credential|cookie|auth[_-]?token|authorization)\b|\b(?:--)?auth)\s*=\s*(\\"(?:[^"\\]|\\\\.)*\\"|"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|\[REDACTED\]|[^\s"'&;,)}\]]+)"#,
        )
        .unwrap(),
        json_colon: Regex::new(
            r#"(?i)("(?:[^"\\]*?(?:token|password|passwd|secret|api[_-]?key|apikey|access[_-]?key|private[_-]?key|authorization|credential|cookie)[^"\\]*)"\s*:\s*)"(?:[^"\\]|\\.)*""#,
        )
        .unwrap(),
        yaml_colon: Regex::new(
            r#"(?im)^(\s*[A-Za-z0-9_.-]*?(?:token|password|passwd|secret|api[_-]?key|apikey|access[_-]?key|private[_-]?key|authorization|credential|cookie)[A-Za-z0-9_.-]*\s*:\s*)("(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|[^\s#,\r\n{}\[\]]+)"#,
        )
        .unwrap(),
        auth_word: Regex::new(r"(?i)authorization").unwrap(),
    })
}

fn is_benign_yaml_scalar(val: &str) -> bool {
    let trimmed = val.trim();
    matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "" | "true" | "false" | "null" | "~" | "***" | "[redacted]" | "\"***\"" | "'***'"
    ) || trimmed.bytes().all(|b| b.is_ascii_digit())
}

/// 统一脱敏入口：按先显式密钥（长优先）再全类正则规则的顺序遮蔽凭据。
pub fn redact_text_with_secrets(raw: &str, secrets: &[String]) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let mut out = raw.to_string();
    if !secrets.is_empty() {
        let mut sorted: Vec<&str> = secrets
            .iter()
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .collect();
        sorted.sort_by_key(|s| std::cmp::Reverse(s.len()));
        for sec in sorted {
            if out.contains(sec) {
                out = out.replace(sec, "***");
            }
        }
    }

    let p = patterns();
    out = p
        .ssh_private_key_closed
        .replace_all(&out, "[REDACTED PRIVATE KEY]")
        .into_owned();
    out = p
        .ssh_private_key_unclosed
        .replace_all(&out, "[REDACTED PRIVATE KEY]")
        .into_owned();
    out = p.bearer.replace_all(&out, "Bearer ***").into_owned();
    out = p.basic.replace_all(&out, "Basic ***").into_owned();
    out = p
        .url_userinfo
        .replace_all(&out, "${1}[REDACTED]@")
        .into_owned();
    out = p.nexus_prefix.replace_all(&out, "***").into_owned();
    out = p.third_party_key.replace_all(&out, "***").into_owned();
    out = p.media_link.replace_all(&out, "/media/***").into_owned();
    out = p
        .kv_equals
        .replace_all(&out, |caps: &Captures<'_>| {
            let val = caps[2].trim();
            if matches!(
                val,
                "***" | "\"***\"" | "'***'" | "[REDACTED]" | "\"[REDACTED]\"" | "'[REDACTED]'"
            ) {
                caps[0].to_string()
            } else {
                format!("{}=***", &caps[1])
            }
        })
        .into_owned();
    out = p
        .json_colon
        .replace_all(&out, |caps: &Captures<'_>| format!("{}\"***\"", &caps[1]))
        .into_owned();
    out = p
        .yaml_colon
        .replace_all(&out, |caps: &Captures<'_>| {
            let val = &caps[2];
            if is_benign_yaml_scalar(val) {
                caps[0].to_string()
            } else {
                format!("{}***", &caps[1])
            }
        })
        .into_owned();
    out = p.auth_word.replace_all(&out, "auth-hdr").into_owned();
    out
}

/// 扫描所有截断省略标记两侧，清理可能被硬切半截的凭据前缀或已知密钥残片。
pub fn scrub_boundary_secret_fragments(text: &str, secrets: &[String]) -> String {
    const MARKER_PREFIX: &str = "\n... [omitted ";
    const MARKER_SUFFIX: &str = "] ...\n";

    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut seen_marker = false;

    while let Some(start) = rest.find(MARKER_PREFIX) {
        let Some(rel_end) = rest[start..].find(MARKER_SUFFIX) else {
            break;
        };
        let end = start + rel_end + MARKER_SUFFIX.len();
        let piece = &rest[..start];
        let marker = &rest[start..end];
        let cleaned = if seen_marker {
            let lead_clean = scrub_leading_fragment(piece, secrets);
            scrub_trailing_fragment(&lead_clean, secrets)
        } else {
            scrub_trailing_fragment(piece, secrets)
        };
        out.push_str(&cleaned);
        out.push_str(marker);
        rest = &rest[end..];
        seen_marker = true;
    }

    if !seen_marker {
        return text.to_string();
    }
    out.push_str(&scrub_leading_fragment(rest, secrets));
    out
}

fn looks_like_truncated_secret_token(tok: &str, secrets: &[String]) -> bool {
    let trimmed = tok.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | ')' | ']' | '}'));
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let prefixes = [
        "sk-",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "akia",
        "asia",
        "abia",
        "acca",
        "aiza",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xoxr-",
        "xoxs-",
        "glpat-",
        "nexus_at_",
        "nexus_rt_",
        "nexus_secret_",
        "nexus_code_",
        "nexus_node_",
        "nxp1_",
        "nxn_",
        "nxs_",
        "nxprobe_",
        "ps_",
        "ksec_",
        "-----begin",
    ];
    if prefixes.iter().any(|p| lower.starts_with(p)) {
        return true;
    }
    if let Some(eq) = trimmed.find('=') {
        let key = trimmed[..eq]
            .trim_start_matches(['-', '"', '\''])
            .to_ascii_lowercase();
        if [
            "token",
            "password",
            "passwd",
            "secret",
            "key",
            "auth",
            "credential",
            "cookie",
        ]
        .iter()
        .any(|kw| key.contains(kw))
        {
            return true;
        }
    }
    // 检查是否为已知密钥的截断前后缀残片（长度 >= 6）
    if trimmed.len() >= 6 {
        for sec in secrets {
            if sec.len() >= 6 && (sec.starts_with(trimmed) || sec.ends_with(trimmed)) {
                return true;
            }
        }
    }
    false
}

fn scrub_trailing_fragment(head: &str, secrets: &[String]) -> String {
    let cut = head
        .rfind(|c: char| c.is_whitespace())
        .map(|i| i + head[i..].chars().next().map_or(1, char::len_utf8))
        .unwrap_or(0);
    let last_tok = &head[cut..];
    if looks_like_truncated_secret_token(last_tok, secrets) {
        format!("{}***", &head[..cut])
    } else {
        head.to_string()
    }
}

fn scrub_leading_fragment(tail: &str, secrets: &[String]) -> String {
    let cut = tail
        .find(|c: char| c.is_whitespace())
        .unwrap_or(tail.len());
    let first_tok = &tail[..cut];
    if looks_like_truncated_secret_token(first_tok, secrets) {
        format!("***{}", &tail[cut..])
    } else {
        tail.to_string()
    }
}

// ── 命令行词法感知脱敏（支持带空格的引号值，并叠合统一正则脱敏规则）────────────

fn is_sensitive_kv_key(key: &str) -> bool {
    let key_lower = key
        .trim_start_matches(['-', '"', '\''])
        .to_ascii_lowercase();
    [
        "token",
        "password",
        "passwd",
        "secret",
        "key",
        "auth",
        "credential",
        "cookie",
    ]
    .iter()
    .any(|kw| key_lower.contains(kw))
}

fn redact_single_command_token(raw: &str, redact_next: &mut bool) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("authorization") {
        // 如果整个引号段同时包含了 `Authorization: Bearer ...`，不再误吃下一个独立参数（如 URL）
        let quoted_whole = (raw.starts_with('\'') && raw.ends_with('\'') && raw.len() >= 2)
            || (raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2);
        if !quoted_whole {
            *redact_next = true;
        }
        return "[REDACTED]".to_string();
    }
    let stripped = lower.trim_matches(|c: char| matches!(c, '"' | '\'' | ':' | ';'));
    if stripped == "bearer" || stripped == "basic" {
        let out = if *redact_next {
            "[REDACTED]".to_string()
        } else if stripped == "bearer" {
            "Bearer".to_string()
        } else {
            "Basic".to_string()
        };
        *redact_next = true;
        return out;
    }
    if *redact_next {
        *redact_next = false;
        return "[REDACTED]".to_string();
    }
    if matches!(
        stripped,
        "--token"
            | "--password"
            | "--passwd"
            | "--secret"
            | "--api-key"
            | "--apikey"
            | "--access-token"
            | "--auth"
            | "--user"
            | "-u"
            | "-p"
    ) {
        *redact_next = true;
        return raw.to_string();
    }
    if let Some(scheme_pos) = raw.find("://") {
        let after_scheme = &raw[scheme_pos + 3..];
        let authority_end = after_scheme
            .find(['/', '?', '#', '\'', '"'])
            .unwrap_or(after_scheme.len());
        if let Some(at_pos) = after_scheme[..authority_end].find('@') {
            let prefix = &raw[..scheme_pos + 3];
            let host_rest = &after_scheme[at_pos + 1..];
            return format!("{prefix}[REDACTED]@{host_rest}");
        }
    }
    if let Some(eq) = raw.find('=') {
        let key = &raw[..eq];
        if is_sensitive_kv_key(key) {
            let val = &raw[eq + 1..];
            let trailing_quote =
                if (key.starts_with('"') || val.starts_with('"')) && val.ends_with('"') {
                    "\""
                } else if (key.starts_with('\'') || val.starts_with('\'')) && val.ends_with('\'') {
                    "'"
                } else {
                    ""
                };
            let leading_quote =
                if !key.starts_with(['"', '\'']) && val.starts_with('"') && val.ends_with('"') {
                    "\""
                } else if !key.starts_with(['"', '\''])
                    && val.starts_with('\'')
                    && val.ends_with('\'')
                {
                    "'"
                } else {
                    ""
                };
            return format!("{key}={leading_quote}[REDACTED]{trailing_quote}");
        }
    }
    raw.to_string()
}

/// 按空白分段但保持引号内空格不拆分，使 `TOKEN="a b"` 与 `--token "a b"` 作为完整词元被遮蔽。
fn scan_command_tokens_preserving_whitespace(command: &str) -> String {
    let mut out = String::with_capacity(command.len().min(MAX_COMMAND_FULL_CHARS + 32));
    let mut redact_next = false;
    let bytes = command.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        let ch = command[i..].chars().next().unwrap();
        if ch.is_whitespace() {
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let start = i;
        let mut in_quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = in_quote {
                if q == b'"' && b == b'\\' && i + 1 < bytes.len() {
                    let esc_len = command[i + 1..].chars().next().map_or(0, char::len_utf8);
                    i += 1 + esc_len;
                    continue;
                }
                if b == q {
                    in_quote = None;
                    i += 1;
                } else {
                    let c = command[i..].chars().next().unwrap();
                    i += c.len_utf8();
                }
            } else {
                let c = command[i..].chars().next().unwrap();
                if c.is_whitespace() {
                    break;
                }
                if b == b'"' || b == b'\'' {
                    in_quote = Some(b);
                }
                i += c.len_utf8();
            }
        }
        let token = &command[start..i];
        out.push_str(&redact_single_command_token(token, &mut redact_next));
    }
    out
}

/// 保留原始多行结构与缩进的完整命令脱敏（上限 32,768 字符），供面板、抽屉与闸门报错复用。
pub fn redact_command(command: &str) -> String {
    let token_redacted = scan_command_tokens_preserving_whitespace(command);
    let unified = redact_text_with_secrets(&token_redacted, &[]);
    let mut out_chars = unified.chars();
    let mut bounded: String = out_chars.by_ref().take(MAX_COMMAND_FULL_CHARS).collect();
    if out_chars.next().is_some() {
        bounded.push_str("\n... [truncated]");
    }
    bounded
}

/// 按统一脱敏规则清洗单行命令摘要：折叠空白并截断到 80 字符。
pub fn redact_command_summary(command: &str) -> String {
    let token_redacted = scan_command_tokens_preserving_whitespace(command);
    let unified = redact_text_with_secrets(&token_redacted, &[]);
    let joined = unified.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = joined.chars();
    let mut summary: String = chars.by_ref().take(MAX_COMMAND_SUMMARY_CHARS).collect();
    if chars.next().is_some() {
        summary.push_str("...");
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_redaction_covers_all_credential_classes() {
        let secrets = vec![
            "cfg_token_1234567890".to_string(),
            "local_panel_tok_abcdef".to_string(),
            "remote_admin_tok_987654321".to_string(),
        ];
        let raw = concat!(
            "cfg=cfg_token_1234567890 panel=local_panel_tok_abcdef remote=remote_admin_tok_987654321\n",
            "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig\n",
            "Proxy-Auth: Basic dXNlcjpzZWNyZXRwYXNz\n",
            "nexus=nexus_at_secret123456 nxp=nxp1_abcdef123456\n",
            "openai=sk-proj-1234567890abcdefghij\n",
            "gh=ghp_1234567890abcdefghij1234567890\n",
            "ghpat=github_pat_1234567890_abcdefghijklmnop\n",
            "aws=AKIAIOSFODNN7EXAMPLE\n",
            "TOKEN=\"hello secret world\" API_KEY='two words key'\n",
            "{\"api_key\": \"json secret val\", \"tokenHidden\": true}\n",
            "password: yaml_secret_value\n",
            "enabled_token: false\n",
            "-----BEGIN OPENSSH PRIVATE KEY-----\n",
            "b3BlbnNzaC1rZXktdjEAAAAABG5vbmU=\n",
            "-----END OPENSSH PRIVATE KEY-----\n"
        );
        let out = redact_text_with_secrets(raw, &secrets);
        for forbidden in [
            "cfg_token_1234567890",
            "local_panel_tok_abcdef",
            "remote_admin_tok_987654321",
            "eyJhbGciOiJIUzI1NiJ9",
            "dXNlcjpzZWNyZXRwYXNz",
            "nexus_at_secret123456",
            "nxp1_abcdef123456",
            "sk-proj-1234567890abcdefghij",
            "ghp_1234567890abcdefghij1234567890",
            "github_pat_1234567890_abcdefghijklmnop",
            "AKIAIOSFODNN7EXAMPLE",
            "hello secret world",
            "two words key",
            "json secret val",
            "yaml_secret_value",
            "b3BlbnNzaC1rZXktdjEAAAAABG5vbmU=",
        ] {
            assert!(!out.contains(forbidden), "凭据未脱敏: {forbidden}\n输出:\n{out}");
        }
        assert!(
            out.contains("\"tokenHidden\": true"),
            "布尔 JSON 字段不应被误改: {out}"
        );
        assert!(
            out.contains("enabled_token: false"),
            "布尔 YAML 字段不应被误改: {out}"
        );
        assert!(out.contains("[REDACTED PRIVATE KEY]"));
    }

    #[test]
    fn redact_command_masks_quoted_values_with_spaces_and_basic_auth() {
        let cmd = r#"TOKEN="a b c" cli --password "my pass word" -H 'Authorization: Basic dXNlcjpwYXNz' && echo ok"#;
        let red = redact_command(cmd);
        assert!(!red.contains("a b c"), "带空格引号值未完整遮蔽: {red}");
        assert!(!red.contains("my pass word"), "CLI 标志带空格引号值未遮蔽: {red}");
        assert!(!red.contains("dXNlcjpwYXNz"), "Basic 凭据未遮蔽: {red}");
        assert!(red.contains("echo ok"));
    }

    #[test]
    fn utf8_multibyte_whitespace_and_escaped_cjk_never_panic_and_scrub_ps_and_multi_markers() {
        // 双引号内反斜杠紧跟多字节汉字，不得触发 UTF-8 切片 panic
        let cjk_cmd = "echo \"\\中\" TOKEN=\"中文 密钥\"";
        let red_cjk = redact_command(cjk_cmd);
        assert!(red_cjk.contains("\\中"));
        assert!(!red_cjk.contains("中文 密钥"));

        // 全角空格 U+3000 紧邻省略标记 + ps_ 残片 + 多标记循环清理
        let multi = "前缀\u{3000}ps_half_cut\n... [omitted 10 bytes] ...\nsk-proj-cut 中间\u{3000}ghp_cut2\n... [omitted 5 bytes] ...\nAKIA1234 尾";
        let scrubbed = scrub_boundary_secret_fragments(multi, &[]);
        assert!(!scrubbed.contains("ps_half_cut"), "ps_ 残片未清理: {scrubbed}");
        assert!(!scrubbed.contains("sk-proj-cut"), "首标记后残片未清理: {scrubbed}");
        assert!(!scrubbed.contains("ghp_cut2"), "次标记前残片未清理: {scrubbed}");
        assert!(!scrubbed.contains("AKIA1234"), "次标记后残片未清理: {scrubbed}");
    }
}
