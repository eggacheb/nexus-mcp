use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::media::MEDIA_LINK_TTL_SECONDS;

use super::BuiltinToolsEnv;
use super::formatting::{
    check_allowed_keys, display_rel_path, fail_result, format_binary_bytes,
    lexical_resolve_cross_os, ok_result, opt_bool, opt_i64, opt_str, opt_u64_range, req_str,
    resolve_execution_target_required, unwrap_exec_response, validate_tool_path_input,
};
use super::sandbox_gate::{PathTargetHint, resolve_or_approve_access_root};
use super::schemas::MAX_READ_LIMIT;

pub(super) async fn exec_read(env: &BuiltinToolsEnv<'_>, args: &Map<String, Value>) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(args, &["path", "offset", "limit", "target_id"]) {
        return (fail_result(e), None);
    }
    let file_path = match req_str(args, "path").and_then(validate_tool_path_input) {
        Ok(s) => s,
        Err(e) => return (fail_result(e), None),
    };
    let offset = match opt_i64(args, "offset") {
        Ok(Some(0)) => return (fail_result("offset 不能为 0"), None),
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let limit = match opt_u64_range(args, "limit", 1, MAX_READ_LIMIT) {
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
    let abs_target = lexical_resolve_cross_os(&resolved.root, &file_path);
    let effective_root = match resolve_or_approve_access_root(
        env,
        "read",
        &resolved,
        &abs_target,
        false,
        PathTargetHint::FileOrDir,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return (fail_result(e), tid),
    };

    let resp = match unwrap_exec_response(
        "read",
        env.router
            .exec(
                &resolved.node_id,
                json!({
                    "op": "read",
                    "root": effective_root,
                    "path": abs_target,
                    "offset": offset,
                    "limit": limit,
                    "max_output_bytes": env.config.max_output_bytes,
                }),
                Duration::from_secs(30),
            )
            .await,
    ) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), tid),
    };

    let rel_path = display_rel_path(&resolved.root, &abs_target);
    let kind = resp.get("kind").and_then(Value::as_str).unwrap_or("file");

    if kind == "directory" {
        let req_offset = offset.unwrap_or(1);
        let dir_scope_note = "包含隐藏与 gitignore 条目";
        let total_entries = resp.get("total_entries").and_then(Value::as_u64).unwrap_or(0);
        let start_entry = resp.get("start_entry").and_then(Value::as_u64).unwrap_or(0);
        let end_entry = resp.get("end_entry").and_then(Value::as_u64).unwrap_or(0);
        let omitted_entries = resp.get("omitted_entries").and_then(Value::as_u64).unwrap_or(0);

        if total_entries == 0 {
            return (
                ok_result(format!("[目录 {rel_path} | 共 0 项（空目录，{dir_scope_note}）]")),
                tid,
            );
        }
        if end_entry == 0 {
            return (
                ok_result(format!(
                    "[目录 {rel_path} | 共 {total_entries} 项（{dir_scope_note}），offset={req_offset} 超出末尾]"
                )),
                tid,
            );
        }
        let base = format!("第 {start_entry}-{end_entry} 项，共 {total_entries} 项（{dir_scope_note}）");
        let mut notes = Vec::new();
        if omitted_entries > 0 {
            notes.push(format!("输出超过字节上限，还有 {omitted_entries} 项未显示"));
        }
        if end_entry < total_entries {
            notes.push(format!("用 offset={} 继续", end_entry + 1));
        }
        let header = if notes.is_empty() {
            format!("[目录 {rel_path} | {base}]")
        } else {
            format!("[目录 {rel_path} | {base}；{}]", notes.join("；"))
        };
        let entries: Vec<&str> = resp
            .get("entries")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let text = if entries.is_empty() {
            header
        } else {
            format!("{header}\n{}", entries.join("\n"))
        };
        return (ok_result(text), tid);
    }

    if kind == "media" {
        let auto_matched = resp.get("auto_matched_path").and_then(Value::as_str);
        let display_rel = auto_matched.unwrap_or(&rel_path);
        let media_target_path = match auto_matched {
            Some(am) => lexical_resolve_cross_os(&effective_root, am),
            None => abs_target,
        };
        let mime_type = resp
            .get("mime_type")
            .and_then(Value::as_str)
            .unwrap_or("application/octet-stream");
        let bytes = resp.get("bytes").and_then(Value::as_u64).unwrap_or(0);
        let size_label = format_binary_bytes(bytes);
        let media_meta = match (
            resp.get("width").and_then(Value::as_u64),
            resp.get("height").and_then(Value::as_u64),
        ) {
            (Some(w), Some(h)) if w > 0 && h > 0 => {
                format!("{mime_type} | {w}x{h} | {size_label}")
            }
            _ => format!("{mime_type} | {size_label}"),
        };
        let mut extra_notes = Vec::new();
        if auto_matched.is_some() {
            extra_notes.push("已按相似文件名自动匹配".to_string());
        }
        if offset.is_some() || limit.is_some() {
            extra_notes.push("已忽略 offset/limit".to_string());
        }

        let Some(ref origin) = env.active_public_origin else {
            let header = if extra_notes.is_empty() {
                format!("[媒体 {display_rel} | {media_meta}]")
            } else {
                format!(
                    "[媒体 {display_rel} | {media_meta}；{}]",
                    extra_notes.join("；")
                )
            };
            let hint = "当前未启用公网隧道，无法生成临时媒体链；请先在面板启用公网隧道后重试。";
            return (ok_result(format!("{header}\n{hint}")), tid);
        };

        let (tok, _) = env.media_store.issue_file(
            resolved.node_id,
            effective_root,
            media_target_path,
            mime_type.to_string(),
            bytes,
        );
        let url = format!("{}/media/{tok}", origin.trim_end_matches('/'));
        let mut notes = vec![format!(
            "临时媒体链 {MEDIA_LINK_TTL_SECONDS} 秒内有效，单次拉取即焚"
        )];
        notes.extend(extra_notes);
        let header = format!(
            "[媒体 {display_rel} | {media_meta}；{}]",
            notes.join("；")
        );
        let body = format!(
            "临时媒体链：{url}\n请使用合规 User-Agent（包含 Google-Agent）直接下载，下载后可直接原生查看图片/PDF；查看完毕后请立即删除远程临时副本，后续有需要时再重新调用 read 拉取。"
        );
        return (ok_result(format!("{header}\n{body}")), tid);
    }

    let auto_matched = resp.get("auto_matched_path").and_then(Value::as_str);
    let display_rel = auto_matched.unwrap_or(&rel_path);
    let mut meta_notes = Vec::new();
    if auto_matched.is_some() {
        meta_notes.push("已按相似文件名自动匹配".to_string());
    }
    if resp.get("has_bom").and_then(Value::as_bool) == Some(true) {
        meta_notes.push("UTF-8 BOM".to_string());
    }
    if resp.get("has_crlf").and_then(Value::as_bool) == Some(true) {
        meta_notes.push("CRLF".to_string());
    }

    let total_lines = resp.get("total_lines").and_then(Value::as_u64).unwrap_or(0);
    if total_lines == 0 {
        let empty_base = if let Some(off) = offset
            && off > 1
        {
            format!("共 0 行（空文件，请求 offset={off} 超出末尾）")
        } else {
            "共 0 行（空文件）".to_string()
        };
        let empty_header = if meta_notes.is_empty() {
            format!("[文件 {display_rel} | {empty_base}]")
        } else {
            format!(
                "[文件 {display_rel} | {empty_base}；{}]",
                meta_notes.join("；")
            )
        };
        return (ok_result(empty_header), tid);
    }

    let start_line = resp.get("start_line").and_then(Value::as_u64).unwrap_or(1);
    let end_line = resp.get("end_line").and_then(Value::as_u64).unwrap_or(1);
    let omitted_lines = resp.get("omitted_lines").and_then(Value::as_u64).unwrap_or(0);
    let truncated_line_bytes = resp
        .get("truncated_line_bytes")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let oversized_line_bytes = resp.get("oversized_line_bytes").and_then(Value::as_u64);
    let oversized_next_line = resp.get("oversized_next_line").and_then(Value::as_u64);
    let offset_fallback_from = resp.get("offset_fallback_from").and_then(Value::as_u64);

    let base = format!("第 {start_line}-{end_line} 行，共 {total_lines} 行");
    let mut notes = meta_notes;
    if let Some(fb) = offset_fallback_from {
        notes.push(format!("请求 offset={fb} 超出末尾，已自动回退读取末尾"));
    }
    if truncated_line_bytes > 0 {
        let orig = oversized_line_bytes.unwrap_or(0);
        notes.push(format!(
            "第 {start_line} 行单行 {orig} 字节超过字节上限，已摘录前段（省略 {truncated_line_bytes} 字节）"
        ));
    } else if let Some(next_l) = oversized_next_line {
        notes.push(format!(
            "第 {next_l} 行单行超过字节上限，已停在上一行；用 offset={next_l} 单独查看该行"
        ));
    } else if omitted_lines > 0 {
        notes.push(format!("输出超过字节上限，还有 {omitted_lines} 行未显示"));
    }
    if end_line < total_lines && oversized_next_line.is_none() {
        notes.push(format!("用 offset={} 继续", end_line + 1));
    }

    let header = if notes.is_empty() {
        format!("[文件 {display_rel} | {base}]")
    } else {
        format!("[文件 {display_rel} | {base}；{}]", notes.join("；"))
    };
    let content = resp.get("content").and_then(Value::as_str).unwrap_or("");
    let text = if content.is_empty() {
        header
    } else {
        format!("{header}\n{content}")
    };
    (ok_result(text), tid)
}

pub(super) async fn exec_write(env: &BuiltinToolsEnv<'_>, args: &Map<String, Value>) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(args, &["path", "content", "target_id"]) {
        return (fail_result(e), None);
    }
    let file_path = match req_str(args, "path").and_then(validate_tool_path_input) {
        Ok(s) => s,
        Err(e) => return (fail_result(e), None),
    };
    let content = match req_str(args, "content") {
        Ok(s) => s,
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
    let abs_target = lexical_resolve_cross_os(&resolved.root, &file_path);
    let effective_root = match resolve_or_approve_access_root(
        env,
        "write",
        &resolved,
        &abs_target,
        true,
        PathTargetHint::File,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return (fail_result(e), tid),
    };

    let resp = match unwrap_exec_response(
        "write",
        env.router
            .exec(
                &resolved.node_id,
                json!({
                    "op": "write",
                    "root": effective_root,
                    "path": abs_target,
                    "content": content,
                }),
                Duration::from_secs(60),
            )
            .await,
    ) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), tid),
    };

    let created = resp.get("created").and_then(Value::as_bool).unwrap_or(false);
    let bytes_written = resp.get("bytes_written").and_then(Value::as_u64).unwrap_or(0);
    let lines_part = resp
        .get("lines_written")
        .and_then(Value::as_u64)
        .map(|l| format!("，共 {l} 行"))
        .unwrap_or_default();
    let action = if created { "已新建" } else { "已覆盖" };
    let rel = display_rel_path(&resolved.root, &abs_target);
    (
        ok_result(format!("{action} {rel}（{bytes_written} 字节{lines_part}）")),
        tid,
    )
}

pub(super) async fn exec_edit(env: &BuiltinToolsEnv<'_>, args: &Map<String, Value>) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(
        args,
        &["path", "old_string", "new_string", "replace_all", "edits", "target_id"],
    ) {
        return (fail_result(e), None);
    }
    let file_path = match req_str(args, "path").and_then(validate_tool_path_input) {
        Ok(s) => s,
        Err(e) => return (fail_result(e), None),
    };
    let target_id = match opt_str(args, "target_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };

    // 按顶层键存在性（含显式 null）严格判定单段/多段二选一互斥，防止 serde 将 null 折叠为 None 绕过校验
    let has_edits = args.contains_key("edits");
    let has_single = args.contains_key("old_string")
        || args.contains_key("new_string")
        || args.contains_key("replace_all");
    if has_edits && has_single {
        return (
            fail_result("参数 edits 与顶层 old_string / new_string / replace_all 互斥，请仅选择其一"),
            None,
        );
    }

    let exec_payload_extra = if has_edits {
        let Some(arr) = args.get("edits").and_then(Value::as_array) else {
            return (fail_result("参数 edits 必须是非空数组（不能为 null 或非数组）"), None);
        };
        if arr.is_empty() {
            return (fail_result("参数 edits 不能为空数组"), None);
        }
        let mut validated = Vec::with_capacity(arr.len());
        for (i, item) in arr.iter().enumerate() {
            let Some(obj) = item.as_object() else {
                return (
                    fail_result(format!("edits[{i}] 必须是包含 old_string 与 new_string 的对象")),
                    None,
                );
            };
            if let Err(e) = check_allowed_keys(obj, &["old_string", "new_string", "replace_all"]) {
                return (fail_result(format!("edits[{i}] {e}")), None);
            }
            let Some(old_s) = obj.get("old_string").and_then(Value::as_str) else {
                return (fail_result(format!("edits[{i}] 缺少字符串字段 old_string")), None);
            };
            let Some(new_s) = obj.get("new_string").and_then(Value::as_str) else {
                return (fail_result(format!("edits[{i}] 缺少字符串字段 new_string")), None);
            };
            let replace_all = match obj.get("replace_all") {
                None => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => {
                    return (
                        fail_result(format!("edits[{i}].replace_all 必须是布尔值（不能为 null 或其他类型）")),
                        None,
                    );
                }
            };
            validated.push(json!({
                "old_string": old_s,
                "new_string": new_s,
                "replace_all": replace_all,
            }));
        }
        Ok(Value::Array(validated))
    } else {
        let old_string = match req_str(args, "old_string") {
            Ok(s) => s,
            Err(e) => return (fail_result(e), None),
        };
        let new_string = match req_str(args, "new_string") {
            Ok(s) => s,
            Err(e) => return (fail_result(e), None),
        };
        let replace_all = match opt_bool(args, "replace_all") {
            Ok(v) => v.unwrap_or(false),
            Err(e) => return (fail_result(e), None),
        };
        Err((old_string.to_string(), new_string.to_string(), replace_all))
    };

    let resolved =
        match resolve_execution_target_required(env.config, env.session, target_id, "target_id") {
            Ok(r) => r,
            Err(e) => return (fail_result(e), None),
        };
    let tid = resolved.target_id.clone();
    let abs_target = lexical_resolve_cross_os(&resolved.root, &file_path);
    let effective_root = match resolve_or_approve_access_root(
        env,
        "edit",
        &resolved,
        &abs_target,
        true,
        PathTargetHint::File,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return (fail_result(e), tid),
    };

    let exec_req = match exec_payload_extra {
        Ok(edits_val) => json!({
            "op": "edit",
            "root": effective_root,
            "path": abs_target,
            "edits": edits_val,
        }),
        Err((old_string, new_string, replace_all)) => json!({
            "op": "edit",
            "root": effective_root,
            "path": abs_target,
            "old_string": old_string,
            "new_string": new_string,
            "replace_all": replace_all,
        }),
    };

    let resp = match unwrap_exec_response(
        "edit",
        env.router
            .exec(&resolved.node_id, exec_req, Duration::from_secs(60))
            .await,
    ) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), tid),
    };

    let total_lines = resp.get("total_lines").and_then(Value::as_u64).unwrap_or(0);
    let replacements = resp.get("replacements").and_then(Value::as_u64).unwrap_or(1);
    let match_tier = resp.get("match_tier").and_then(Value::as_str).unwrap_or("");
    let tier_note = match match_tier {
        "unicode_normalized" => "，经 Unicode 归一化匹配",
        "trailing_whitespace" => "，经行尾空白容忍匹配",
        _ => "",
    };
    let rel = display_rel_path(&resolved.root, &abs_target);

    if let Some(hunks_applied) = resp.get("hunks_applied").and_then(Value::as_u64) {
        let header = format!(
            "已编辑 {rel}（应用 {hunks_applied} 段，共替换 {replacements} 处，共 {total_lines} 行{tier_note}）"
        );
        return (ok_result(header), tid);
    }

    let start_line = resp.get("start_line").and_then(Value::as_u64).unwrap_or(0);
    let end_line = resp.get("end_line").and_then(Value::as_u64).unwrap_or(0);
    let where_str = if start_line == 0 {
        "文件已清空".to_string()
    } else if start_line == end_line {
        format!("第 {start_line} 行")
    } else {
        format!("第 {start_line}-{end_line} 行")
    };
    let detail = if replacements == 1 {
        format!("{where_str}，共 {total_lines} 行{tier_note}")
    } else {
        format!("替换 {replacements} 处，首处{where_str}，共 {total_lines} 行{tier_note}")
    };
    let header = format!("已编辑 {rel}（{detail}）");
    let text = if replacements == 1
        && let Some(snip) = resp.get("snippet").and_then(Value::as_str).filter(|s| !s.is_empty())
    {
        format!("{header}\n{snip}")
    } else {
        header
    };
    (ok_result(text), tid)
}
