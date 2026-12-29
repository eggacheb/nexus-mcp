//! 高危命令客户端交互授权仲裁中心（`ApprovalBroker`）：
//! 拦截 `Decision::Ask` 命令并挂起等待 WebUI 客户端弹窗确认（`allow_once` / `allow_session` / `deny`），
//! 支持 HTTP 断连 RAII 自动撤单、同工作区 30 分钟同类规则放行缓存与系统托盘气泡通知序号推送。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nexus_executor::{AskHit, redact_command, redact_command_summary};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::log_store::redact_with_secrets;
use crate::oauth::now_ms;

const SESSION_GRANT_TTL_MS: u64 = 30 * 60 * 1000;
const MAX_RECENT_DECISIONS: usize = 60;
pub const MAX_PENDING_APPROVALS: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecisionKind {
    AllowOnce,
    AllowSession,
    Deny,
}

impl ApprovalDecisionKind {
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "allow_once" => Some(Self::AllowOnce),
            "allow_session" => Some(Self::AllowSession),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum ApprovalOutcome {
    Allowed(ApprovalDecisionKind),
    Denied { note: Option<String> },
    TimedOut,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    #[default]
    Command,
    SandboxAccess,
}

#[derive(Debug, Clone)]
pub struct ApprovalCreateParams {
    pub kind: ApprovalKind,
    pub tool_name: String,
    pub session_id: String,
    pub agent_role: Option<String>,
    pub is_subagent: bool,
    pub node_id: String,
    pub node_label: String,
    pub scope_key: String,
    pub target_id: Option<String>,
    pub target_label: Option<String>,
    pub cwd: String,
    pub shell_kind: String,
    pub raw_command: String,
    pub matched_rule: String,
    pub reason: String,
    pub hits: Vec<AskHit>,
    pub target_path: Option<String>,
    pub grant_scope: Option<String>,
    pub write_required: bool,
    pub exact_scope_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingApprovalView {
    pub id: String,
    pub seq: u64,
    #[serde(default)]
    pub kind: ApprovalKind,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
    pub remaining_ms: u64,
    pub tool_name: String,
    pub session_id: String,
    pub sid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_role: Option<String>,
    pub is_subagent: bool,
    pub node_id: String,
    pub node_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_label: Option<String>,
    pub cwd: String,
    pub shell_kind: String,
    pub command: String,
    pub command_summary: String,
    pub matched_rule: String,
    pub reason: String,
    pub hits: Vec<AskHit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_scope: Option<String>,
    #[serde(default)]
    pub write_required: bool,
    #[serde(default)]
    pub exact_scope_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedApprovalRecord {
    pub id: String,
    pub seq: u64,
    pub decided_at_ms: u64,
    pub outcome: String,
    pub tool_name: String,
    pub sid: String,
    pub node_id: String,
    pub cwd: String,
    pub command_summary: String,
    pub matched_rule: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalStatusDigest {
    pub pending_count: usize,
    pub latest_seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_rule: Option<String>,
}

struct PendingEntry {
    view: PendingApprovalView,
    scope_key: String,
    tx: oneshot::Sender<(ApprovalDecisionKind, Option<String>)>,
}

#[derive(Debug, Clone)]
struct SandboxGrantEntry {
    raw_scope: String,
    expires_at_ms: u64,
    write_allowed: bool,
    exact_only: bool,
}

struct BrokerInner {
    pending: BTreeMap<u64, PendingEntry>,
    seq_by_id: HashMap<String, u64>,
    /// `(node_id, normalized_scope_key, grant_key) -> expires_at_ms`
    scoped_grants: HashMap<(String, String, String), u64>,
    /// `(node_id, normalized_grant_scope) -> SandboxGrantEntry`
    sandbox_grants: HashMap<(String, String), SandboxGrantEntry>,
    recent: VecDeque<ResolvedApprovalRecord>,
}

pub struct ApprovalBroker {
    seq: AtomicU64,
    inner: Mutex<BrokerInner>,
}

struct PendingCleanupGuard {
    broker: Arc<ApprovalBroker>,
    seq: u64,
    disarmed: bool,
}

impl Drop for PendingCleanupGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            self.broker.cancel_pending_by_seq(self.seq, "cancelled");
        }
    }
}

pub fn normalize_scope_key(raw: &str) -> String {
    let norm = raw.trim().replace('\\', "/");
    let stripped = if norm.len() > 1 {
        norm.trim_end_matches('/')
    } else {
        norm.as_str()
    };
    let is_windows_path = cfg!(windows)
        || (stripped.len() >= 2
            && stripped.as_bytes()[0].is_ascii_alphabetic()
            && stripped.as_bytes()[1] == b':');
    if is_windows_path {
        stripped.to_ascii_lowercase()
    } else {
        stripped.to_string()
    }
}

impl Default for ApprovalBroker {
    fn default() -> Self {
        Self {
            seq: AtomicU64::new(0),
            inner: Mutex::new(BrokerInner {
                pending: BTreeMap::new(),
                seq_by_id: HashMap::new(),
                scoped_grants: HashMap::new(),
                sandbox_grants: HashMap::new(),
                recent: VecDeque::with_capacity(MAX_RECENT_DECISIONS),
            }),
        }
    }
}

impl ApprovalBroker {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// 检查当前 `(node_id, scope_key)` 是否对命令中的**全部** `AskHit` 均拥有未过期的工作区级同类放行授权。
    /// 先只读校验全部命中，仅在 100% 全部命中时才统一续期 TTL，杜绝复合命令部分未命中却误续期已有缓存。
    pub fn has_scoped_grant(&self, node_id: &str, scope_key: &str, hits: &[AskHit]) -> bool {
        if hits.is_empty() {
            return false;
        }
        let now = now_ms();
        let norm_scope = normalize_scope_key(scope_key);
        let Ok(mut guard) = self.inner.lock() else {
            return false;
        };
        guard.scoped_grants.retain(|_, &mut exp| exp > now);
        let keys: Vec<(String, String, String)> = hits
            .iter()
            .map(|h| {
                (
                    node_id.to_string(),
                    norm_scope.clone(),
                    h.grant_key.clone(),
                )
            })
            .collect();
        if !keys.iter().all(|k| guard.scoped_grants.contains_key(k)) {
            return false;
        }
        let next_exp = now.saturating_add(SESSION_GRANT_TTL_MS);
        for k in keys {
            if let Some(exp) = guard.scoped_grants.get_mut(&k) {
                *exp = next_exp;
            }
        }
        true
    }

    /// 检查当前 `(node_id, abs_path, write_required)` 是否命中尚未过期的 30 分钟跨目录授权缓存。
    /// - 只读授权绝不覆盖写入/执行请求；写入授权向下兼容只读请求；
    /// - 命中时自动续期 30 分钟 TTL，并返回对应的规范授权根路径（`raw_scope`）及是否精确单路径授权。
    pub fn find_sandbox_grant(
        &self,
        node_id: &str,
        abs_path: &str,
        write_required: bool,
    ) -> Option<(String, bool)> {
        let now = now_ms();
        let norm_target = normalize_scope_key(abs_path);
        if norm_target.is_empty() {
            return None;
        }
        let Ok(mut guard) = self.inner.lock() else {
            return None;
        };
        guard.sandbox_grants.retain(|_, entry| entry.expires_at_ms > now);

        let mut best_key: Option<(String, String)> = None;
        let mut best_len: usize = 0;

        for ((nid, norm_scope), entry) in &guard.sandbox_grants {
            if nid != node_id {
                continue;
            }
            if write_required && !entry.write_allowed {
                continue;
            }
            let matched = if entry.exact_only {
                norm_target == *norm_scope
            } else {
                !norm_scope.is_empty()
                    && norm_scope != "/"
                    && !(norm_scope.len() == 2
                        && norm_scope.as_bytes()[0].is_ascii_alphabetic()
                        && norm_scope.as_bytes()[1] == b':')
                    && (norm_target == *norm_scope
                        || (norm_target.starts_with(norm_scope.as_str())
                            && norm_target.as_bytes().get(norm_scope.len()) == Some(&b'/')))
            };
            if matched && norm_scope.len() >= best_len {
                best_len = norm_scope.len();
                best_key = Some((nid.clone(), norm_scope.clone()));
            }
        }

        if let Some(key) = best_key
            && let Some(entry) = guard.sandbox_grants.get_mut(&key)
        {
            entry.expires_at_ms = now.saturating_add(SESSION_GRANT_TTL_MS);
            return Some((entry.raw_scope.clone(), entry.exact_only));
        }
        None
    }

    pub fn clear_all_grants(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.scoped_grants.clear();
            guard.sandbox_grants.clear();
        }
    }

    pub async fn wait_for_approval(
        self: &Arc<Self>,
        params: ApprovalCreateParams,
        timeout_sec: u64,
    ) -> ApprovalOutcome {
        let clamped_sec = timeout_sec.clamp(15, 600);
        let now = now_ms();
        let expires_at_ms = now.saturating_add(clamped_sec.saturating_mul(1_000));
        let sid_short: String = if params.session_id.is_empty() || params.session_id == "stdio" {
            "stdio".to_string()
        } else {
            params.session_id.chars().take(8).collect()
        };

        let (tx, rx) = oneshot::channel();
        let seq = {
            let Ok(mut guard) = self.inner.lock() else {
                return ApprovalOutcome::Denied {
                    note: Some("审批队列状态异常，请稍后重试".to_string()),
                };
            };
            if guard.pending.len() >= MAX_PENDING_APPROVALS {
                return ApprovalOutcome::Denied {
                    note: Some(format!(
                        "待审批高危命令队列已满（上限 {MAX_PENDING_APPROVALS} 条），已拒绝本次请求；请先在客户端处理待审队列后重试。"
                    )),
                };
            }
            let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
            let id = format!("appr-{seq}");
            let view = PendingApprovalView {
                id: id.clone(),
                seq,
                kind: params.kind,
                created_at_ms: now,
                expires_at_ms,
                remaining_ms: clamped_sec.saturating_mul(1_000),
                tool_name: params.tool_name,
                session_id: params.session_id,
                sid: sid_short,
                agent_role: params.agent_role,
                is_subagent: params.is_subagent,
                node_id: params.node_id,
                node_label: params.node_label,
                target_id: params.target_id,
                target_label: params.target_label,
                cwd: params.cwd.replace('\\', "/"),
                shell_kind: params.shell_kind,
                command: redact_command(&params.raw_command),
                command_summary: redact_command_summary(&params.raw_command),
                matched_rule: params.matched_rule,
                reason: params.reason,
                hits: params.hits,
                target_path: params.target_path.map(|s| s.replace('\\', "/")),
                grant_scope: params.grant_scope.map(|s| s.replace('\\', "/")),
                write_required: params.write_required,
                exact_scope_only: params.exact_scope_only,
            };
            guard.seq_by_id.insert(id, seq);
            guard.pending.insert(
                seq,
                PendingEntry {
                    view,
                    scope_key: normalize_scope_key(&params.scope_key),
                    tx,
                },
            );
            seq
        };

        let mut cleanup = PendingCleanupGuard {
            broker: Arc::clone(self),
            seq,
            disarmed: false,
        };

        match tokio::time::timeout(Duration::from_secs(clamped_sec), rx).await {
            Ok(Ok((decision, note))) => {
                cleanup.disarmed = true;
                match decision {
                    ApprovalDecisionKind::AllowOnce | ApprovalDecisionKind::AllowSession => {
                        ApprovalOutcome::Allowed(decision)
                    }
                    ApprovalDecisionKind::Deny => ApprovalOutcome::Denied { note },
                }
            }
            Ok(Err(_)) => {
                cleanup.disarmed = true;
                ApprovalOutcome::Cancelled
            }
            Err(_) => {
                cleanup.disarmed = true;
                self.cancel_pending_by_seq(seq, "timeout");
                ApprovalOutcome::TimedOut
            }
        }
    }

    pub fn decide(
        &self,
        id: &str,
        decision: ApprovalDecisionKind,
        note: Option<String>,
    ) -> Result<ResolvedApprovalRecord, String> {
        let trimmed_id = id.trim();
        let now = now_ms();
        let mut guard = self.inner.lock().map_err(|_| "授权锁异常".to_string())?;
        let Some(seq) = guard.seq_by_id.remove(trimmed_id) else {
            return Err(format!("授权请求 {trimmed_id} 不存在、已超时或已被处理"));
        };
        let Some(entry) = guard.pending.remove(&seq) else {
            return Err(format!("授权请求 {trimmed_id} 已结束"));
        };

        if decision == ApprovalDecisionKind::AllowSession {
            let exp = now.saturating_add(SESSION_GRANT_TTL_MS);
            match entry.view.kind {
                ApprovalKind::Command => {
                    for h in &entry.view.hits {
                        guard.scoped_grants.insert(
                            (
                                entry.view.node_id.clone(),
                                entry.scope_key.clone(),
                                h.grant_key.clone(),
                            ),
                            exp,
                        );
                    }
                }
                ApprovalKind::SandboxAccess => {
                    if let Some(ref raw_scope) = entry.view.grant_scope {
                        let norm_scope = normalize_scope_key(raw_scope);
                        if !norm_scope.is_empty() {
                            let is_fs_root = norm_scope == "/"
                                || (norm_scope.len() == 2
                                    && norm_scope.as_bytes()[0].is_ascii_alphabetic()
                                    && norm_scope.as_bytes()[1] == b':');
                            let exact_only = entry.view.exact_scope_only || is_fs_root;
                            let key = (entry.view.node_id.clone(), norm_scope);
                            let prev_write = guard
                                .sandbox_grants
                                .get(&key)
                                .filter(|g| g.expires_at_ms > now)
                                .is_some_and(|g| g.write_allowed);
                            guard.sandbox_grants.insert(
                                key,
                                SandboxGrantEntry {
                                    raw_scope: raw_scope.clone(),
                                    expires_at_ms: exp,
                                    write_allowed: prev_write || entry.view.write_required,
                                    exact_only,
                                },
                            );
                        }
                    }
                }
            }
        }

        let clean_note = note
            .map(|s| s.trim().chars().take(200).collect::<String>())
            .filter(|s| !s.is_empty());

        let outcome_str = match decision {
            ApprovalDecisionKind::AllowOnce => "allow_once",
            ApprovalDecisionKind::AllowSession => "allow_session",
            ApprovalDecisionKind::Deny => "deny",
        };
        let record = ResolvedApprovalRecord {
            id: entry.view.id.clone(),
            seq: entry.view.seq,
            decided_at_ms: now,
            outcome: outcome_str.to_string(),
            tool_name: entry.view.tool_name.clone(),
            sid: entry.view.sid.clone(),
            node_id: entry.view.node_id.clone(),
            cwd: entry.view.cwd.clone(),
            command_summary: entry.view.command_summary.clone(),
            matched_rule: entry.view.matched_rule.clone(),
            note: clean_note.clone(),
        };
        if guard.recent.len() >= MAX_RECENT_DECISIONS {
            guard.recent.pop_front();
        }
        guard.recent.push_back(record.clone());

        let _ = entry.tx.send((decision, clean_note));
        Ok(record)
    }

    pub fn list_snapshot(&self) -> (Vec<PendingApprovalView>, Vec<ResolvedApprovalRecord>, usize) {
        self.list_snapshot_redacted(&[])
    }

    pub fn list_snapshot_redacted(
        &self,
        secrets: &[String],
    ) -> (Vec<PendingApprovalView>, Vec<ResolvedApprovalRecord>, usize) {
        let now = now_ms();
        let Ok(mut guard) = self.inner.lock() else {
            return (Vec::new(), Vec::new(), 0);
        };
        guard.scoped_grants.retain(|_, &mut exp| exp > now);
        guard.sandbox_grants.retain(|_, g| g.expires_at_ms > now);
        let active_grants = guard.scoped_grants.len() + guard.sandbox_grants.len();
        let pending: Vec<PendingApprovalView> = guard
            .pending
            .values()
            .map(|e| {
                let mut v = e.view.clone();
                v.remaining_ms = v.expires_at_ms.saturating_sub(now);
                v.command = redact_with_secrets(&v.command, secrets);
                v.command_summary = redact_with_secrets(&v.command_summary, secrets);
                v.reason = redact_with_secrets(&v.reason, secrets);
                if let Some(ref p) = v.target_path {
                    v.target_path = Some(redact_with_secrets(p, secrets));
                }
                if let Some(ref s) = v.grant_scope {
                    v.grant_scope = Some(redact_with_secrets(s, secrets));
                }
                for h in &mut v.hits {
                    h.segment = redact_with_secrets(&h.segment, secrets);
                    h.why = redact_with_secrets(&h.why, secrets);
                }
                v
            })
            .collect();
        let mut recent: Vec<ResolvedApprovalRecord> = guard
            .recent
            .iter()
            .map(|r| {
                let mut c = r.clone();
                c.command_summary = redact_with_secrets(&c.command_summary, secrets);
                if let Some(ref n) = c.note {
                    c.note = Some(redact_with_secrets(n, secrets));
                }
                c
            })
            .collect();
        recent.reverse();
        (pending, recent, active_grants)
    }

    pub fn status_digest(&self) -> ApprovalStatusDigest {
        let Ok(guard) = self.inner.lock() else {
            return ApprovalStatusDigest::default();
        };
        let pending_count = guard.pending.len();
        let latest = guard.pending.values().next_back();
        ApprovalStatusDigest {
            pending_count,
            latest_seq: latest.map(|e| e.view.seq).unwrap_or(0),
            latest_summary: latest.map(|e| e.view.command_summary.clone()),
            latest_rule: latest.map(|e| e.view.matched_rule.clone()),
        }
    }

    fn cancel_pending_by_seq(&self, seq: u64, outcome: &str) {
        let now = now_ms();
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        if let Some(entry) = guard.pending.remove(&seq) {
            guard.seq_by_id.remove(&entry.view.id);
            if guard.recent.len() >= MAX_RECENT_DECISIONS {
                guard.recent.pop_front();
            }
            guard.recent.push_back(ResolvedApprovalRecord {
                id: entry.view.id,
                seq: entry.view.seq,
                decided_at_ms: now,
                outcome: outcome.to_string(),
                tool_name: entry.view.tool_name,
                sid: entry.view.sid,
                node_id: entry.view.node_id,
                cwd: entry.view.cwd,
                command_summary: entry.view.command_summary,
                matched_rule: entry.view.matched_rule,
                note: None,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn approval_broker_supports_allow_session_grant_and_raii_drop_cleanup() {
        let broker = ApprovalBroker::new();
        let hit = AskHit {
            rule: "批量文件删除".into(),
            grant_key: "builtin:batch_delete".into(),
            executable: "rm".into(),
            why: "批量删除文件".into(),
            segment: "rm *.tmp".into(),
        };

        let b2 = Arc::clone(&broker);
        let hit_clone = hit.clone();
        let waiter = tokio::spawn(async move {
            b2.wait_for_approval(
                ApprovalCreateParams {
                    kind: ApprovalKind::Command,
                    tool_name: "bash".into(),
                    session_id: "sid-11112222".into(),
                    agent_role: None,
                    is_subagent: false,
                    node_id: "local".into(),
                    node_label: "本机主控".into(),
                    scope_key: "D:/repo".into(),
                    target_id: None,
                    target_label: None,
                    cwd: "D:/repo".into(),
                    shell_kind: "git-bash".into(),
                    raw_command: "rm *.tmp".into(),
                    matched_rule: "批量文件删除".into(),
                    reason: "测试删除".into(),
                    hits: vec![hit_clone],
                    target_path: None,
                    grant_scope: None,
                    write_required: false,
                    exact_scope_only: false,
                },
                30,
            )
            .await
        });

        tokio::time::sleep(Duration::from_millis(25)).await;
        let (pending, _, _) = broker.list_snapshot();
        assert_eq!(pending.len(), 1);
        let id = pending[0].id.clone();

        broker
            .decide(&id, ApprovalDecisionKind::AllowSession, None)
            .unwrap();
        let out = waiter.await.unwrap();
        assert!(matches!(
            out,
            ApprovalOutcome::Allowed(ApprovalDecisionKind::AllowSession)
        ));

        // 同一节点同工作区同类型规则命中 30 分钟放行缓存（跨会话自动复用）；
        // 不同节点、不同目录或不同危险规则（如 rm -rf）绝不误放行
        assert!(broker.has_scoped_grant("local", "d:\\repo", std::slice::from_ref(&hit)));
        assert!(!broker.has_scoped_grant("node-other", "d:\\repo", std::slice::from_ref(&hit)));
        assert!(!broker.has_scoped_grant("local", "D:/other-repo", std::slice::from_ref(&hit)));
        let rf_hit = AskHit {
            rule: "递归强制删除 (rm -rf)".into(),
            grant_key: "builtin:rm_rf".into(),
            executable: "rm".into(),
            why: "递归删除".into(),
            segment: "rm -rf dist".into(),
        };
        assert!(!broker.has_scoped_grant("local", "D:/repo", &[rf_hit]));

        // 模拟 30 分钟到期后过期清理语义保持不变
        {
            let mut guard = broker.inner.lock().unwrap();
            let expired = now_ms().saturating_sub(1);
            for exp in guard.scoped_grants.values_mut() {
                *exp = expired;
            }
        }
        assert!(!broker.has_scoped_grant("local", "D:/repo", std::slice::from_ref(&hit)));
        let (_, _, active_grants) = broker.list_snapshot();
        assert_eq!(active_grants, 0);
    }

    #[tokio::test]
    async fn approval_broker_rejects_21st_pending_request_when_queue_is_full() {
        let broker = ApprovalBroker::new();
        let make_params = |idx: usize| ApprovalCreateParams {
            kind: ApprovalKind::Command,
            tool_name: "bash".into(),
            session_id: format!("sid-{idx}"),
            agent_role: None,
            is_subagent: false,
            node_id: "local".into(),
            node_label: "本机主控".into(),
            scope_key: "D:/repo".into(),
            target_id: None,
            target_label: None,
            cwd: "D:/repo".into(),
            shell_kind: "git-bash".into(),
            raw_command: format!("rm -rf temp-{idx}"),
            matched_rule: "递归强制删除 (rm -rf)".into(),
            reason: "测试队列上限".into(),
            hits: vec![AskHit {
                rule: "递归强制删除 (rm -rf)".into(),
                grant_key: "builtin:rm_rf".into(),
                executable: "rm".into(),
                why: "递归删除".into(),
                segment: format!("rm -rf temp-{idx}"),
            }],
            target_path: None,
            grant_scope: None,
            write_required: false,
            exact_scope_only: false,
        };

        let mut waiters = Vec::with_capacity(MAX_PENDING_APPROVALS);
        for idx in 0..MAX_PENDING_APPROVALS {
            let b = Arc::clone(&broker);
            let params = make_params(idx);
            waiters.push(tokio::spawn(async move {
                b.wait_for_approval(params, 30).await
            }));
        }

        // 等待 20 条全部进入待审队列
        for _ in 0..50 {
            if broker.status_digest().pending_count == MAX_PENDING_APPROVALS {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(broker.status_digest().pending_count, MAX_PENDING_APPROVALS);

        // 第 21 条应被立即拒绝并返回清晰可读提示，队列长度保持 20
        let overflow = broker.wait_for_approval(make_params(MAX_PENDING_APPROVALS), 30).await;
        match overflow {
            ApprovalOutcome::Denied { note: Some(msg) } => {
                assert!(
                    msg.contains(&MAX_PENDING_APPROVALS.to_string()) && msg.contains("队列已满"),
                    "unexpected overflow rejection note: {msg}"
                );
            }
            other => panic!("expected Denied with queue-full note, got {other:?}"),
        }
        assert_eq!(broker.status_digest().pending_count, MAX_PENDING_APPROVALS);

        // 释放全部挂起请求，确保无泄漏
        let (pending, _, _) = broker.list_snapshot();
        for item in pending {
            let _ = broker.decide(&item.id, ApprovalDecisionKind::Deny, None);
        }
        for handle in waiters {
            let _ = handle.await;
        }
        assert_eq!(broker.status_digest().pending_count, 0);
    }

    #[tokio::test]
    async fn approval_broker_sandbox_grants_enforce_prefix_rw_and_exact_bounds() {
        let broker = ApprovalBroker::new();

        // 1. 允许 30 分钟只读授权 D:/projects/docs
        let b1 = Arc::clone(&broker);
        let waiter = tokio::spawn(async move {
            b1.wait_for_approval(
                ApprovalCreateParams {
                    kind: ApprovalKind::SandboxAccess,
                    tool_name: "read".into(),
                    session_id: "sid-sandbox-1".into(),
                    agent_role: None,
                    is_subagent: false,
                    node_id: "local".into(),
                    node_label: "本机主控".into(),
                    scope_key: "D:/projects/docs".into(),
                    target_id: Some("demo".into()),
                    target_label: Some("demo".into()),
                    cwd: "D:/workspace/demo".into(),
                    shell_kind: "read".into(),
                    raw_command: "read D:/projects/docs/README.md".into(),
                    matched_rule: "跨目录读取授权".into(),
                    reason: "目标路径超出当前工作区沙箱".into(),
                    hits: Vec::new(),
                    target_path: Some("D:/projects/docs/README.md".into()),
                    grant_scope: Some("D:/projects/docs".into()),
                    write_required: false,
                    exact_scope_only: false,
                },
                30,
            )
            .await
        });

        tokio::time::sleep(Duration::from_millis(25)).await;
        let (pending, _, _) = broker.list_snapshot();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].kind, ApprovalKind::SandboxAccess);
        let id = pending[0].id.clone();

        broker
            .decide(&id, ApprovalDecisionKind::AllowSession, None)
            .unwrap();
        assert!(matches!(
            waiter.await.unwrap(),
            ApprovalOutcome::Allowed(ApprovalDecisionKind::AllowSession)
        ));

        // 子文件与深层文件只读命中；兄弟前缀 docs2 不命中；写入不越权放行
        assert_eq!(
            broker.find_sandbox_grant("local", "d:\\projects\\docs\\src\\main.rs", false),
            Some(("D:/projects/docs".into(), false))
        );
        assert_eq!(
            broker.find_sandbox_grant("local", "D:/projects/docs2/README.md", false),
            None
        );
        assert_eq!(
            broker.find_sandbox_grant("local", "D:/projects/docs/README.md", true),
            None
        );
        assert_eq!(
            broker.find_sandbox_grant("node-2", "D:/projects/docs/README.md", false),
            None
        );

        // 2. 写入授权升级后同时覆写读与写
        let b2 = Arc::clone(&broker);
        let waiter2 = tokio::spawn(async move {
            b2.wait_for_approval(
                ApprovalCreateParams {
                    kind: ApprovalKind::SandboxAccess,
                    tool_name: "write".into(),
                    session_id: "sid-sandbox-1".into(),
                    agent_role: None,
                    is_subagent: false,
                    node_id: "local".into(),
                    node_label: "本机主控".into(),
                    scope_key: "D:/projects/docs".into(),
                    target_id: None,
                    target_label: None,
                    cwd: "D:/workspace/demo".into(),
                    shell_kind: "write".into(),
                    raw_command: "write D:/projects/docs/README.md".into(),
                    matched_rule: "跨目录写入授权".into(),
                    reason: "写入目标超出当前工作区沙箱".into(),
                    hits: Vec::new(),
                    target_path: Some("D:/projects/docs/README.md".into()),
                    grant_scope: Some("D:/projects/docs".into()),
                    write_required: true,
                    exact_scope_only: false,
                },
                30,
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(25)).await;
        let (pending2, _, _) = broker.list_snapshot();
        broker
            .decide(&pending2[0].id, ApprovalDecisionKind::AllowSession, None)
            .unwrap();
        let _ = waiter2.await.unwrap();

        assert_eq!(
            broker.find_sandbox_grant("local", "D:/projects/docs/README.md", true),
            Some(("D:/projects/docs".into(), false))
        );
        assert_eq!(
            broker.find_sandbox_grant("local", "D:/projects/docs/other.rs", false),
            Some(("D:/projects/docs".into(), false))
        );

        // 3. 盘符直属单文件严格精确匹配，绝不放行同盘其他文件
        let b3 = Arc::clone(&broker);
        let waiter3 = tokio::spawn(async move {
            b3.wait_for_approval(
                ApprovalCreateParams {
                    kind: ApprovalKind::SandboxAccess,
                    tool_name: "read".into(),
                    session_id: "sid-sandbox-1".into(),
                    agent_role: None,
                    is_subagent: false,
                    node_id: "local".into(),
                    node_label: "本机主控".into(),
                    scope_key: "D:/orphan.txt".into(),
                    target_id: None,
                    target_label: None,
                    cwd: "D:/workspace/demo".into(),
                    shell_kind: "read".into(),
                    raw_command: "read D:/orphan.txt".into(),
                    matched_rule: "跨目录读取授权".into(),
                    reason: "目标路径超出当前工作区沙箱".into(),
                    hits: Vec::new(),
                    target_path: Some("D:/orphan.txt".into()),
                    grant_scope: Some("D:/orphan.txt".into()),
                    write_required: false,
                    exact_scope_only: true,
                },
                30,
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(25)).await;
        let (pending3, _, _) = broker.list_snapshot();
        broker
            .decide(&pending3[0].id, ApprovalDecisionKind::AllowSession, None)
            .unwrap();
        let _ = waiter3.await.unwrap();

        assert_eq!(
            broker.find_sandbox_grant("local", "D:/orphan.txt", false),
            Some(("D:/orphan.txt".into(), true))
        );
        assert_eq!(
            broker.find_sandbox_grant("local", "D:/other.txt", false),
            None
        );

        let (_, _, active_grants) = broker.list_snapshot();
        assert_eq!(active_grants, 2);
        broker.clear_all_grants();
        let (_, _, after_clear) = broker.list_snapshot();
        assert_eq!(after_clear, 0);
    }
}
