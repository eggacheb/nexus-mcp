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

#[derive(Debug, Clone)]
pub struct ApprovalCreateParams {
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingApprovalView {
    pub id: String,
    pub seq: u64,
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

struct BrokerInner {
    pending: BTreeMap<u64, PendingEntry>,
    seq_by_id: HashMap<String, u64>,
    /// `(node_id, normalized_scope_key, grant_key) -> expires_at_ms`
    scoped_grants: HashMap<(String, String, String), u64>,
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

    pub fn clear_all_grants(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.scoped_grants.clear();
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
        let active_grants = guard.scoped_grants.len();
        let pending: Vec<PendingApprovalView> = guard
            .pending
            .values()
            .map(|e| {
                let mut v = e.view.clone();
                v.remaining_ms = v.expires_at_ms.saturating_sub(now);
                v.command = redact_with_secrets(&v.command, secrets);
                v.command_summary = redact_with_secrets(&v.command_summary, secrets);
                v.reason = redact_with_secrets(&v.reason, secrets);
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
}
