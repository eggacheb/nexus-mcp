//! 缺失路径的只读「Did you mean」相似项排序算法（供 read 与 edit 共用）。
//!
//! 四级优先级（统一转小写，提取去扩展名 stem，无 stem 如 `.gitignore` 退回原名）：
//! 1. 大小写不敏感完全相等
//! 2. 同 stem 不同扩展名
//! 3. 子串包含（双方较短长度 >= 3，完整名或 stem 互为子串）
//! 4. stem 的 Levenshtein 编辑距离 <= typos（且长度差 <= typos），
//!    其中 `typos = len < 3 ? 0 : len < 5 ? 1 : 2`。
//!
//! 同级按完整小写名编辑距离升序、字典序升序决胜，最多返回 3 条。

use std::path::Path;

const MAX_SUGGESTIONS: usize = 3;

fn stem_lower(lower_name: &str) -> &str {
    Path::new(lower_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(lower_name)
}

fn typo_limit(len: usize) -> usize {
    if len < 3 {
        0
    } else if len < 5 {
        1
    } else {
        2
    }
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let m = a_chars.len();
    let n = b_chars.len();
    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }
    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0usize; n + 1];
    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            let cost = usize::from(a_chars[i - 1] != b_chars[j - 1]);
            curr[j] = (prev[j] + 1)
                .min(curr[j - 1] + 1)
                .min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

/// 从同级目录的合法候选中挑出最多 3 条最相似路径（相对沙箱根正斜杠，目录末尾带 `/`）。
pub(crate) fn rank_similar(
    target_name: &str,
    candidates: &[(String, bool)],
    rel_prefix: &str,
) -> Vec<String> {
    let target_lower = target_name.to_lowercase();
    if target_lower.is_empty() {
        return Vec::new();
    }
    let target_stem = stem_lower(&target_lower);
    let target_lower_len = target_lower.chars().count();
    let target_stem_len = target_stem.chars().count();
    let typos = typo_limit(target_stem_len);

    struct Scored {
        tier: u8,
        full_dist: usize,
        lower: String,
        display: String,
    }

    let mut scored: Vec<Scored> = Vec::new();
    for (raw_name, is_dir) in candidates {
        let cand_lower = raw_name.to_lowercase();
        let cand_stem = stem_lower(&cand_lower);
        let cand_lower_len = cand_lower.chars().count();
        let cand_stem_len = cand_stem.chars().count();

        let tier = if cand_lower == target_lower {
            Some(1)
        } else if cand_stem == target_stem {
            Some(2)
        } else if (target_lower_len.min(cand_lower_len) >= 3
            && (cand_lower.contains(&target_lower) || target_lower.contains(&cand_lower)))
            || (target_stem_len.min(cand_stem_len) >= 3
                && (cand_stem.contains(target_stem) || target_stem.contains(cand_stem)))
        {
            Some(3)
        } else if typos > 0
            && target_stem_len.abs_diff(cand_stem_len) <= typos
            && levenshtein(target_stem, cand_stem) <= typos
        {
            Some(4)
        } else {
            None
        };

        let Some(tier) = tier else {
            continue;
        };
        let full_dist = levenshtein(&target_lower, &cand_lower);
        let suffix = if *is_dir { "/" } else { "" };
        let display = if rel_prefix.is_empty() {
            format!("{raw_name}{suffix}")
        } else {
            format!("{rel_prefix}/{raw_name}{suffix}")
        };
        scored.push(Scored {
            tier,
            full_dist,
            lower: cand_lower,
            display,
        });
    }

    scored.sort_by(|a, b| {
        a.tier
            .cmp(&b.tier)
            .then_with(|| a.full_dist.cmp(&b.full_dist))
            .then_with(|| a.lower.cmp(&b.lower))
            .then_with(|| a.display.cmp(&b.display))
    });
    scored
        .into_iter()
        .take(MAX_SUGGESTIONS)
        .map(|s| s.display)
        .collect()
}

pub(crate) fn format_did_you_mean(suggestions: &[String]) -> Option<String> {
    if suggestions.is_empty() {
        return None;
    }
    let list = suggestions
        .iter()
        .map(|s| format!("- {s}"))
        .collect::<Vec<_>>()
        .join("\n");
    Some(format!("\nDid you mean:\n{list}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_tiers_and_cap_of_three_work_in_priority_order() {
        let candidates = vec![
            ("Config.TS".to_string(), false),   // tier 1: case-insensitive exact
            ("config.js".to_string(), false),   // tier 2: same stem diff ext
            ("config-dev.ts".to_string(), false), // tier 3: substring
            ("confix.ts".to_string(), false),   // tier 4: levenshtein <= 2
            ("unrelated.md".to_string(), false),
        ];
        let ranked = rank_similar("config.ts", &candidates, "src");
        assert_eq!(ranked, vec!["src/Config.TS", "src/config.js", "src/config-dev.ts"]);
    }

    #[test]
    fn typo_limit_thresholds_and_dotfile_stem_fallback() {
        assert_eq!(typo_limit(2), 0);
        assert_eq!(typo_limit(3), 1);
        assert_eq!(typo_limit(4), 1);
        assert_eq!(typo_limit(5), 2);
        assert_eq!(stem_lower(".gitignore"), ".gitignore");

        // len < 3 不做编辑距离容错
        let short_cands = vec![("ab.ts".to_string(), false), ("ac.ts".to_string(), false)];
        assert!(rank_similar("ax.ts", &short_cands, "").is_empty());

        // len = 4 容错 1：srct -> src/ (距离 1) 命中，但 sxyz -> src/ (距离 3) 不命中
        let dir_cands = vec![("src".to_string(), true), ("docs".to_string(), true)];
        assert_eq!(rank_similar("srct", &dir_cands, ""), vec!["src/"]);
        assert!(rank_similar("sxyz", &dir_cands, "").is_empty());

        // 点文件 .gitigore -> .gitignore (距离 1 <= 2)
        let dot_cands = vec![(".gitignore".to_string(), false)];
        assert_eq!(rank_similar(".gitigore", &dot_cands, ""), vec![".gitignore"]);
    }
}
