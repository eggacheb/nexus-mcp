use serde_json::{Map, Value};

use crate::router::FileTransferSpec;

use super::BuiltinToolsEnv;
use super::formatting::{
    check_allowed_keys, display_rel_path, fail_result, format_binary_bytes,
    lexical_resolve_cross_os, ok_result, opt_bool, opt_str, req_str, resolve_access_root,
    resolve_execution_target_required, validate_tool_path_input,
};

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

    let src_resolved =
        match resolve_execution_target_required(env.config, env.session, src_tid, "src_target_id") {
            Ok(r) => r,
            Err(e) => return (fail_result(e), None),
        };
    let dst_resolved =
        match resolve_execution_target_required(env.config, env.session, dst_tid, "dst_target_id") {
            Ok(r) => r,
            Err(e) => return (fail_result(e), src_resolved.target_id),
        };

    let src_abs = lexical_resolve_cross_os(&src_resolved.root, &src_path_raw);
    let dst_abs = lexical_resolve_cross_os(&dst_resolved.root, &dst_path_raw);

    let src_eff_root = match resolve_access_root(
        &src_resolved.root,
        &src_abs,
        &src_resolved.node_id,
        &env.config.allowed_paths,
        false,
    ) {
        Ok(r) => r,
        Err(e) => return (fail_result(e), dst_resolved.target_id.or(src_resolved.target_id)),
    };
    let dst_eff_root = match resolve_access_root(
        &dst_resolved.root,
        &dst_abs,
        &dst_resolved.node_id,
        &env.config.allowed_paths,
        true,
    ) {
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
        })
        .await
    {
        Ok(o) => o,
        Err(e) => return (fail_result(e), dst_resolved.target_id.or(src_resolved.target_id)),
    };

    let action = if outcome.created { "已传输新建" } else { "已传输覆盖" };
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
