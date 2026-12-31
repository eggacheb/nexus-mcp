import { apiGet, apiPost } from "./httpClient";

export interface CommandPolicyConfig {
  allow: string[];
  ask: string[];
  deny: string[];
  onUnmatched: "deny" | "allow";
  builtinAskEnabled: boolean;
  approvalTimeoutSec: number;
}

export type ApprovalKind = "command" | "sandbox_access";

export type ApprovalDecisionKind = "allow_once" | "allow_session" | "allow_permanent" | "deny";
export type ApprovalDecision = ApprovalDecisionKind;

export interface AskHitItem {
  rule: string;
  grantKey?: string;
  grant_key?: string;
  executable: string;
  why: string;
  segment: string;
}

export interface PendingApprovalItem {
  id: string;
  seq: number;
  kind?: ApprovalKind;
  createdAtMs: number;
  expiresAtMs: number;
  remainingMs: number;
  toolName: string;
  sessionId: string;
  sid: string;
  agentRole?: string;
  isSubagent: boolean;
  nodeId: string;
  nodeLabel: string;
  targetId?: string;
  targetLabel?: string;
  cwd: string;
  shellKind: string;
  command: string;
  commandSummary: string;
  matchedRule: string;
  reason: string;
  hits: AskHitItem[];
  targetPath?: string;
  grantScope?: string;
  writeRequired?: boolean;
  execRequired?: boolean;
  exactScopeOnly?: boolean;
  isSensitive?: boolean;
  riskLevel?: string;
  sensitiveReason?: string;
  canPersist?: boolean;
}

export interface ResolvedApprovalItem {
  id: string;
  seq: number;
  decidedAtMs: number;
  outcome: string;
  toolName: string;
  sid: string;
  nodeId: string;
  cwd: string;
  commandSummary: string;
  matchedRule: string;
  note?: string;
}

export interface ApprovalsSnapshot {
  ok?: boolean;
  pending: PendingApprovalItem[];
  recent: ResolvedApprovalItem[];
  activeGrants: number;
}

export function parseCommandPolicyJson(
  raw?: string | Partial<CommandPolicyConfig> | null
): CommandPolicyConfig {
  const fallback: CommandPolicyConfig = {
    allow: [],
    ask: [],
    deny: [],
    onUnmatched: "deny",
    builtinAskEnabled: true,
    approvalTimeoutSec: 120,
  };
  if (!raw) return fallback;
  try {
    const parsed: Partial<CommandPolicyConfig> =
      typeof raw === "string"
        ? raw.trim()
          ? (JSON.parse(raw) as Partial<CommandPolicyConfig>)
          : fallback
        : raw;
    const toList = (arr: unknown) =>
      Array.isArray(arr) ? arr.map((s) => String(s).trim()).filter(Boolean) : [];
    return {
      allow: toList(parsed.allow),
      ask: toList(parsed.ask),
      deny: toList(parsed.deny),
      onUnmatched: parsed.onUnmatched === "allow" ? "allow" : "deny",
      builtinAskEnabled:
        typeof parsed.builtinAskEnabled === "boolean" ? parsed.builtinAskEnabled : true,
      approvalTimeoutSec:
        typeof parsed.approvalTimeoutSec === "number" && Number.isFinite(parsed.approvalTimeoutSec)
          ? Math.min(600, Math.max(15, Math.round(parsed.approvalTimeoutSec)))
          : 120,
    };
  } catch {
    return fallback;
  }
}

export function serializeCommandPolicyJson(cfg: CommandPolicyConfig): string {
  return JSON.stringify({
    allow: cfg.allow,
    ask: cfg.ask,
    deny: cfg.deny,
    onUnmatched: cfg.onUnmatched,
    builtinAskEnabled: cfg.builtinAskEnabled,
    approvalTimeoutSec: Math.min(600, Math.max(15, Math.round(cfg.approvalTimeoutSec))),
  });
}

export const fetchApprovals = () => apiGet<ApprovalsSnapshot>("/api/approvals");

export const decideApproval = (id: string, decision: ApprovalDecisionKind, note?: string) =>
  apiPost<ApprovalsSnapshot>(`/api/approvals/${encodeURIComponent(id)}/decide`, {
    decision,
    ...(note && note.trim() ? { note: note.trim() } : {}),
  });

export const clearApprovalGrants = () =>
  apiPost<ApprovalsSnapshot>("/api/approvals/clear-grants", {});
