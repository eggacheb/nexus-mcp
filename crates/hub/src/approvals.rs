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
    AllowPermanent,
    Deny,
}

impl ApprovalDecisionKind {
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "allow_once" => Some(Self::AllowOnce),
            "allow_session" => Some(Self::AllowSession),
            "allow_permanent" => Some(Self::AllowPermanent),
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
    pub is_sensitive: bool,
    pub risk_level: String,
    pub sensitive_reason: Option<String>,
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
    #[serde(default)]
    pub is_sensitive: bool,
    #[serde(default = "default_risk_level")]
    pub risk_level: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sensitive_reason: Option<String>,
    #[serde(default)]
    pub can_persist: bool,
}

fn default_risk_level() -> String {
    "normal".to_string()
}

#[derive(Debug, Clone)]
pub struct DecideResult {
    pub record: ResolvedApprovalRecord,
    pub persist_local_dir: Option<String>,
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
    waiters: Vec<(u64, oneshot::Sender<(ApprovalDecisionKind, Option<String>)>)>,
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
    waiter_seq: AtomicU64,
    inner: Mutex<BrokerInner>,
}

struct PendingCleanupGuard {
    broker: Arc<ApprovalBroker>,
    seq: u64,
    waiter_id: u64,
    disarmed: bool,
}

impl Drop for PendingCleanupGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            self.broker.cancel_waiter_by_seq(self.seq, self.waiter_id, "cancelled");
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
fn sorted_grant_keys(hits: &[AskHit]) -> Vec<String> {
    let mut keys: Vec<String> = hits.iter().map(|h| h.grant_key.clone()).collect();
    keys.sort();
    keys.dedup();
    keys
}

fn compute_safe_lca_scope(a: &str, b: &str) -> Option<String> {
    let at = a.trim_end_matches('/');
    let bt = b.trim_end_matches('/');
    let a_segs: Vec<&str> = at.split('/').filter(|x| !x.is_empty()).collect();
    let b_segs: Vec<&str> = bt.split('/').filter(|x| !x.is_empty()).collect();
    let common: Vec<&str> = a_segs.iter().zip(b_segs.iter()).take_while(|(x, y)| x == y).map(|(x, _)| *x).collect();
    if common.is_empty() { return None; }
    let f = common[0].to_ascii_lowercase();
    if f.len() == 2 && f.as_bytes()[0].is_ascii_alphabetic() && f.as_bytes()[1] == b':' {
        if f == "c:" {
            if common.len() < 2 { return None; }
            let s1 = common[1].to_ascii_lowercase();
            if matches!(s1.as_str(), "windows" | "program files" | "program files (x86)") { return None; }
            if s1 == "users" {
                if common.len() < 5 || matches!(common[3].to_ascii_lowercase().as_str(), "desktop" | "documents" | "downloads" | "appdata") { return None; }
            } else if common.len() < 3 { return None; }
        } else if common.len() < 3 { return None; }
        return Some(common.join("/"));
    }
    if at.starts_with('/') && bt.starts_with('/') {
        let s0 = common[0].to_ascii_lowercase();
        if s0 == "home" || s0 == "users" {
            if common.len() < 4 || matches!(common[2].to_ascii_lowercase().as_str(), "desktop" | "documents" | "downloads" | "library" | ".config") { return None; }
        } else if matches!(s0.as_str(), "root" | "opt" | "workspace") {
            if common.len() < 3 { return None; }
        } else { return None; }
        return Some(format!("/{}", common.join("/")));
    }
    None
}

fn scope_prefix_covers(parent: &str, child: &str) -> bool {
    !parent.is_empty()
        && (child == parent
            || (child.starts_with(parent)
                && child.as_bytes().get(parent.len()) == Some(&b'/')))
}

fn sandbox_grants_cover(
    grants: &HashMap<(String, String), SandboxGrantEntry>,
    node_id: &str,
    abs_path: &str,
    kind: SandboxAccessKind,
    exact_only_match: bool,
    now: u64,
) -> Option<(String, bool)> {
    let norm_target = normalize_scope_key_for_node(node_id, abs_path);
    if norm_target.is_empty() || is_filesystem_root_scope(&norm_target) {
        return None;
    }
    let mut best: Option<(&SandboxGrantEntry, usize)> = None;
    for ((nid, norm_scope), entry) in grants {
        if entry.expires_at_ms <= now || nid != node_id || is_filesystem_root_scope(norm_scope) {
            continue;
        }
        match kind {
            SandboxAccessKind::Read => {}
            SandboxAccessKind::Write => if !entry.write_allowed { continue; },
            SandboxAccessKind::Exec => if !entry.exec_allowed { continue; },
        }
        let matched = if exact_only_match || entry.exact_only {
            norm_target == *norm_scope
        } else {
            scope_prefix_covers(norm_scope.as_str(), norm_target.as_str())
        };
        if matched && best.is_none_or(|(_, blen)| norm_scope.len() >= blen) {
            best = Some((entry, norm_scope.len()));
        }
    }
    best.map(|(e, _)| (e.raw_scope.clone(), e.exact_only))
}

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
            waiter_seq: AtomicU64::new(0),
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

    /// 仅匹配精确路径授权（用于敏感文件/敏感目录，避免父目录宽授权误放行）。
    pub fn find_exact_sandbox_grant_for_kind(
        &self,
        node_id: &str,
        abs_path: &str,
        kind: SandboxAccessKind,
    ) -> Option<String> {
        let now = now_ms();
        let norm_target = normalize_scope_key_for_node(node_id, abs_path);
        if norm_target.is_empty() || is_filesystem_root_scope(&norm_target) {
            return None;
        }
        let Ok(mut guard) = self.inner.lock() else { return None; };
        guard.sandbox_grants.retain(|_, e| e.expires_at_ms > now);
        let key = (node_id.to_string(), norm_target);
        let entry = guard.sandbox_grants.get_mut(&key)?;
        let allowed = match kind {
            SandboxAccessKind::Read => true,
            SandboxAccessKind::Write => entry.write_allowed,
            SandboxAccessKind::Exec => entry.exec_allowed,
        };
        if !allowed { return None; }
        entry.expires_at_ms = now.saturating_add(SESSION_GRANT_TTL_MS);
        Some(entry.raw_scope.clone())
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
        let waiter_id = self.waiter_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let norm_scope = normalize_scope_key_for_node(&params.node_id, &params.scope_key);
        let req_keys = sorted_grant_keys(&params.hits);
        let seq = {
            let Ok(mut guard) = self.inner.lock() else {
                return ApprovalOutcome::Denied { note: Some("审批队列状态异常，请稍后重试".to_string()) };
            };
            let dedup_match: Option<(u64, Option<String>)> = guard.pending.iter().find_map(|(&existing_seq, existing)| {
                if existing.view.kind != params.kind || existing.view.node_id != params.node_id { return None; }
                match params.kind {
                    ApprovalKind::SandboxAccess => {
                        if existing.view.is_sensitive != params.is_sensitive { return None; }
                        if !existing.view.exact_scope_only && !existing.view.is_sensitive && !params.exact_scope_only && !params.is_sensitive {
                            if existing.view.session_id != params.session_id || (params.write_required && !existing.view.write_required) || (exec_required && !existing.view.exec_required) {
                                return None;
                            }
                            if scope_prefix_covers(&existing.scope_key, &norm_scope) { return Some((existing_seq, None)); }
                            if scope_prefix_covers(&norm_scope, &existing.scope_key) { return Some((existing_seq, Some(norm_scope.clone()))); }
                            compute_safe_lca_scope(&existing.scope_key, &norm_scope).map(|lca| (existing_seq, Some(lca)))
                        } else {
                            (existing.scope_key == norm_scope && existing.view.write_required == params.write_required && existing.view.exec_required == exec_required).then_some((existing_seq, None))
                        }
                    }
                    ApprovalKind::Command => {
                        (existing.view.session_id == params.session_id && existing.scope_key == norm_scope && sorted_grant_keys(&existing.view.hits) == req_keys).then_some((existing_seq, None))
                    }
                }
            });
            if let Some((existing_seq, upgrade_scope)) = dedup_match {
                if let Some(entry) = guard.pending.get_mut(&existing_seq) {
                    if let Some(new_scope) = upgrade_scope {
                        let seg_count = new_scope.split('/').filter(|x| !x.is_empty()).count();
                        let display = entry.view.grant_scope.as_deref().or(entry.view.target_path.as_deref()).map(|orig| {
                            let no = orig.replace(char::from(92), "/");
                            let is_u = no.starts_with('/');
                            let parts: Vec<&str> = no.trim_end_matches('/').split('/').filter(|x| !x.is_empty()).collect();
                            if parts.len() >= seg_count {
                                let j = parts[..seg_count].join("/");
                                if is_u { format!("/{j}") } else { j }
                            } else { new_scope.clone() }
                        }).unwrap_or_else(|| new_scope.clone());
                        entry.scope_key = new_scope;
                        entry.view.grant_scope = Some(display.clone());
                        entry.view.target_path = Some(display);
                    }
                    entry.waiters.push((waiter_id, tx));
                    existing_seq
                } else { return ApprovalOutcome::Cancelled; }
            } else {
                if guard.pending.len() >= MAX_PENDING_APPROVALS {
                    return ApprovalOutcome::Denied { note: Some(format!("待审批高危命令队列已满（上限 {MAX_PENDING_APPROVALS} 条），已拒绝本次请求；请先在客户端处理待审队列后重试。")) };
                }
                let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
                let id = format!("appr-{seq}");
                let can_persist = params.kind == ApprovalKind::SandboxAccess && params.node_id == "local" && !params.is_sensitive && !params.exact_scope_only;
                let risk_level = if params.risk_level.trim().is_empty() { if params.is_sensitive { "critical" } else { "normal" }.to_string() } else { params.risk_level };
                let view = PendingApprovalView {
                    id: id.clone(), seq, kind: params.kind, created_at_ms: now, expires_at_ms, remaining_ms: clamped_sec.saturating_mul(1_000),
                    tool_name: params.tool_name, session_id: params.session_id, sid: sid_short, agent_role: params.agent_role, is_subagent: params.is_subagent,
                    node_id: params.node_id, node_label: params.node_label, target_id: params.target_id, target_label: params.target_label,
                    cwd: params.cwd.replace('\\', "/"), shell_kind: params.shell_kind,
                    command: redact_command(&params.raw_command), command_summary: redact_command_summary(&params.raw_command),
                    matched_rule: params.matched_rule, reason: params.reason, hits: params.hits,
                    target_path: params.target_path.map(|x| x.replace('\\', "/")), grant_scope: params.grant_scope.map(|x| x.replace('\\', "/")),
                    write_required: params.write_required, exec_required, exact_scope_only: params.exact_scope_only,
                    is_sensitive: params.is_sensitive, risk_level, sensitive_reason: params.sensitive_reason, can_persist,
                };
                guard.seq_by_id.insert(id, seq);
                guard.pending.insert(seq, PendingEntry { view, scope_key: norm_scope, waiters: vec![(waiter_id, tx)] });
                seq
            }
        };
        let mut cleanup = PendingCleanupGuard { broker: Arc::clone(self), seq, waiter_id, disarmed: false };
        match tokio::time::timeout(Duration::from_secs(clamped_sec), rx).await {
            Ok(Ok((decision, note))) => {
                cleanup.disarmed = true;
                match decision {
                    ApprovalDecisionKind::AllowOnce | ApprovalDecisionKind::AllowSession | ApprovalDecisionKind::AllowPermanent => ApprovalOutcome::Allowed(decision),
                    ApprovalDecisionKind::Deny => ApprovalOutcome::Denied { note },
                }
            }
            Ok(Err(_)) => { cleanup.disarmed = true; ApprovalOutcome::Cancelled }
            Err(_) => { cleanup.disarmed = true; self.cancel_waiter_by_seq(seq, waiter_id, "timeout"); ApprovalOutcome::TimedOut }
        }
    }
    /// 服务端鉴权兜底：仅本机非敏感普通目录审批允许 "allow_permanent" 写入 config.allowed_paths。
    pub fn can_persist_approval(&self, id: &str) -> Option<bool> {
        let guard = self.inner.lock().ok()?;
        let seq = *guard.seq_by_id.get(id.trim())?;
        let entry = guard.pending.get(&seq)?;
        Some(
            entry.view.kind == ApprovalKind::SandboxAccess
                && entry.view.node_id == "local"
                && !entry.view.is_sensitive
                && !entry.view.exact_scope_only,
        )
    }
    pub fn decide(&self, id: &str, decision: ApprovalDecisionKind, note: Option<String>) -> Result<ResolvedApprovalRecord, String> {
        self.decide_ext(id, decision, note).map(|r| r.record)
    }

    pub fn decide_ext(&self, id: &str, decision: ApprovalDecisionKind, note: Option<String>) -> Result<DecideResult, String> {
        let trimmed_id = id.trim();
        let now = now_ms();
        let mut guard = self.inner.lock().map_err(|_| "授权锁异常".to_string())?;
        let Some(seq) = guard.seq_by_id.remove(trimmed_id) else {
            return Err(format!("授权请求 {trimmed_id} 不存在、已超时或已被处理"));
        };
        let Some(entry) = guard.pending.remove(&seq) else {
            return Err(format!("授权请求 {trimmed_id} 已结束"));
        };
        let clean_note = note.map(|x| x.trim().chars().take(200).collect::<String>()).filter(|x| !x.is_empty());
        let mut delivered = 0usize;
        for (_, tx) in entry.waiters {
            if !tx.is_closed() && tx.send((decision, clean_note.clone())).is_ok() { delivered += 1; }
        }
        if delivered == 0 {
            return Err(format!("授权请求 {trimmed_id} 已超时或已取消，无法生效"));
        }
        let mut persist_local_dir: Option<String> = None;
        if matches!(decision, ApprovalDecisionKind::AllowSession | ApprovalDecisionKind::AllowPermanent) {
            let exp = now.saturating_add(SESSION_GRANT_TTL_MS);
            match entry.view.kind {
                ApprovalKind::Command => {
                    for h in &entry.view.hits {
                        if !is_non_cacheable_command_grant(&h.grant_key) {
                            guard.scoped_grants.insert((entry.view.node_id.clone(), entry.scope_key.clone(), h.grant_key.clone()), exp);
                        }
                    }
                }
                ApprovalKind::SandboxAccess => {
                    if let Some(ref raw_scope) = entry.view.grant_scope {
                        let norm_scope = normalize_scope_key_for_node(&entry.view.node_id, raw_scope);
                        if !norm_scope.is_empty() && !is_filesystem_root_scope(&norm_scope) {
                            let key = (entry.view.node_id.clone(), norm_scope);
                            let full_dir_grant = !entry.view.is_sensitive && !entry.view.exact_scope_only;
                            let (prev_write, prev_exec) = guard.sandbox_grants.get(&key).filter(|g| g.expires_at_ms > now).map(|g| (g.write_allowed, g.exec_allowed)).unwrap_or((false, false));
                            let (write_allowed, exec_allowed, exact_only) = if full_dir_grant { (true, true, false) } else { (prev_write || entry.view.write_required, prev_exec || entry.view.exec_required, true) };
                            guard.sandbox_grants.insert(key, SandboxGrantEntry { raw_scope: raw_scope.clone(), expires_at_ms: exp, write_allowed, exec_allowed, exact_only });
                            if decision == ApprovalDecisionKind::AllowPermanent && entry.view.node_id == "local" && full_dir_grant {
                                persist_local_dir = Some(raw_scope.clone());
                            }
                        }
                    }
                }
            }
            let cascade_seqs: Vec<u64> = guard.pending.iter().filter_map(|(&cseq, centry)| match centry.view.kind {
                ApprovalKind::SandboxAccess => {
                    let kind = if centry.view.exec_required { SandboxAccessKind::Exec } else if centry.view.write_required { SandboxAccessKind::Write } else { SandboxAccessKind::Read };
                    let check_path = centry.view.target_path.as_deref().unwrap_or(&centry.scope_key);
                    sandbox_grants_cover(&guard.sandbox_grants, &centry.view.node_id, check_path, kind, centry.view.is_sensitive, now).is_some().then_some(cseq)
                }
                ApprovalKind::Command => (!centry.view.hits.is_empty() && !centry.view.hits.iter().any(|h| is_non_cacheable_command_grant(&h.grant_key)) && centry.view.hits.iter().all(|h| guard.scoped_grants.get(&(centry.view.node_id.clone(), centry.scope_key.clone(), h.grant_key.clone())).is_some_and(|&e| e > now))).then_some(cseq),
            }).collect();
            for cseq in cascade_seqs {
                if let Some(centry) = guard.pending.remove(&cseq) {
                    guard.seq_by_id.remove(&centry.view.id);
                    for (_, ctx) in centry.waiters { let _ = ctx.send((decision, None)); }
                    if guard.recent.len() >= MAX_RECENT_DECISIONS { guard.recent.pop_front(); }
                    guard.recent.push_back(ResolvedApprovalRecord { id: centry.view.id, seq: centry.view.seq, decided_at_ms: now, outcome: "allow_cascade".to_string(), tool_name: centry.view.tool_name, sid: centry.view.sid, node_id: centry.view.node_id, cwd: centry.view.cwd, command_summary: centry.view.command_summary, matched_rule: centry.view.matched_rule, note: None });
                }
            }
        }
        let outcome_str = match decision {
            ApprovalDecisionKind::AllowOnce => "allow_once",
            ApprovalDecisionKind::AllowSession => "allow_session",
            ApprovalDecisionKind::AllowPermanent => "allow_permanent",
            ApprovalDecisionKind::Deny => "deny",
        };
        let record = ResolvedApprovalRecord { id: entry.view.id.clone(), seq: entry.view.seq, decided_at_ms: now, outcome: outcome_str.to_string(), tool_name: entry.view.tool_name.clone(), sid: entry.view.sid.clone(), node_id: entry.view.node_id.clone(), cwd: entry.view.cwd.clone(), command_summary: entry.view.command_summary.clone(), matched_rule: entry.view.matched_rule.clone(), note: clean_note };
        if guard.recent.len() >= MAX_RECENT_DECISIONS { guard.recent.pop_front(); }
        guard.recent.push_back(record.clone());
        Ok(DecideResult { record, persist_local_dir })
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

    fn cancel_waiter_by_seq(&self, seq: u64, waiter_id: u64, outcome: &str) {
        let now = now_ms();
        let Ok(mut guard) = self.inner.lock() else { return; };
        let remove_entry = if let Some(entry) = guard.pending.get_mut(&seq) {
            entry.waiters.retain(|(wid, _)| *wid != waiter_id);
            entry.waiters.is_empty()
        } else { false };
        if remove_entry && let Some(entry) = guard.pending.remove(&seq) {
            guard.seq_by_id.remove(&entry.view.id);
            if guard.recent.len() >= MAX_RECENT_DECISIONS { guard.recent.pop_front(); }
            guard.recent.push_back(ResolvedApprovalRecord { id: entry.view.id, seq: entry.view.seq, decided_at_ms: now, outcome: outcome.to_string(), tool_name: entry.view.tool_name, sid: entry.view.sid, node_id: entry.view.node_id, cwd: entry.view.cwd, command_summary: entry.view.command_summary, matched_rule: entry.view.matched_rule, note: None });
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

                    is_sensitive: false,

                    risk_level: "normal".into(),

                    sensitive_reason: None,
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

            is_sensitive: false,

            risk_level: "normal".into(),

            sensitive_reason: None,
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

                    is_sensitive: false,

                    risk_level: "normal".into(),

                    sensitive_reason: None,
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
            Some(("D:/projects/docs".into(), false))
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

                    is_sensitive: false,

                    risk_level: "normal".into(),

                    sensitive_reason: None,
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

                    is_sensitive: false,

                    risk_level: "normal".into(),

                    sensitive_reason: None,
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

                        is_sensitive: false,

                        risk_level: "normal".into(),

                        sensitive_reason: None,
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
            Some(("D:/projects/app".into(), false)),
            "非敏感目录授权一次性授予 Read|Write|Exec 全权限位"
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

                        is_sensitive: false,

                        risk_level: "normal".into(),

                        sensitive_reason: None,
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
            Some(("D:/projects/tools".into(), false)),
            "非敏感目录授权一次性授予 Read|Write|Exec 全权限位"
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

                            is_sensitive: false,

                            risk_level: "normal".into(),

                            sensitive_reason: None,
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
                        is_sensitive: false,
                        risk_level: "normal".into(),
                        sensitive_reason: None,
                        can_persist: false,
                    },
                    scope_key: normalize_scope_key_for_node("local", "D:/repo"),
                    waiters: vec![(1, tx_cmd)],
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
                        is_sensitive: false,
                        risk_level: "normal".into(),
                        sensitive_reason: None,
                        can_persist: false,
                    },
                    scope_key: normalize_scope_key_for_node("local", "D:/outside"),
                    waiters: vec![(2, tx_sb)],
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

                        is_sensitive: false,

                        risk_level: "normal".into(),

                        sensitive_reason: None,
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

                    is_sensitive: false,

                    risk_level: "normal".into(),

                    sensitive_reason: None,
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

                        is_sensitive: false,

                        risk_level: "normal".into(),

                        sensitive_reason: None,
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

    #[tokio::test]
    async fn approval_broker_does_not_merge_write_into_pending_read_waiters() {
        let broker = ApprovalBroker::new();
        let make_sb = |tool: &str, sid: &str, write: bool| ApprovalCreateParams {
            kind: ApprovalKind::SandboxAccess,
            tool_name: tool.into(),
            session_id: sid.into(),
            agent_role: None,
            is_subagent: false,
            node_id: "local".into(),
            node_label: "本机主控".into(),
            scope_key: "D:/projects/app".into(),
            target_id: None,
            target_label: None,
            cwd: "D:/workspace".into(),
            shell_kind: tool.into(),
            raw_command: format!("{tool} D:/projects/app/a.txt"),
            matched_rule: "跨目录授权".into(),
            reason: "test".into(),
            hits: Vec::new(),
            target_path: Some("D:/projects/app/a.txt".into()),
            grant_scope: Some("D:/projects/app".into()),
            write_required: write,
            exact_scope_only: false,
            is_sensitive: false,
            risk_level: "normal".into(),
            sensitive_reason: None,
        };
        let b1 = Arc::clone(&broker);
        let w_read = tokio::spawn(async move { b1.wait_for_approval_with_exec(make_sb("read", "sid-1", false), false, 30).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let b2 = Arc::clone(&broker);
        let w_write = tokio::spawn(async move { b2.wait_for_approval_with_exec(make_sb("write", "sid-1", true), false, 30).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let (pending, _, _) = broker.list_snapshot();
        assert_eq!(pending.len(), 2, "Write 请求绝不能合并进挂起的 Read 审批 waiters");
        let read_item = pending.iter().find(|p| !p.write_required).unwrap();
        broker.decide(&read_item.id, ApprovalDecisionKind::AllowOnce, None).unwrap();
        assert!(matches!(w_read.await.unwrap(), ApprovalOutcome::Allowed(ApprovalDecisionKind::AllowOnce)));
        let (pending_after, _, _) = broker.list_snapshot();
        assert_eq!(pending_after.len(), 1, "AllowOnce 放行 Read 后 Write 仍须独立等待审批");
        broker.decide(&pending_after[0].id, ApprovalDecisionKind::Deny, None).unwrap();
        assert!(matches!(w_write.await.unwrap(), ApprovalOutcome::Denied { .. }));
    }

    #[tokio::test]
    async fn approval_broker_coalesces_sibling_subdirs_to_lca_but_never_container() {
        let broker = ApprovalBroker::new();
        let make_sb = |scope: &str| ApprovalCreateParams {
            kind: ApprovalKind::SandboxAccess, tool_name: "read".into(), session_id: "sid-lca".into(),
            agent_role: None, is_subagent: false, node_id: "remote-1".into(), node_label: "remote".into(),
            target_id: None, target_label: None, cwd: scope.into(), shell_kind: "read".into(),
            raw_command: format!("read {scope}/file.txt"), matched_rule: "跨目录读取授权".into(), reason: "测试 LCA".into(),
            scope_key: scope.into(), hits: Vec::new(), target_path: Some(format!("{scope}/file.txt")),
            grant_scope: Some(scope.into()), write_required: false, exact_scope_only: false, is_sensitive: false,
            risk_level: "normal".into(), sensitive_reason: None,
        };
        let b1 = Arc::clone(&broker);
        let w1 = tokio::spawn(async move { b1.wait_for_approval_with_exec(make_sb("D:/Github/electron/src/v8"), false, 30).await });
        tokio::time::sleep(Duration::from_millis(15)).await;
        let b2 = Arc::clone(&broker);
        let w2 = tokio::spawn(async move { b2.wait_for_approval_with_exec(make_sb("D:/Github/electron/patches"), false, 30).await });
        tokio::time::sleep(Duration::from_millis(15)).await;
        let (pending, _, _) = broker.list_snapshot();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].grant_scope.as_deref(), Some("D:/Github/electron"));
        let b3 = Arc::clone(&broker);
        let w3 = tokio::spawn(async move { b3.wait_for_approval_with_exec(make_sb("D:/Github/other-repo/src"), false, 30).await });
        tokio::time::sleep(Duration::from_millis(15)).await;
        let (pending2, _, _) = broker.list_snapshot();
        assert_eq!(pending2.len(), 2, "D:/Github 仅 2 段，绝不允许将两个独立仓库合并");
        for item in &pending2 { broker.decide(&item.id, ApprovalDecisionKind::Deny, None).unwrap(); }
        let _ = (w1.await, w2.await, w3.await);
    }
}