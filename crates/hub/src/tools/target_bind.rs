use serde_json::{Map, Value};

use crate::config::{
    AppConfig, configured_shell_label, get_runtime_identity, host_os_label,
    is_reserved_default_target_id,
};
use crate::history_db::is_subagent_meta;
use crate::sessions::{
    ScopedTargetUpdate, SessionWebMeta, WebSessionPatch, merge_web_session_meta,
    parse_optional_target_arg,
};

use super::BuiltinToolsEnv;
use super::formatting::{
    check_allowed_keys, fail_result, format_available_targets, ok_result, opt_bool, opt_str,
};

fn format_targets_list(config: &AppConfig) -> String {
    let allow_default = !config.effective_require_target_binding();
    let disable_local = config.effective_disable_local_executor();
    let visible_targets: Vec<&crate::config::TargetConfig> = config
        .targets
        .values()
        .filter(|t| !disable_local || t.node_id != "local")
        .collect();
    if !allow_default && visible_targets.is_empty() {
        return "可用目标：无（尚未配置远端设备节点工作目标）".to_string();
    }
    let mut lines: Vec<String> = Vec::with_capacity(visible_targets.len() + usize::from(allow_default));
    if allow_default {
        lines.push(format!("- default（默认工作区）: {}", config.root));
    }
    for t in visible_targets {
        let label_part = t
            .label
            .as_ref()
            .map(|l| format!(" ({l})"))
            .unwrap_or_default();
        let node_part = if t.node_id != "local" {
            format!(" [节点: {}]", t.node_id)
        } else {
            String::new()
        };
        lines.push(format!("- {}{label_part}: {}{node_part}", t.id, t.path));
    }
    format!("可用目标（共 {} 个）：\n{}", lines.len(), lines.join("\n"))
}

fn format_web_meta_lines(meta: &SessionWebMeta, bound_target_hint: Option<&str>) -> Vec<String> {
    let mut lines = Vec::new();
    if meta.agent_role.is_some() || meta.is_subagent == Some(true) {
        let role = meta.agent_role.as_deref().unwrap_or("子代理");
        let kind_tag = if meta.is_subagent == Some(true) && meta.agent_role.is_some() {
            "（子代理）"
        } else {
            ""
        };
        lines.push(format!("代理角色：{role}{kind_tag}"));
    }
    let mut parts = Vec::new();
    if let Some(ref p) = meta.web_provider {
        parts.push(p.as_str());
    }
    if let Some(ref c) = meta.web_chat_id {
        parts.push(c.as_str());
    }
    if let Some(ref t) = meta.web_title {
        parts.push(t.as_str());
    }
    if !parts.is_empty() {
        lines.push(format!("网页会话：{}", parts.join(" · ")));
    }
    if let Some(ref u) = meta.web_url {
        lines.push(format!("直达链接：{u}"));
    }
    if is_subagent_meta(meta) {
        let tid_hint = bound_target_hint.unwrap_or("<targetId>");
        let role_hint = meta.agent_role.as_deref().unwrap_or("<角色名>");
        lines.push(format!(
            "并发提示：后续并发调用工具请传 target_id: \"{tid_hint}#{role_hint}\"，确保并发新建会话自动归属当前子代理"
        ));
    }
    lines
}

pub(super) async fn exec_target_bind(
    env: &BuiltinToolsEnv<'_>,
    args: &Map<String, Value>,
) -> (Value, Option<String>) {
    if let Err(e) = check_allowed_keys(
        args,
        &[
            "target_id",
            "clear",
            "web_url",
            "web_chat_id",
            "web_title",
            "agent_role",
            "is_subagent",
            "parent_session_id",
        ],
    ) {
        return (fail_result(e), None);
    }
    let target_id_raw = match opt_str(args, "target_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let clear = match opt_bool(args, "clear") {
        Ok(v) => v.unwrap_or(false),
        Err(e) => return (fail_result(e), None),
    };
    let web_url = match opt_str(args, "web_url") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let web_chat_id = match opt_str(args, "web_chat_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let web_title = match opt_str(args, "web_title") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let agent_role = match opt_str(args, "agent_role") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let is_subagent = match opt_bool(args, "is_subagent") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };
    let parent_session_id = match opt_str(args, "parent_session_id") {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };

    if clear && target_id_raw.is_some_and(|s| !s.trim().is_empty()) {
        return (fail_result("不能同时传入 target_id 与 clear: true"), None);
    }
    let parsed_target = match parse_optional_target_arg(target_id_raw) {
        Ok(v) => v,
        Err(e) => return (fail_result(e), None),
    };

    let has_web_patch = web_url.is_some()
        || web_chat_id.is_some()
        || web_title.is_some()
        || agent_role.is_some()
        || is_subagent.is_some()
        || parent_session_id.is_some();
    let patch = if has_web_patch {
        let p = WebSessionPatch {
            web_url: web_url.map(|s| Some(s.to_string())),
            web_chat_id: web_chat_id.map(|s| Some(s.to_string())),
            web_provider: None,
            web_title: web_title.map(|s| Some(s.to_string())),
            web_title_auto: None,
            agent_role: agent_role.map(|s| Some(s.to_string())),
            is_subagent: is_subagent.map(Some),
            parent_session_id: parent_session_id.map(|s| Some(s.to_string())),
        };
        if let Err(e) = merge_web_session_meta(&env.session.get_meta(), Some(&p)) {
            return (fail_result(e), None);
        }
        Some(p)
    } else {
        None
    };

    let os_label = host_os_label();
    let shell_label = configured_shell_label(&env.config.shell);

    if clear {
        env.session.set_target(None);
        if let Some(ref p) = patch
            && let Err(e) = env.session.set_meta(Some(p))
        {
            return (fail_result(e), None);
        }
        let fallback_note = if env.config.effective_disable_local_executor() {
            "当前主控已禁用本机执行器，后续执行工具前需重新绑定远端设备节点工作目标或传 target_id。".to_string()
        } else if env.config.require_target_binding == Some(true) {
            "当前服务已开启强制目标绑定（requireTargetBinding），后续执行工具前需重新绑定目标或传 target_id。".to_string()
        } else if !env.config.targets.is_empty() {
            "当前已配置命名工作目标，后续调用核心工具须显式传入 target_id（传 \"default\" 访问默认工作区）或重新调用 target_bind 绑定。".to_string()
        } else {
            format!("后续将默认使用沙箱根：{}", env.config.root)
        };
        let web_lines = format_web_meta_lines(&env.session.get_meta(), None);
        let extra_web = if web_lines.is_empty() {
            String::new()
        } else {
            format!("\n{}", web_lines.join("\n"))
        };
        return (
            ok_result(format!(
                "已清除当前会话的工作目标绑定。\n{fallback_note}\n系统：{os_label}\nShell：{shell_label}{extra_web}"
            )),
            None,
        );
    }

    let resolve_node_os_shell = |node_id: &str| -> (String, String) {
        if node_id == "local" {
            return (os_label.to_string(), shell_label.clone());
        }
        let n_os = env
            .router
            .node_hub()
            .get_online_node_os(node_id)
            .or_else(|| env.config.nodes.get(node_id).and_then(|n| n.os.clone()))
            .unwrap_or_else(|| "远端节点".to_string());
        let n_sh = env
            .router
            .node_hub()
            .get_online_node_shell(node_id)
            .unwrap_or_else(|| "auto".to_string());
        (n_os, n_sh)
    };

    let explicit_main_in_args =
        is_subagent == Some(false) || web_chat_id.is_some() || web_title.is_some();

    if let Some(parsed) = parsed_target {
        let tid = parsed.base_target.as_str();
        if is_reserved_default_target_id(tid) {
            if env.config.effective_require_target_binding() {
                let avail_text = format_available_targets(env.config);
                let reason = if env.config.effective_disable_local_executor() {
                    "当前主控已禁用本机执行器，禁止绑定保留工作目标 \"default\""
                } else {
                    "当前服务已开启强制目标绑定（requireTargetBinding），禁止绑定保留工作目标 \"default\""
                };
                return (
                    fail_result(format!("{reason}。{avail_text}")),
                    None,
                );
            }
            if let Some(ref scope) = parsed.subagent_scope
                && !explicit_main_in_args
            {
                env.session.attribute_scoped_subagent(
                    ScopedTargetUpdate::ForceBindDefault,
                    None,
                    scope,
                );
            } else {
                env.session.bind_default_target();
            }
            if let Some(ref p) = patch
                && let Err(e) = env.session.set_meta(Some(p))
            {
                return (fail_result(e), None);
            }
            let web_lines = format_web_meta_lines(&env.session.get_meta(), Some("default"));
            let extra_web = if web_lines.is_empty() {
                String::new()
            } else {
                format!("\n{}", web_lines.join("\n"))
            };
            return (
                ok_result(format!(
                    "已将当前会话绑定到工作目标：default（默认工作区）\n路径：{}\n节点：local\n系统：{os_label}\nShell：{shell_label}{extra_web}",
                    env.config.root
                )),
                None,
            );
        }
        let Some(target) = env.config.targets.get(tid) else {
            let avail_text = format_available_targets(env.config);
            return (fail_result(format!("工作目标 \"{tid}\" 不存在。{avail_text}")), None);
        };
        if env.config.effective_disable_local_executor() && target.node_id == "local" {
            let avail_text = format_available_targets(env.config);
            return (
                fail_result(format!(
                    "当前主控已禁用本机执行器，禁止绑定本机工作目标 \"{tid}\"。{avail_text}"
                )),
                None,
            );
        }
        if let Some(ref scope) = parsed.subagent_scope
            && !explicit_main_in_args
        {
            env.session.attribute_scoped_subagent(
                ScopedTargetUpdate::ForceBindNamed(&target.id),
                Some(&target.id),
                scope,
            );
        } else {
            env.session.set_target(Some(target.id.clone()));
        }
        if let Some(ref p) = patch
            && let Err(e) = env.session.set_meta(Some(p))
        {
            return (fail_result(e), Some(target.id.clone()));
        }

        let (target_os, target_shell) = resolve_node_os_shell(&target.node_id);

        let label_part = target
            .label
            .as_ref()
            .map(|l| format!("（{l}）"))
            .unwrap_or_default();
        let web_lines = format_web_meta_lines(&env.session.get_meta(), Some(&target.id));
        let extra_web = if web_lines.is_empty() {
            String::new()
        } else {
            format!("\n{}", web_lines.join("\n"))
        };
        return (
            ok_result(format!(
                "已将当前会话绑定到工作目标：{}{label_part}\n路径：{}\n节点：{}\n系统：{target_os}\nShell：{target_shell}{extra_web}",
                target.id, target.path, target.node_id
            )),
            Some(target.id.clone()),
        );
    }

    if let Some(ref p) = patch
        && let Err(e) = env.session.set_meta(Some(p))
    {
        return (fail_result(e), None);
    }

    let current_id = env.session.get_target();
    let default_bound = current_id.is_none() && env.session.is_default_target_bound();
    let mut status_lines = if let Some(ref cid) = current_id {
        if let Some(t) = env.config.targets.get(cid) {
            let (t_os, t_sh) = resolve_node_os_shell(&t.node_id);
            let label_part = t
                .label
                .as_ref()
                .map(|l| format!("（{l}）"))
                .unwrap_or_default();
            vec![
                format!("当前绑定目标：{}{label_part}", t.id),
                format!("路径：{}", t.path),
                format!("节点：{}", t.node_id),
                format!("系统：{t_os}"),
                format!("Shell：{t_sh}"),
            ]
        } else {
            vec![
                format!("当前绑定目标：{cid}（已失效，不在当前 config.targets 中；请重新绑定或传 clear: true 清除）"),
                format!("系统：{os_label}"),
                format!("Shell：{shell_label}"),
            ]
        }
    } else if default_bound {
        if env.config.effective_disable_local_executor() {
            vec![
                "当前绑定目标：default（已因禁用本机执行器而失效，请重新绑定远端设备节点工作目标或传 clear: true 清除）".to_string(),
            ]
        } else if env.config.require_target_binding == Some(true) {
            vec![
                "当前绑定目标：default（已因开启 requireTargetBinding 强隔离失效，请重新绑定命名工作目标或传 clear: true 清除）".to_string(),
                format!("系统：{os_label}"),
                format!("Shell：{shell_label}"),
            ]
        } else {
            vec![
                "当前绑定目标：default（默认工作区）".to_string(),
                format!("路径：{}", env.config.root),
                "节点：local".to_string(),
                format!("系统：{os_label}"),
                format!("Shell：{shell_label}"),
            ]
        }
    } else if env.config.effective_disable_local_executor() {
        vec![
            "当前绑定目标：未绑定（本机执行器已禁用，仅支持已配对远端设备节点工作目标）"
                .to_string(),
        ]
    } else {
        let mode_note = if env.config.require_target_binding == Some(true) {
            "未绑定（已开启 requireTargetBinding，执行工具前需先绑定目标）"
        } else if !env.config.targets.is_empty() {
            "未绑定（已配置命名工作目标，调用核心工具须显式传 target_id，传 \"default\" 访问默认工作区，或先调用 target_bind 绑定）"
        } else {
            "未绑定（默认使用沙箱根）"
        };
        vec![
            format!("当前绑定目标：{mode_note}"),
            format!("路径：{}", env.config.root),
            format!("系统：{os_label}"),
            format!("Shell：{shell_label}"),
        ]
    };

    let bound_hint = current_id
        .as_deref()
        .or_else(|| default_bound.then_some("default"));
    status_lines.extend(format_web_meta_lines(&env.session.get_meta(), bound_hint));
    let id_info = get_runtime_identity();
    status_lines.push(format!(
        "服务版本：v{} · 指纹：{} · 启动：{}",
        id_info.version, id_info.build_id, id_info.started_at
    ));

    (
        ok_result(format!(
            "{}\n\n{}",
            status_lines.join("\n"),
            format_targets_list(env.config)
        )),
        current_id,
    )
}
