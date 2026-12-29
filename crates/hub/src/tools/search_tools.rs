use std::collections::HashSet;
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::BuiltinToolsEnv;
use super::formatting::{
    check_allowed_keys, fail_result, lexical_resolve_cross_os, ok_result, opt_bool, opt_str,
    opt_u64_range, req_str, resolve_execution_target_required, unwrap_exec_response,
    validate_tool_path_input,
};
use super::sandbox_gate::{PathTargetHint, resolve_or_approve_access_root};
use super::schemas::{MAX_GREP_CONTEXT, MAX_SEARCH_LIMIT};

fn has_regex_meta(pat: &str) -> bool {
    pat.chars().any(|c| {
        matches!(
            c,
            '(' | ')' | '[' | ']' | '{' | '}' | '.' | '$' | '^' | '+' | '*' | '?' | '\\' | '|'
        )
    })
}

pub(super) async fn exec_glob(env: &BuiltinToolsEnv<'_>, args: &Map<String, Value>) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(args, &["pattern", "path", "hidden", "limit", "target_id"])
    {
        return (fail_result(e), None);
    }
    let pattern = match req_str(args, "pattern") {
        Ok(s) => s,
        Err(e) => return (fail_result(e), None),
    };
    let search_path = match opt_str(args, "path") {
        Ok(Some(raw)) => match validate_tool_path_input(raw) {
            Ok(s) => Some(s),
            Err(e) => return (fail_result(e), None),
        },
        Ok(None) => None,
        Err(e) => return (fail_result(e), None),
    };
    let hidden = match opt_bool(args, "hidden") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let limit = match opt_u64_range(args, "limit", 1, MAX_SEARCH_LIMIT) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let target_id = match opt_str(args, "target_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };

    let resolved =
        match resolve_execution_target_required(env.config, env.session, target_id, "target_id") {
            Ok(r) => r,
            Err(e) => return (fail_result(e), None),
        };
    let tid = resolved.target_id.clone();
    let dir = lexical_resolve_cross_os(&resolved.root, search_path.as_deref().unwrap_or("."));
    let effective_root = match resolve_or_approve_access_root(
        env,
        "glob",
        &resolved,
        &dir,
        false,
        PathTargetHint::Directory,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return (fail_result(e), tid),
    };

    let mut payload = json!({
        "op": "glob",
        "root": effective_root,
        "path": dir,
        "pattern": pattern,
    });
    if let Some(obj) = payload.as_object_mut() {
        if let Some(h) = hidden {
            obj.insert("hidden".into(), json!(h));
        }
        if let Some(l) = limit {
            obj.insert("max_results".into(), json!(l));
        }
    }

    let resp = match unwrap_exec_response(
        "glob",
        env.router
            .exec(&resolved.node_id, payload, Duration::from_secs(30))
            .await,
    ) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), tid),
    };

    let paths: Vec<&str> = resp
        .get("paths")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    if paths.is_empty() {
        let rec_hint = if !pattern.contains('/') && !pattern.contains('\\') && !pattern.contains("**")
        {
            format!("；该模式仅匹配搜索起点顶层，递归匹配请用 **/{pattern}")
        } else {
            String::new()
        };
        return (
            ok_result(format!(
                "没有匹配「{pattern}」的文件（已遵守 .gitignore{rec_hint}）。"
            )),
            tid,
        );
    }

    let total_matches = resp
        .get("total_matches")
        .and_then(Value::as_u64)
        .unwrap_or(paths.len() as u64);
    let truncated = resp.get("truncated").and_then(Value::as_bool).unwrap_or(false);
    let mut text = paths.join("\n");
    if truncated {
        text.push_str(&format!(
            "\n\n共 {total_matches} 个匹配，按修改时间从新到旧显示前 {} 个，还有更多未显示；用更具体的 pattern、指定 path 或增大 limit 缩小或展开范围。",
            paths.len()
        ));
    } else {
        text.push_str(&format!("\n\n共 {total_matches} 个匹配。"));
    }
    (ok_result(text), tid)
}

pub(super) async fn exec_grep(env: &BuiltinToolsEnv<'_>, args: &Map<String, Value>) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(
        args,
        &[
            "pattern",
            "path",
            "glob",
            "ignore_case",
            "literal",
            "hidden",
            "output_mode",
            "context",
            "limit",
            "target_id",
        ],
    ) {
        return (fail_result(e), None);
    }
    let pattern = match req_str(args, "pattern") {
        Ok(s) => s,
        Err(e) => return (fail_result(e), None),
    };
    let search_path = match opt_str(args, "path") {
        Ok(Some(raw)) => match validate_tool_path_input(raw) {
            Ok(s) => Some(s),
            Err(e) => return (fail_result(e), None),
        },
        Ok(None) => None,
        Err(e) => return (fail_result(e), None),
    };
    let glob_pat = match opt_str(args, "glob") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let ignore_case = match opt_bool(args, "ignore_case") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let literal = match opt_bool(args, "literal") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let hidden = match opt_bool(args, "hidden") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let output_mode = match opt_str(args, "output_mode") {
        Ok(None) => "content",
        Ok(Some(m @ ("content" | "files_with_matches" | "count"))) => m,
        Ok(Some(other)) => return (fail_result(format!("不支持的 output_mode: {other}")), None),
        Err(e) => return (fail_result(e), None),
    };
    let context = match opt_u64_range(args, "context", 0, MAX_GREP_CONTEXT) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let limit = match opt_u64_range(args, "limit", 1, MAX_SEARCH_LIMIT) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let target_id = match opt_str(args, "target_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };

    let resolved =
        match resolve_execution_target_required(env.config, env.session, target_id, "target_id") {
            Ok(r) => r,
            Err(e) => return (fail_result(e), None),
        };
    let tid = resolved.target_id.clone();
    let dir = lexical_resolve_cross_os(&resolved.root, search_path.as_deref().unwrap_or("."));
    let effective_root = match resolve_or_approve_access_root(
        env,
        "grep",
        &resolved,
        &dir,
        false,
        PathTargetHint::FileOrDir,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return (fail_result(e), tid),
    };

    let mut payload = json!({
        "op": "grep",
        "root": effective_root,
        "path": dir,
        "pattern": pattern,
        "output_mode": output_mode,
    });
    if let Some(obj) = payload.as_object_mut() {
        if let Some(g) = glob_pat {
            obj.insert("glob".into(), json!(g));
        }
        if let Some(ic) = ignore_case {
            obj.insert("ignore_case".into(), json!(ic));
        }
        if let Some(lit) = literal {
            obj.insert("literal".into(), json!(lit));
        }
        if let Some(h) = hidden {
            obj.insert("hidden".into(), json!(h));
        }
        if let Some(c) = context {
            obj.insert("context".into(), json!(c));
        }
        if let Some(l) = limit {
            obj.insert("max_results".into(), json!(l));
        }
    }

    let resp = match unwrap_exec_response(
        "grep",
        env.router
            .exec(&resolved.node_id, payload, Duration::from_secs(30))
            .await,
    ) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), tid),
    };

    let zero_match_hint = || -> String {
        let lit_hint = if literal != Some(true) && has_regex_meta(pattern) {
            "；pattern 含正则元字符，若想按原文搜索请传 literal: true"
        } else {
            ""
        };
        format!("没有匹配「{pattern}」的内容（已遵守 .gitignore；可尝试 ignore_case 或放宽 pattern{lit_hint}）。")
    };

    let truncated = resp.get("truncated").and_then(Value::as_bool).unwrap_or(false);

    if output_mode == "files_with_matches" {
        let files: Vec<&str> = resp
            .get("files")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if files.is_empty() {
            return (ok_result(zero_match_hint()), tid);
        }
        let mut body = files.join("\n");
        if truncated {
            body.push_str(&format!(
                "\n\n已显示前 {} 个匹配文件，还有更多未显示；用 glob 参数限定文件类型、指定 path 缩小搜索范围，或换更精确的 pattern。",
                files.len()
            ));
        } else {
            body.push_str(&format!("\n\n共 {} 个匹配文件。", files.len()));
        }
        return (ok_result(body), tid);
    }

    if output_mode == "count" {
        let counts = resp.get("counts").and_then(Value::as_array);
        let Some(counts_arr) = counts.filter(|a| !a.is_empty()) else {
            return (ok_result(zero_match_hint()), tid);
        };
        let mut sum_counts = 0u64;
        let mut lines = Vec::with_capacity(counts_arr.len());
        for item in counts_arr {
            let p = item.get("path").and_then(Value::as_str).unwrap_or("");
            let c = item.get("count").and_then(Value::as_u64).unwrap_or(0);
            sum_counts += c;
            lines.push(format!("{p}: {c}"));
        }
        let total_matches = resp
            .get("total_matches")
            .and_then(Value::as_u64)
            .unwrap_or(sum_counts);
        let mut body = lines.join("\n");
        if truncated {
            body.push_str(&format!(
                "\n\n已显示前 {} 个匹配文件（已统计 {total_matches} 处匹配），还有更多未显示；用 glob 参数限定文件类型、指定 path 缩小搜索范围，或换更精确的 pattern。",
                counts_arr.len()
            ));
        } else {
            body.push_str(&format!(
                "\n\n共 {total_matches} 处匹配，分布于 {} 个文件。",
                counts_arr.len()
            ));
        }
        return (ok_result(body), tid);
    }

    let Some(matches_arr) = resp
        .get("matches")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    else {
        return (ok_result(zero_match_hint()), tid);
    };

    let mut match_count = 0usize;
    let mut matched_files = HashSet::new();
    let mut sections: Vec<String> = Vec::new();
    let mut current_path: Option<&str> = None;
    let mut current_lines: Vec<String> = Vec::new();

    for m in matches_arr {
        let p = m.get("path").and_then(Value::as_str).unwrap_or("");
        let line_no = m.get("line").and_then(Value::as_u64).unwrap_or(0);
        let is_ctx = m.get("is_context").and_then(Value::as_bool).unwrap_or(false);
        let line_trunc = m
            .get("line_truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let line_matches = m.get("line_matches").and_then(Value::as_u64).unwrap_or(0);
        let txt = m.get("text").and_then(Value::as_str).unwrap_or("");

        if !is_ctx {
            match_count += 1;
            matched_files.insert(p);
        }
        if current_path != Some(p) {
            if let Some(prev_p) = current_path {
                sections.push(format!("{prev_p}\n{}", current_lines.join("\n")));
            }
            current_path = Some(p);
            current_lines.clear();
        }
        let sep = if is_ctx { "-" } else { ":" };
        let extra = if !is_ctx && line_trunc && line_matches >= 2 {
            if line_matches >= 100 {
                "（本行共 100+ 处匹配，仅展示首处）".to_string()
            } else {
                format!("（本行共 {line_matches} 处匹配，仅展示首处）")
            }
        } else {
            String::new()
        };
        current_lines.push(format!("  {line_no}{sep}{extra} {txt}"));
    }
    if let Some(prev_p) = current_path {
        sections.push(format!("{prev_p}\n{}", current_lines.join("\n")));
    }

    let mut body = sections.join("\n\n");
    if truncated {
        let by_bytes = resp
            .get("truncated_by_bytes")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let reason = if by_bytes {
            format!("已达 50 KB 输出上限，已显示前 {match_count} 条匹配")
        } else {
            format!("已显示前 {match_count} 条匹配")
        };
        body.push_str(&format!(
            "\n\n{reason}，还有更多未显示；用 glob 参数限定文件类型、指定 path 缩小搜索范围，或换更精确的 pattern。"
        ));
    } else {
        body.push_str(&format!(
            "\n\n共 {match_count} 处匹配，分布于 {} 个文件。",
            matched_files.len()
        ));
    }
    (ok_result(body), tid)
}
