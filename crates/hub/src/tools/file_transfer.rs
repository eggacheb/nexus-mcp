use serde_json::{Map, Value};

use crate::router::FileTransferSpec;
use crate::sessions::parse_file_transfer_target_handles;

use super::BuiltinToolsEnv;
use super::formatting::{
    append_recoverable_hint, check_allowed_keys, display_rel_path, fail_result,
    format_binary_bytes, lexical_resolve_cross_os, ok_result, opt_bool, opt_str, req_str,
    resolve_execution_target_required, validate_tool_path_input,
};
use super::sandbox_gate::{PathTargetHint, resolve_or_approve_access_root};

pub(super) async fn exec_file_transfer(
    env: &BuiltinToolsEnv<'_>,
    args: &Map<String, Value>,
) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(
        args,
        &[
            "src_path",
            "dst_path",
            "src_target_id",
            "dst_target_id",
            "overwrite",
            "delete_source",
        ],
    ) {
        return (fail_result(e), None);
    }
    let src_path_raw = match req_str(args, "src_path").and_then(validate_tool_path_input) {
        Ok(s) => s,
        Err(e) => return (fail_result(e), None),
    };
    let dst_path_raw = match req_str(args, "dst_path").and_then(validate_tool_path_input) {
        Ok(s) => s,
        Err(e) => return (fail_result(e), None),
    };
    let src_tid = match opt_str(args, "src_target_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let dst_tid = match opt_str(args, "dst_target_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let overwrite = match opt_bool(args, "overwrite") {
        Ok(v) => v.unwrap_or(false),
        Err(e) => return (fail_result(e), None),
    };
    let delete_source = match opt_bool(args, "delete_source") {
        Ok(v) => v.unwrap_or(false),
        Err(e) => return (fail_result(e), None),
    };

    let parsed_ft = match parse_file_transfer_target_handles(src_tid, dst_tid) {
        Ok(p) => p,
        Err(e) => return (fail_result(e), None),
    };
    let src_base = parsed_ft.src.as_ref().map(|h| h.base_target.as_str());
    let dst_base = parsed_ft.dst.as_ref().map(|h| h.base_target.as_str());

    let src_resolved =
        match resolve_execution_target_required(env.config, env.session, src_base, "src_target_id") {
            Ok(r) => r,
            Err(e) => return (fail_result(e), None),
        };
    let dst_resolved =
        match resolve_execution_target_required(env.config, env.session, dst_base, "dst_target_id") {
            Ok(r) => r,
            Err(e) => return (fail_result(e), None),
        };

    let src_abs = lexical_resolve_cross_os(&src_resolved.root, &src_path_raw);
    let dst_abs = lexical_resolve_cross_os(&dst_resolved.root, &dst_path_raw);

    let src_eff_root = match resolve_or_approve_access_root(
        env,
        "file_transfer",
        &src_resolved,
        &src_abs,
        delete_source,
        PathTargetHint::File,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return (fail_result(e), dst_resolved.target_id.or(src_resolved.target_id)),
    };
    let dst_eff_root = match resolve_or_approve_access_root(
        env,
        "file_transfer",
        &dst_resolved,
        &dst_abs,
        true,
        PathTargetHint::File,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return (fail_result(e), dst_resolved.target_id.or(src_resolved.target_id)),
    };

    let outcome = match env
        .router
        .transfer_file(FileTransferSpec {
            src_node_id: src_resolved.node_id.clone(),
            src_root: src_eff_root,
            src_path: src_abs.clone(),
            dst_node_id: dst_resolved.node_id.clone(),
            dst_root: dst_eff_root,
            dst_path: dst_abs.clone(),
            overwrite,
            delete_source,
        })
        .await
    {
        Ok(o) => o,
        Err(e) => {
            return (
                fail_result(append_recoverable_hint("file_transfer", &e)),
                dst_resolved.target_id.or(src_resolved.target_id),
            );
        }
    };

    let action = match (delete_source, outcome.created) {
        (true, true) => "已移动新建",
        (true, false) => "已移动覆盖",
        (false, true) => "已传输新建",
        (false, false) => "已传输覆盖",
    };
    let src_rel = display_rel_path(&src_resolved.root, &src_abs);
    let dst_rel = display_rel_path(&dst_resolved.root, &dst_abs);
    let size_label = format_binary_bytes(outcome.bytes);

    (
        ok_result(format!(
            "{action} [{}]{src_rel} → [{}]{dst_rel}（{} 字节 / {size_label}，SHA-256: {}）",
            src_resolved.node_id, dst_resolved.node_id, outcome.bytes, outcome.sha256
        )),
        dst_resolved.target_id.or(src_resolved.target_id),
    )
}
