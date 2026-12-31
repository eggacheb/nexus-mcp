//! 主控侧命令执行前统一闸门（`bash` 与 `job_start` 共用）：
//! 1. 远端节点离线快速失败，绝不弹无效授权框；
//! 2. 感知目标节点 OS 与 Shell 类型做静态三态策略评估（`Allow` / `Ask` / `Deny`）；
//! 3. 命中 `Ask` 时优先检查 30 分钟同工作区同类规则放行缓存，未命中则挂起等待客户端弹窗决策。

use std::path::Path;

use nexus_executor::{
    CommandPolicyDecision, ScriptInspectionContext, TargetPlatform,
    evaluate_command_for_platform_with_scripts,
};
use serde_json::json;

use crate::approvals::{ApprovalCreateParams, ApprovalKind, ApprovalOutcome, normalize_scope_key_for_node};
use crate::config::resolve_shell_spec;

use super::{BuiltinToolsEnv, ResolvedTarget};

/// 返回 `Ok(approved_by_user)` 表示允许继续派发到执行器；返回 `Err(message)` 表示硬拦截、用户拒绝或授权超时。
pub(super) async fn enforce_hub_command_gate(
    env: &BuiltinToolsEnv<'_>,
    tool_name: &str,
    command: &str,
    resolved: &ResolvedTarget,
    effective_root: &str,
    cwd_dir: &str,
) -> Result<bool, String> {
    if resolved.node_id != "local" && !env.router.node_hub().is_node_online(&resolved.node_id) {
        return Err(format!(
            "远端设备节点 \"{}\" 当前不在线，无法执行命令",
            resolved.node_id
        ));
    }

    let (platform, shell_kind, node_label) = if resolved.node_id == "local" {
        let sh = resolve_shell_spec(&env.config.shell).kind;
        (TargetPlatform::current(), sh, "本机主控".to_string())
    } else {
        let os_raw = env
            .router
            .node_hub()
            .get_online_node_os(&resolved.node_id)
            .or_else(|| {
                env.config
                    .nodes
                    .get(&resolved.node_id)
                    .and_then(|n| n.os.clone())
            })
            .unwrap_or_else(|| "linux".to_string());
        let sh_raw = env
            .router
            .node_hub()
            .get_online_node_shell(&resolved.node_id)
            .unwrap_or_else(|| {
                if os_raw.to_ascii_lowercase().contains("win") {
                    "git-bash".to_string()
                } else {
                    "bash".to_string()
                }
            });
        let label = env
            .config
            .nodes
            .get(&resolved.node_id)
            .map(|n| {
                if n.label.trim().is_empty() {
                    n.id.clone()
                } else {
                    n.label.clone()
                }
            })
            .unwrap_or_else(|| resolved.node_id.clone());
        (TargetPlatform::from_os_name(&os_raw), sh_raw, label)
    };

    let script_ctx = if resolved.node_id == "local" {
        Some(ScriptInspectionContext {
            root: Path::new(effective_root),
            cwd: Path::new(cwd_dir),
        })
    } else {
        None
    };

    let decision = evaluate_command_for_platform_with_scripts(
        &env.config.command_policy,
        command,
        &shell_kind,
        platform,
        script_ctx,
    );

    match decision {
        CommandPolicyDecision::Allow => Ok(false),
        CommandPolicyDecision::Deny(msg) => Err(msg),
        CommandPolicyDecision::Ask {
            reason,
            matched_rule,
            hits,
        } => {
            let scope_key = normalize_scope_key_for_node(&resolved.node_id, effective_root);
            let sid_full = env
                .session
                .session_id()
                .unwrap_or_else(|| "stdio".to_string());
            let sid_short: String = sid_full.chars().take(8).collect();

            if env
                .approvals
                .has_scoped_grant(&resolved.node_id, &scope_key, &hits)
            {
                env.logs.info(
                    "approval.cached_allow",
                    &[
                        ("sid", json!(sid_short)),
                        ("tool", json!(tool_name)),
                        ("rule", json!(matched_rule)),
                    ],
                );
                return Ok(true);
            }

            // 纯 --stdio 无面板模式下无法弹出 WebUI 授权框，直接给出清晰拒绝提示
            let Some(broker) = env.approvals_opt() else {
                return Err(format!(
                    "命令命中高危授权规则（{matched_rule}），当前处于无面板 stdio 模式无法呼出审批小窗确认，已拒绝执行。\n原因: {reason}"
                ));
            };

            let meta = env.session.get_meta();
            let target_label = resolved
                .target_id
                .as_ref()
                .and_then(|tid| env.config.targets.get(tid))
                .and_then(|t| t.label.clone());
            let timeout_sec = env.config.command_policy.approval_timeout_sec.clamp(15, 600);

            env.logs.warn(
                "approval.pending",
                &[
                    ("sid", json!(sid_short)),
                    ("tool", json!(tool_name)),
                    ("node", json!(resolved.node_id)),
                    ("rule", json!(matched_rule)),
                ],
            );

            let outcome = broker
                .wait_for_approval(
                    ApprovalCreateParams {
                        kind: ApprovalKind::Command,
                        tool_name: tool_name.to_string(),
                        session_id: sid_full,
                        agent_role: meta.agent_role,
                        is_subagent: meta.is_subagent == Some(true),
                        node_id: resolved.node_id.clone(),
                        node_label,
                        scope_key,
                        target_id: resolved.target_id.clone(),
                        target_label,
                        cwd: cwd_dir.to_string(),
                        shell_kind,
                        raw_command: command.to_string(),
                        matched_rule: matched_rule.clone(),
                        reason: reason.clone(),
                        hits,
                        target_path: None,
                        grant_scope: None,
                        write_required: false,
                        exact_scope_only: false,
                        is_sensitive: false,
                        risk_level: "high".to_string(),
                        sensitive_reason: None,
                    },
                    timeout_sec,
                )
                .await;

            match outcome {
                ApprovalOutcome::Allowed(kind) => {
                    env.logs.info(
                        "approval.allowed",
                        &[
                            ("sid", json!(sid_short)),
                            ("tool", json!(tool_name)),
                            ("mode", json!(kind)),
                            ("rule", json!(matched_rule)),
                        ],
                    );
                    Ok(true)
                }
                ApprovalOutcome::Denied { note } => {
                    env.logs.warn(
                        "approval.denied",
                        &[
                            ("sid", json!(sid_short)),
                            ("tool", json!(tool_name)),
                            ("rule", json!(matched_rule)),
                        ],
                    );
                    let extra = note
                        .as_deref()
                        .map(|n| format!("\n用户备注: {n}"))
                        .unwrap_or_default();
                    Err(format!(
                        "用户在审批小窗中拒绝执行该高危命令（命中规则：{matched_rule}）。{extra}\n请尊重用户决策，不要重复尝试同一破坏性命令，改用只读检查或向用户说明替代方案。"
                    ))
                }
                ApprovalOutcome::TimedOut => {
                    env.logs.warn(
                        "approval.timeout",
                        &[
                            ("sid", json!(sid_short)),
                            ("tool", json!(tool_name)),
                            ("rule", json!(matched_rule)),
                        ],
                    );
                    Err(format!(
                        "等待审批小窗确认超时（{timeout_sec} 秒未操作，命中规则：{matched_rule}），命令未执行。请提醒用户在 Nexus MCP 桌面端审批小窗确认后再试。"
                    ))
                }
                ApprovalOutcome::Cancelled => {
                    Err("高危命令授权请求已取消，命令未执行。".to_string())
                }
            }
        }
    }
}
