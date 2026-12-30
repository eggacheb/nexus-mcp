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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxAccessKind {
    Read,
    Write,
    Exec,
}

impl SandboxAccessKind {
    pub const fn requires_write(self) -> bool {
        matches!(self, Self::Write)
    }

    pub const fn requires_exec(self) -> bool {
        matches!(self, Self::Exec)
    }

    /// 静态目录白名单中的 `readonly: true` 同时禁止文件写入与命令执行。
    pub const fn requires_write_or_exec(self) -> bool {
        !matches!(self, Self::Read)
    }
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
    #[serde(rename = "writeRequired", default)]
    pub write_required: bool,
    #[serde(rename = "execRequired", default)]
    pub exec_required: bool,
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
    exec_allowed: bool,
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

fn is_windows_drive_or_unc(stripped: &str) -> bool {
    (stripped.len() >= 2
        && stripped.as_bytes()[0].is_ascii_alphabetic()
        && stripped.as_bytes()[1] == b':')
        || stripped.starts_with("//")
}

/// 越界/动态删除规则禁止写入或命中 30 分钟同类放行缓存，每次必须显式确认。
fn is_non_cacheable_command_grant(grant_key: &str) -> bool {
    grant_key == "builtin:outside_delete" || grant_key.ends_with("_outside")
}

/// 判定已规范化的作用域键是否为文件系统根目录（`/`、Windows 盘符根 `C:`/`C:/` 或 UNC 共享根 `//server/share`）。
fn is_filesystem_root_scope(norm_scope: &str) -> bool {
    if norm_scope.is_empty() || norm_scope == "/" {
        return true;
    }
    let b = norm_scope.as_bytes();
    if b.len() >= 2
        && b.len() <= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b.len() == 2 || b[2] == b'/')
    {
        return true;
    }
    if let Some(unc) = norm_scope.strip_prefix("//") {
        let segs: Vec<&str> = unc.split('/').filter(|p| !p.is_empty()).collect();
        return segs.len() <= 2;
    }
    false
}

/// 按节点与路径形态归一化作用域键：
/// - 含 Windows 盘符或 UNC 前缀的路径始终折叠 ASCII 大小写；
/// - 本机节点（`node_id == "local"`）按当前宿主平台规则处理（Windows 折叠大小写）；
/// - 远端非 Windows 节点路径不按 Windows 宿主盲目转小写，保护 Linux 大小写敏感路径隔离。
pub fn normalize_scope_key_for_node(node_id: &str, raw: &str) -> String {
    let norm = raw.trim().replace('\\', "/");
    let stripped = if norm.len() > 1 {
        let trimmed = norm.trim_end_matches('/');
        if trimmed.is_empty() && norm.starts_with('/') {
            "/"
        } else {
            trimmed
        }
    } else {
        norm.as_str()
    };
    let fold_case = is_windows_drive_or_unc(stripped) || (node_id == "local" && cfg!(windows));
    if fold_case {
        stripped.to_ascii_lowercase()
    } else {
        stripped.to_string()
    }
}

/// 向后兼容的单参数作用域归一化：仅对 Windows 盘符/UNC 路径折叠大小写，不盲目对远端 POSIX 路径转小写。
pub fn normalize_scope_key(raw: &str) -> String {
    normalize_scope_key_for_node("", raw)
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
    /// 先只读校验全部命中，仅在 100% 全部命中时才统一续期 TTL，杜绝复合命令部分未命中却误续期已有缓存；
    /// 越界/动态删除类 `grant_key` 永不命中 30 分钟缓存。
    pub fn has_scoped_grant(&self, node_id: &str, scope_key: &str, hits: &[AskHit]) -> bool {
        if hits.is_empty()
            || hits
                .iter()
                .any(|h| is_non_cacheable_command_grant(&h.grant_key))
        {
            return false;
        }
        let now = now_ms();
        let norm_scope = normalize_scope_key_for_node(node_id, scope_key);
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

    /// 向后兼容的跨目录授权缓存查询（`false` -> `Read`，`true` -> `Write`）。
    pub fn find_sandbox_grant(
        &self,
        node_id: &str,
        abs_path: &str,
        write_required: bool,
    ) -> Option<(String, bool)> {
        let kind = if write_required {
            SandboxAccessKind::Write
        } else {
            SandboxAccessKind::Read
        };
        self.find_sandbox_grant_for_kind(node_id, abs_path, kind)
    }

    /// 检查当前 `(node_id, abs_path, kind)` 是否命中尚未过期的 30 分钟跨目录授权缓存。
    /// - `Read` 仅需条目存在；`Write` 需 `write_allowed`；`Exec` 需 `exec_allowed`（写入与命令执行严格解耦）；
    /// - 文件系统根目录永不命中 30 分钟缓存；
    /// - 命中时自动续期 30 分钟 TTL，并返回对应的规范授权根路径（`raw_scope`）及是否精确单路径授权。
    pub fn find_sandbox_grant_for_kind(
        &self,
        node_id: &str,
        abs_path: &str,
        kind: SandboxAccessKind,
    ) -> Option<(String, bool)> {
        let now = now_ms();
        let norm_target = normalize_scope_key_for_node(node_id, abs_path);
        if norm_target.is_empty() || is_filesystem_root_scope(&norm_target) {
            return None;
        }
        let Ok(mut guard) = self.inner.lock() else {
            return None;
        };
        guard.sandbox_grants.retain(|_, entry| entry.expires_at_ms > now);

        let mut best_key: Option<(String, String)> = None;
        let mut best_len: usize = 0;

        for ((nid, norm_scope), entry) in &guard.sandbox_grants {
            if nid != node_id || is_filesystem_root_scope(norm_scope) {
                continue;
            }
            match kind {
                SandboxAccessKind::Read => {}
                SandboxAccessKind::Write => {
                    if !entry.write_allowed {
                        continue;
                    }
                }
                SandboxAccessKind::Exec => {
                    if !entry.exec_allowed {
                        continue;
                    }
                }
            }
            let matched = if entry.exact_only {
                norm_target == *norm_scope
            } else {
                !norm_scope.is_empty()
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
        self.wait_for_approval_with_exec(params, false, timeout_sec)
            .await
    }

    pub async fn wait_for_approval_with_exec(
        self: &Arc<Self>,
        params: ApprovalCreateParams,
        exec_required: bool,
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
            let norm_scope = normalize_scope_key_for_node(&params.node_id, &params.scope_key);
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
                exec_required,
                exact_scope_only: params.exact_scope_only,
            };
            guard.seq_by_id.insert(id, seq);
            guard.pending.insert(
                seq,
                PendingEntry {
                    view,
                    scope_key: norm_scope,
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

        let clean_note = note
            .map(|s| s.trim().chars().take(200).collect::<String>())
            .filter(|s| !s.is_empty());

        // 修复超时/断连竞态：若等待方通道已关闭或结果投递失败，绝不写入 30 分钟授权缓存或成功记录
        if entry.tx.is_closed() || entry.tx.send((decision, clean_note.clone())).is_err() {
            return Err(format!("授权请求 {trimmed_id} 已超时或已取消，无法生效"));
        }

        if decision == ApprovalDecisionKind::AllowSession {
            let exp = now.saturating_add(SESSION_GRANT_TTL_MS);
            match entry.view.kind {
                ApprovalKind::Command => {
                    for h in &entry.view.hits {
                        if !is_non_cacheable_command_grant(&h.grant_key) {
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
                }
                ApprovalKind::SandboxAccess => {
                    if let Some(ref raw_scope) = entry.view.grant_scope {
                        let norm_scope =
                            normalize_scope_key_for_node(&entry.view.node_id, raw_scope);
                        if !norm_scope.is_empty() && !is_filesystem_root_scope(&norm_scope) {
                            let key = (entry.view.node_id.clone(), norm_scope);
                            let (prev_write, prev_exec) = guard
                                .sandbox_grants
                                .get(&key)
                                .filter(|g| g.expires_at_ms > now)
                                .map(|g| (g.write_allowed, g.exec_allowed))
                                .unwrap_or((false, false));
                            guard.sandbox_grants.insert(
                                key,
                                SandboxGrantEntry {
                                    raw_scope: raw_scope.clone(),
                                    expires_at_ms: exp,
                                    write_allowed: prev_write || entry.view.write_required,
                                    exec_allowed: prev_exec || entry.view.exec_required,
                                    exact_only: entry.view.exact_scope_only,
                                },
                            );
                        }
                    }
                }
            }
        }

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
            note: clean_note,
        };
        if guard.recent.len() >= MAX_RECENT_DECISIONS {
            guard.recent.pop_front();
        }
        guard.recent.push_back(record.clone());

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

    #[tokio::test]
    async fn approval_broker_decouples_write_and_exec_grants_and_blocks_fs_root_cache() {
        let broker = ApprovalBroker::new();

        // 1. Write 30 分钟授权：序列化包含 writeRequired=true, execRequired=false；绝不放行 Exec
        let b_write = Arc::clone(&broker);
        let w_write = tokio::spawn(async move {
            b_write
                .wait_for_approval_with_exec(
                    ApprovalCreateParams {
                        kind: ApprovalKind::SandboxAccess,
                        tool_name: "write".into(),
                        session_id: "sid-decouple-1".into(),
                        agent_role: None,
                        is_subagent: false,
                        node_id: "local".into(),
                        node_label: "本机主控".into(),
                        scope_key: "D:/projects/app".into(),
                        target_id: None,
                        target_label: None,
                        cwd: "D:/workspace".into(),
                        shell_kind: "write".into(),
                        raw_command: "write D:/projects/app/a.txt".into(),
                        matched_rule: "跨目录写入授权".into(),
                        reason: "写入目标超出当前工作区沙箱".into(),
                        hits: Vec::new(),
                        target_path: Some("D:/projects/app/a.txt".into()),
                        grant_scope: Some("D:/projects/app".into()),
                        write_required: true,
                        exact_scope_only: false,
                    },
                    false,
                    30,
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(25)).await;
        let (pending_w, _, _) = broker.list_snapshot();
        assert_eq!(pending_w.len(), 1);
        let json_w = serde_json::to_value(&pending_w[0]).unwrap();
        assert_eq!(json_w["writeRequired"], serde_json::json!(true));
        assert_eq!(json_w["execRequired"], serde_json::json!(false));
        broker
            .decide(&pending_w[0].id, ApprovalDecisionKind::AllowSession, None)
            .unwrap();
        let _ = w_write.await.unwrap();

        assert!(broker
            .find_sandbox_grant_for_kind("local", "D:/projects/app/a.txt", SandboxAccessKind::Read)
            .is_some());
        assert!(broker
            .find_sandbox_grant_for_kind("local", "D:/projects/app/a.txt", SandboxAccessKind::Write)
            .is_some());
        assert_eq!(
            broker.find_sandbox_grant_for_kind(
                "local",
                "D:/projects/app/a.txt",
                SandboxAccessKind::Exec
            ),
            None,
            "Write 30 分钟授权绝不能隐式放行 Exec"
        );

        // 2. Exec 30 分钟授权：序列化包含 writeRequired=false, execRequired=true；绝不放行 Write
        let b_exec = Arc::clone(&broker);
        let w_exec = tokio::spawn(async move {
            b_exec
                .wait_for_approval_with_exec(
                    ApprovalCreateParams {
                        kind: ApprovalKind::SandboxAccess,
                        tool_name: "bash".into(),
                        session_id: "sid-decouple-2".into(),
                        agent_role: None,
                        is_subagent: false,
                        node_id: "local".into(),
                        node_label: "本机主控".into(),
                        scope_key: "D:/projects/tools".into(),
                        target_id: None,
                        target_label: None,
                        cwd: "D:/workspace".into(),
                        shell_kind: "bash".into(),
                        raw_command: "bash D:/projects/tools".into(),
                        matched_rule: "跨目录执行授权".into(),
                        reason: "执行目录超出当前工作区沙箱".into(),
                        hits: Vec::new(),
                        target_path: Some("D:/projects/tools".into()),
                        grant_scope: Some("D:/projects/tools".into()),
                        write_required: false,
                        exact_scope_only: false,
                    },
                    true,
                    30,
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(25)).await;
        let (pending_e, _, _) = broker.list_snapshot();
        assert_eq!(pending_e.len(), 1);
        let json_e = serde_json::to_value(&pending_e[0]).unwrap();
        assert_eq!(json_e["writeRequired"], serde_json::json!(false));
        assert_eq!(json_e["execRequired"], serde_json::json!(true));
        broker
            .decide(&pending_e[0].id, ApprovalDecisionKind::AllowSession, None)
            .unwrap();
        let _ = w_exec.await.unwrap();

        assert!(broker
            .find_sandbox_grant_for_kind("local", "D:/projects/tools", SandboxAccessKind::Read)
            .is_some());
        assert!(broker
            .find_sandbox_grant_for_kind("local", "D:/projects/tools", SandboxAccessKind::Exec)
            .is_some());
        assert_eq!(
            broker.find_sandbox_grant_for_kind(
                "local",
                "D:/projects/tools/a.txt",
                SandboxAccessKind::Write
            ),
            None,
            "Exec 30 分钟授权绝不能隐式放行 Write"
        );

        // 3. 文件系统根目录即使走 AllowSession 也绝不落表 30 分钟缓存
        for root_scope in ["/", "C:/"] {
            let b_root = Arc::clone(&broker);
            let scope_owned = root_scope.to_string();
            let w_root = tokio::spawn(async move {
                b_root
                    .wait_for_approval_with_exec(
                        ApprovalCreateParams {
                            kind: ApprovalKind::SandboxAccess,
                            tool_name: "read".into(),
                            session_id: "sid-root".into(),
                            agent_role: None,
                            is_subagent: false,
                            node_id: "local".into(),
                            node_label: "本机主控".into(),
                            scope_key: scope_owned.clone(),
                            target_id: None,
                            target_label: None,
                            cwd: "D:/workspace".into(),
                            shell_kind: "read".into(),
                            raw_command: format!("read {scope_owned}"),
                            matched_rule: "跨目录读取授权".into(),
                            reason: "目标路径超出当前工作区沙箱".into(),
                            hits: Vec::new(),
                            target_path: Some(scope_owned.clone()),
                            grant_scope: Some(scope_owned),
                            write_required: false,
                            exact_scope_only: true,
                        },
                        false,
                        30,
                    )
                    .await
            });
            tokio::time::sleep(Duration::from_millis(25)).await;
            let (pending_r, _, _) = broker.list_snapshot();
            broker
                .decide(&pending_r[0].id, ApprovalDecisionKind::AllowSession, None)
                .unwrap();
            let _ = w_root.await.unwrap();
            assert_eq!(
                broker.find_sandbox_grant_for_kind("local", root_scope, SandboxAccessKind::Read),
                None,
                "文件系统根目录 {root_scope} 绝不可进入 30 分钟缓存"
            );
        }
    }

    #[test]
    fn approval_broker_decide_does_not_persist_grant_when_waiter_channel_closed() {
        let broker = ApprovalBroker::new();
        let now = now_ms();

        // 构造已断连/超时的待审条目（rx 立即 drop 使 tx.is_closed() == true）
        let (tx_cmd, rx_cmd) = oneshot::channel();
        drop(rx_cmd);
        let (tx_sb, rx_sb) = oneshot::channel();
        drop(rx_sb);

        let rm_hit = AskHit {
            rule: "递归强制删除 (rm -rf)".into(),
            grant_key: "builtin:rm_rf".into(),
            executable: "rm".into(),
            why: "递归删除".into(),
            segment: "rm -rf dist".into(),
        };

        {
            let mut guard = broker.inner.lock().unwrap();
            guard.seq_by_id.insert("appr-closed-cmd".into(), 101);
            guard.pending.insert(
                101,
                PendingEntry {
                    view: PendingApprovalView {
                        id: "appr-closed-cmd".into(),
                        seq: 101,
                        kind: ApprovalKind::Command,
                        created_at_ms: now,
                        expires_at_ms: now + 30_000,
                        remaining_ms: 30_000,
                        tool_name: "bash".into(),
                        session_id: "sid-closed".into(),
                        sid: "sid-clos".into(),
                        agent_role: None,
                        is_subagent: false,
                        node_id: "local".into(),
                        node_label: "本机主控".into(),
                        target_id: None,
                        target_label: None,
                        cwd: "D:/repo".into(),
                        shell_kind: "git-bash".into(),
                        command: "rm -rf dist".into(),
                        command_summary: "rm -rf dist".into(),
                        matched_rule: "递归强制删除 (rm -rf)".into(),
                        reason: "递归删除".into(),
                        hits: vec![rm_hit.clone()],
                        target_path: None,
                        grant_scope: None,
                        write_required: false,
                        exec_required: false,
                        exact_scope_only: false,
                    },
                    scope_key: normalize_scope_key_for_node("local", "D:/repo"),
                    tx: tx_cmd,
                },
            );

            guard.seq_by_id.insert("appr-closed-sb".into(), 102);
            guard.pending.insert(
                102,
                PendingEntry {
                    view: PendingApprovalView {
                        id: "appr-closed-sb".into(),
                        seq: 102,
                        kind: ApprovalKind::SandboxAccess,
                        created_at_ms: now,
                        expires_at_ms: now + 30_000,
                        remaining_ms: 30_000,
                        tool_name: "write".into(),
                        session_id: "sid-closed".into(),
                        sid: "sid-clos".into(),
                        agent_role: None,
                        is_subagent: false,
                        node_id: "local".into(),
                        node_label: "本机主控".into(),
                        target_id: None,
                        target_label: None,
                        cwd: "D:/repo".into(),
                        shell_kind: "write".into(),
                        command: "write D:/outside/a.txt".into(),
                        command_summary: "write D:/outside/a.txt".into(),
                        matched_rule: "跨目录写入授权".into(),
                        reason: "写入目标超出当前工作区沙箱".into(),
                        hits: Vec::new(),
                        target_path: Some("D:/outside/a.txt".into()),
                        grant_scope: Some("D:/outside".into()),
                        write_required: true,
                        exec_required: false,
                        exact_scope_only: false,
                    },
                    scope_key: normalize_scope_key_for_node("local", "D:/outside"),
                    tx: tx_sb,
                },
            );
        }

        assert!(
            broker
                .decide("appr-closed-cmd", ApprovalDecisionKind::AllowSession, None)
                .is_err(),
            "已关闭通道的命令审批必须返回错误"
        );
        assert!(
            broker
                .decide("appr-closed-sb", ApprovalDecisionKind::AllowSession, None)
                .is_err(),
            "已关闭通道的沙箱审批必须返回错误"
        );

        assert!(!broker.has_scoped_grant("local", "D:/repo", &[rm_hit]));
        assert_eq!(
            broker.find_sandbox_grant_for_kind("local", "D:/outside/a.txt", SandboxAccessKind::Write),
            None
        );
        let (_, recent, active_grants) = broker.list_snapshot();
        assert_eq!(active_grants, 0);
        assert!(recent.is_empty(), "失败投递不得写入成功审批记录");
    }

    #[tokio::test]
    async fn approval_broker_isolates_outside_delete_and_preserves_remote_posix_case() {
        let broker = ApprovalBroker::new();

        // 1. 远端非 Windows 节点路径严格保留大小写，绝不按 Windows 宿主盲目转小写
        assert_eq!(
            normalize_scope_key_for_node("node-linux", "/srv/App"),
            "/srv/App"
        );
        assert_ne!(
            normalize_scope_key_for_node("node-linux", "/srv/App"),
            normalize_scope_key_for_node("node-linux", "/srv/app")
        );
        assert_eq!(
            normalize_scope_key_for_node("node-win", "D:\\Projects\\App"),
            "d:/projects/app"
        );

        let b_remote = Arc::clone(&broker);
        let w_remote = tokio::spawn(async move {
            b_remote
                .wait_for_approval_with_exec(
                    ApprovalCreateParams {
                        kind: ApprovalKind::SandboxAccess,
                        tool_name: "read".into(),
                        session_id: "sid-linux".into(),
                        agent_role: None,
                        is_subagent: false,
                        node_id: "node-linux".into(),
                        node_label: "Linux 工作节点".into(),
                        scope_key: "/srv/App".into(),
                        target_id: None,
                        target_label: None,
                        cwd: "/srv/workspace".into(),
                        shell_kind: "read".into(),
                        raw_command: "read /srv/App/config.toml".into(),
                        matched_rule: "跨目录读取授权".into(),
                        reason: "目标路径超出当前工作区沙箱".into(),
                        hits: Vec::new(),
                        target_path: Some("/srv/App/config.toml".into()),
                        grant_scope: Some("/srv/App".into()),
                        write_required: false,
                        exact_scope_only: false,
                    },
                    false,
                    30,
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(25)).await;
        let (pending_linux, _, _) = broker.list_snapshot();
        broker
            .decide(&pending_linux[0].id, ApprovalDecisionKind::AllowSession, None)
            .unwrap();
        let _ = w_remote.await.unwrap();

        assert!(broker
            .find_sandbox_grant_for_kind("node-linux", "/srv/App/config.toml", SandboxAccessKind::Read)
            .is_some());
        assert_eq!(
            broker.find_sandbox_grant_for_kind(
                "node-linux",
                "/srv/app/config.toml",
                SandboxAccessKind::Read
            ),
            None,
            "远端 Linux 节点大小写不同的目录不得交叉命中授权缓存"
        );

        // 2. 工作区内 builtin:rm_rf 的 30 分钟授权绝不放行 builtin:rm_rf_outside，且 *_outside 永不落表缓存
        let inside_hit = AskHit {
            rule: "递归强制删除 (rm -rf)".into(),
            grant_key: "builtin:rm_rf".into(),
            executable: "rm".into(),
            why: "递归删除".into(),
            segment: "rm -rf ./dist".into(),
        };
        let outside_hit = AskHit {
            rule: "越界递归强制删除 (rm -rf)".into(),
            grant_key: "builtin:rm_rf_outside".into(),
            executable: "rm".into(),
            why: "递归删除且涉及工作区外部/动态路径".into(),
            segment: "rm -rf /outside".into(),
        };

        let b_in = Arc::clone(&broker);
        let in_clone = inside_hit.clone();
        let w_in = tokio::spawn(async move {
            b_in.wait_for_approval(
                ApprovalCreateParams {
                    kind: ApprovalKind::Command,
                    tool_name: "bash".into(),
                    session_id: "sid-rm".into(),
                    agent_role: None,
                    is_subagent: false,
                    node_id: "local".into(),
                    node_label: "本机主控".into(),
                    scope_key: "D:/repo".into(),
                    target_id: None,
                    target_label: None,
                    cwd: "D:/repo".into(),
                    shell_kind: "git-bash".into(),
                    raw_command: "rm -rf ./dist".into(),
                    matched_rule: "递归强制删除 (rm -rf)".into(),
                    reason: "递归删除".into(),
                    hits: vec![in_clone],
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
        let (pending_in, _, _) = broker.list_snapshot();
        broker
            .decide(&pending_in[0].id, ApprovalDecisionKind::AllowSession, None)
            .unwrap();
        let _ = w_in.await.unwrap();

        assert!(broker.has_scoped_grant("local", "D:/repo", &[inside_hit]));
        assert!(!broker.has_scoped_grant("local", "D:/repo", std::slice::from_ref(&outside_hit)));

        let b_out = Arc::clone(&broker);
        let out_clone = outside_hit.clone();
        let w_out = tokio::spawn(async move {
            b_out
                .wait_for_approval(
                    ApprovalCreateParams {
                        kind: ApprovalKind::Command,
                        tool_name: "bash".into(),
                        session_id: "sid-rm".into(),
                        agent_role: None,
                        is_subagent: false,
                        node_id: "local".into(),
                        node_label: "本机主控".into(),
                        scope_key: "D:/repo".into(),
                        target_id: None,
                        target_label: None,
                        cwd: "D:/repo".into(),
                        shell_kind: "git-bash".into(),
                        raw_command: "rm -rf /outside".into(),
                        matched_rule: "越界递归强制删除 (rm -rf)".into(),
                        reason: "递归删除且涉及工作区外部/动态路径".into(),
                        hits: vec![out_clone],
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
        let (pending_out, _, _) = broker.list_snapshot();
        broker
            .decide(&pending_out[0].id, ApprovalDecisionKind::AllowSession, None)
            .unwrap();
        let _ = w_out.await.unwrap();
        assert!(
            !broker.has_scoped_grant("local", "D:/repo", &[outside_hit]),
            "越界递归删除 grant_key 绝不可写入或命中 30 分钟缓存"
        );
    }
}
