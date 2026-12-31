//! MCP 内置工具集（10 个核心工具 + `file_transfer` 跨节点零落盘流式对拷工具 + 高危命令客户端弹窗闸门）。

mod bash_tool;
mod command_gate;
mod exec_job_tools;
mod file_transfer;
mod formatting;
mod fs_tools;
mod sandbox_gate;
mod schemas;
mod search_tools;
pub mod sensitive_path;
mod target_bind;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::approvals::ApprovalBroker;
use crate::config::AppConfig;
use crate::history_db::HistoryDb;
use crate::log_store::LogStore;
use crate::media::MediaLinkStore;
use crate::router::ExecutorRouter;
use crate::sessions::{ScopedTargetUpdate, SessionWebMeta, SubagentTargetScope, WebSessionPatch};

use self::bash_tool::exec_bash;
use self::exec_job_tools::{exec_job_kill, exec_job_output, exec_job_start};
use self::file_transfer::exec_file_transfer;
use self::formatting::fail_result;
pub use self::formatting::{PrevalidatedBuiltinTargets, prevalidate_builtin_tool_targets};
use self::fs_tools::{exec_edit, exec_read, exec_write};
use self::search_tools::{exec_glob, exec_grep};
use self::target_bind::exec_target_bind;

pub use schemas::{TOOL_SUMMARY, builtin_tool_definitions, is_builtin_tool};

pub trait SessionBindingContext: Send + Sync {
    fn session_id(&self) -> Option<String>;
    fn get_target(&self) -> Option<String>;
    fn set_target(&self, target_id: Option<String>);
    fn is_default_target_bound(&self) -> bool;
    fn bind_default_target(&self);
    fn get_meta(&self) -> SessionWebMeta;
    fn set_meta(&self, patch: Option<&WebSessionPatch>) -> Result<(), String>;
    fn attribute_scoped_subagent(
        &self,
        target_update: ScopedTargetUpdate<'_>,
        match_target_hint: Option<&str>,
        scope: &SubagentTargetScope,
    );
}

pub struct BuiltinToolsEnv<'a> {
    pub config: &'a AppConfig,
    pub router: &'a Arc<ExecutorRouter>,
    pub media_store: &'a MediaLinkStore,
    pub active_public_origin: Option<String>,
    pub logs: &'a LogStore,
    pub session: &'a dyn SessionBindingContext,
    pub approvals: &'a Arc<ApprovalBroker>,
    pub interactive_approvals: bool,
    pub history_db: Option<&'a Arc<HistoryDb>>,
}

impl<'a> BuiltinToolsEnv<'a> {
    pub(super) fn approvals_opt(&self) -> Option<&'a Arc<ApprovalBroker>> {
        self.interactive_approvals.then_some(self.approvals)
    }
}

#[derive(Debug, Clone)]
pub(super) struct ResolvedTarget {
    pub(super) root: String,
    pub(super) target_id: Option<String>,
    pub(super) node_id: String,
    pub(super) scope: String,
}

/// 执行单个内置工具调用，返回 `(CallToolResult JSON, 解析出的有效 targetId)`。
pub async fn call_builtin_tool(
    env: &BuiltinToolsEnv<'_>,
    name: &str,
    raw_args: &Value,
) -> (Value, Option<String>) {
    let Some(args) = raw_args.as_object() else {
        return (fail_result("工具参数必须是 JSON 对象"), None);
    };
    let sid_short = env
        .session
        .session_id()
        .map(|s| s.chars().take(8).collect::<String>())
        .unwrap_or_else(|| "stdio".to_string());
    let started = std::time::Instant::now();

    let (result, effective_tid) = dispatch_builtin_inner(env, name, args).await;
    let elapsed = started.elapsed().as_millis() as u64;
    let is_err = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if is_err {
        let preview = result
            .get("content")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|b| b.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("");
        env.logs.warn(
            "tool.err",
            &[
                ("sid", json!(sid_short)),
                ("tool", json!(name)),
                ("target", json!(effective_tid)),
                ("ms", json!(elapsed)),
                ("err", json!(env.logs.summarize(preview, 160))),
            ],
        );
    } else {
        env.logs.info(
            "tool.ok",
            &[
                ("sid", json!(sid_short)),
                ("tool", json!(name)),
                ("target", json!(effective_tid)),
                ("ms", json!(elapsed)),
            ],
        );
    }

    (result, effective_tid)
}

async fn dispatch_builtin_inner(
    env: &BuiltinToolsEnv<'_>,
    name: &str,
    args: &Map<String, Value>,
) -> (Value, Option<String>) {
    match name {
        "read" => exec_read(env, args).await,
        "write" => exec_write(env, args).await,
        "edit" => exec_edit(env, args).await,
        "bash" => exec_bash(env, args).await,
        "glob" => exec_glob(env, args).await,
        "grep" => exec_grep(env, args).await,
        "job_start" => exec_job_start(env, args).await,
        "job_output" => exec_job_output(env, args).await,
        "job_kill" => exec_job_kill(env, args).await,
        "target_bind" => exec_target_bind(env, args).await,
        "file_transfer" => exec_file_transfer(env, args).await,
        _ => (fail_result(format!("未知的内置工具: {name}")), None),
    }
}
