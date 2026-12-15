export interface TargetItem {
  id: string;
  nodeId: string;
  path: string;
  label?: string;
}

export interface AllowedPathItem {
  path: string;
  readonly: boolean;
  label?: string;
}

export interface TargetsResponse {
  targets: TargetItem[];
  allowedPaths: AllowedPathItem[];
  defaultRoot: string;
  requireTargetBinding: boolean;
}

export type WebSessionProvider = "gemini" | "chatgpt" | "claude" | "custom";

export interface SessionItem {
  sessionId: string;
  active: boolean;
  resumable?: boolean;
  toolCallCount?: number;
  createdAt?: number;
  lastSeen?: number;
  lastSeenAt?: string;
  targetId?: string | null;
  clientName?: string;
  title?: string;
  webProvider?: WebSessionProvider;
  webChatId?: string;
  webUrl?: string;
  webTitle?: string;
  agentRole?: string;
  isSubagent?: boolean;
  parentSessionId?: string;
}

export type BackgroundJobOrigin = "job_start" | "promoted_bash" | "output_archive";

export interface BackgroundJobItem {
  jobId: string;
  nodeId: string;
  nodeLabel?: string;
  pid?: number | null;
  origin: BackgroundJobOrigin;
  status: "running" | "exited";
  exitCode?: number | null;
  terminatedReason?: string | null;
  startedAtMs?: number;
  elapsedMs: number;
  totalBytes: number;
  commandSummary: string;
  command?: string;
  fromHistory?: boolean;
  cwd?: string | null;
  scope?: string | null;
  targetId?: string | null;
  targetLabel?: string | null;
  sessionId?: string | null;
}

export interface JobsListResponse {
  runningCount: number;
  jobs: BackgroundJobItem[];
}

export interface JobOutputResponse {
  jobId: string;
  nodeId: string;
  pid?: number | null;
  origin?: BackgroundJobOrigin;
  commandSummary?: string;
  command?: string;
  fromHistory?: boolean;
  cwd?: string | null;
  scope?: string | null;
  sessionId?: string | null;
  status: "running" | "exited";
  exitCode?: number | null;
  terminatedReason?: string | null;
  startedAtMs?: number;
  elapsedMs: number;
  output: string;
  nextOffset: number;
  totalBytes: number;
  omittedBytes?: number;
  spillCapped?: boolean;
}

export interface JobKillResponse {
  ok: boolean;
  jobId: string;
  nodeId: string;
  killed: boolean;
  status: "running" | "exited";
  exitCode?: number | null;
  terminatedReason?: string | null;
}

export type ToolCallStatus = "running" | "ok" | "error";

export interface ToolCallRecord {
  id: string;
  sessionId: string;
  sid: string;
  tool: string;
  source: "builtin" | "upstream";
  upstreamId?: string;
  targetId?: string;
  status: ToolCallStatus;
  startedAt: number;
  endedAt?: number;
  durationMs?: number;
  args: string;
  argsTruncated?: boolean;
  resultPreview?: string;
  resultTruncated?: boolean;
  isError?: boolean;
}

export type OAuthClientUsageState = "in_use" | "idle" | "never_used" | "failed" | "expired";

export interface OAuthClientItem {
  clientId: string;
  clientName?: string;
  redirectUris?: string[];
  createdAt?: number | string;
  authorizedAt?: number | string;
  lastUsedAt?: number | string;
  hasActiveToken?: boolean;
  activeAccessTokens?: number;
  activeRefreshTokens?: number;
  hasPendingCode?: boolean;
  lastError?: string;
  lastErrorAt?: number | string;
  usageState?: OAuthClientUsageState;
  stateDetail?: string;
  activeTokens?: number;
  tokenCount?: number;
}

export interface StatusPayload {
  service: {
    state: "running" | "stopped";
    label: string;
    port: number;
    url: string;
    sessions: number;
  };
  executor: {
    state?: string;
    ok?: boolean;
    label?: string;
    detail?: string;
    ms?: number;
  };
  tunnel: {
    mode?: string;
    state?: string;
    label?: string;
    detail?: string;
    url?: string;
    publicUrl?: string;
  };
  root: string;
  panelPort: number;
  version: string;
  buildId: string;
  startedAt: string;
  pid: number;
  lastHotswap: {
    status?: string;
    mode?: string;
    at?: string;
    detail?: string;
    summary?: string;
  } | null;
  security: {
    ingressMode: string;
    ingressBlockedCount: number;
    locked: boolean;
    openUntil: number | string | null;
    authorizedClients: number;
  };
  publicUrl: string;
  targetCount: number;
  nodeCount?: number;
  onlineNodeCount?: number;
  pendingKnockCount?: number;
  pendingApprovalsCount?: number;
  pendingApprovalLatestSeq?: number;
  pendingApprovalSummary?: string;
  pendingApprovalRule?: string;
}

export interface NodeGrantItem {
  path: string;
  readonly: boolean;
  label?: string;
}

export interface NodeItem {
  id: string;
  label: string;
  online: boolean;
  hostname?: string;
  os?: string;
  arch?: string;
  version?: string;
  shell?: string;
  remoteIp?: string;
  connectedAt?: number;
  lastSeenAt?: number;
  rttMs?: number;
  restricted?: boolean;
  grants?: NodeGrantItem[];
  activeJobs?: number;
}

export interface KnockItem {
  id: string;
  hostname: string;
  os: string;
  arch: string;
  remoteIp: string;
  requestedLabel?: string;
  createdAt: number;
  expiresAt: number;
}

export interface NodesSnapshot {
  nodes: NodeItem[];
  knocks: KnockItem[];
  hubUrl: string;
  lanUrls: string[];
}

export interface PairCodePayload {
  code: string;
  hubUrl: string;
  expiresAt: number;
  installWin?: string;
  installUnix?: string;
  downloadUrl?: string;
  commandWin: string;
  commandUnix: string;
}

export interface RemoteBrowseEntry {
  name: string;
  path: string;
  readonly?: boolean;
  is_dir?: boolean;
}

export interface RemoteBrowseResponse {
  current: string;
  parent: string | null;
  restricted?: boolean;
  readonly?: boolean;
  entries: RemoteBrowseEntry[];
}

export interface CredentialsPayload {
  url: string;
  publicUrl: string;
  token: string;
  tunnelMode: string;
  ephemeral: boolean;
  oauth: { url: string; available: boolean };
}

export interface CommandPolicyConfig {
  allow: string[];
  ask: string[];
  deny: string[];
  onUnmatched: "deny" | "allow";
  builtinAskEnabled: boolean;
  approvalTimeoutSec: number;
}

export interface SettingsPayload {
  shell: string;
  supportedShells: string[];
  maxOutputBytes: number;
  defaultTimeoutMs: number;
  logLevel: string;
  ingressMode: string;
  tunnelUrl: string;
  commandPolicy: string;
  historyRetentionDays?: number;
}

export interface UpstreamItem {
  id: string;
  url: string;
  enabled: boolean;
  transport?: string;
  prefix?: string;
  state?: string;
  toolCount?: number;
  error?: string;
}

export interface UpstreamsSnapshot {
  upstreams?: UpstreamItem[];
  servers?: UpstreamItem[];
  mediaLimits?: {
    maxImageMb: number;
    maxTotalMb: number;
    maxTextKb?: number;
  };
}

export type ApprovalDecisionKind = "allow_once" | "allow_session" | "deny";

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

export type HistoryClearCategory = "logs" | "tool_calls" | "jobs" | "sessions" | "all";

export interface HistoryStatsData {
  dbBytes: number;
  walBytes: number;
  totalBytes: number;
  freeBytes: number;
  uncompressedPayloadBytes: number;
  compressedBlobBytes: number;
  savedBytes: number;
  sessionsCount: number;
  toolCallsCount: number;
  jobsCount: number;
  logsCount: number;
  retentionDays: number;
  oldestTsMs?: number;
}

export interface PruneReportData {
  deletedSessions: number;
  deletedToolCalls: number;
  deletedJobs: number;
  deletedLogs: number;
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
    return {
      allow: Array.isArray(parsed.allow)
        ? parsed.allow.map((s) => String(s).trim()).filter(Boolean)
        : [],
      ask: Array.isArray(parsed.ask)
        ? parsed.ask.map((s) => String(s).trim()).filter(Boolean)
        : [],
      deny: Array.isArray(parsed.deny)
        ? parsed.deny.map((s) => String(s).trim()).filter(Boolean)
        : [],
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

async function parseResp<T>(res: Response): Promise<T> {
  const text = await res.text();
  let data: unknown = {};
  if (text) {
    try {
      data = JSON.parse(text);
    } catch {
      data = { error: text };
    }
  }
  if (!res.ok) {
    const errMsg =
      typeof data === "object" &&
      data !== null &&
      "error" in data &&
      typeof (data as { error?: unknown }).error === "string"
        ? (data as { error: string }).error
        : `请求失败 (HTTP ${res.status})`;
    throw new Error(errMsg);
  }
  return data as T;
}

export async function apiGet<T>(url: string): Promise<T> {
  const res = await fetch(url, { cache: "no-store" });
  return parseResp<T>(res);
}

export async function apiPost<T>(url: string, body: unknown = {}): Promise<T> {
  const res = await fetch(url, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  return parseResp<T>(res);
}

export async function apiDelete<T>(url: string): Promise<T> {
  const res = await fetch(url, { method: "DELETE" });
  return parseResp<T>(res);
}

export const fetchApprovals = () => apiGet<ApprovalsSnapshot>("/api/approvals");

export const decideApproval = (
  id: string,
  decision: ApprovalDecisionKind,
  note?: string
) =>
  apiPost<ApprovalsSnapshot>(`/api/approvals/${encodeURIComponent(id)}/decide`, {
    decision,
    ...(note && note.trim() ? { note: note.trim() } : {}),
  });

export const clearApprovalGrants = () =>
  apiPost<ApprovalsSnapshot>("/api/approvals/clear-grants", {});

export const fetchHistoryStats = () =>
  apiGet<{ stats: HistoryStatsData }>("/api/history/stats");

export const pruneHistory = (retentionDays?: number) =>
  apiPost<{ ok: boolean; pruned: PruneReportData; stats: HistoryStatsData }>(
    "/api/history/prune",
    retentionDays !== undefined ? { retentionDays } : {}
  );

export const clearHistoryCategory = (category: HistoryClearCategory) =>
  apiPost<{ ok: boolean; cleared: PruneReportData; stats: HistoryStatsData }>(
    "/api/history/clear",
    { category }
  );

export function parseTimestampMs(input?: string | number | null): number | null {
  if (typeof input === "number" && Number.isFinite(input) && input > 0) {
    return input;
  }
  if (typeof input === "string" && input.trim()) {
    const asNum = Number(input);
    if (Number.isFinite(asNum) && asNum > 0) return asNum;
    const parsed = Date.parse(input);
    if (!Number.isNaN(parsed)) return parsed;
  }
  return null;
}

export function sessionLastSeenMs(s: Pick<SessionItem, "lastSeen" | "lastSeenAt">): number {
  return parseTimestampMs(s.lastSeen) ?? parseTimestampMs(s.lastSeenAt) ?? 0;
}

export function sessionCreatedAtMs(
  s: Pick<SessionItem, "createdAt" | "lastSeen" | "lastSeenAt">
): number {
  return parseTimestampMs(s.createdAt) ?? sessionLastSeenMs(s);
}

export function formatLiveElapsed(ms: number, compact = false): string {
  const safeMs = Math.max(0, Math.floor(ms));
  if (!compact && safeMs < 1000) return `${safeMs}ms`;
  const totalSec = Math.floor(safeMs / 1000);
  const hr = Math.floor(totalSec / 3600);
  const min = Math.floor((totalSec % 3600) / 60);
  const sec = totalSec % 60;
  const pad = (n: number) => String(n).padStart(2, "0");
  if (hr > 0) return `${hr}:${pad(min)}:${pad(sec)}`;
  return `${pad(min)}:${pad(sec)}`;
}

export function formatByteSize(bytes: number): string {
  const b = Math.max(0, Math.floor(bytes));
  if (b < 1024) return `${b} B`;
  const kib = b / 1024;
  if (kib < 1024) return kib < 10 ? `${kib.toFixed(1)} KiB` : `${Math.round(kib)} KiB`;
  const mib = kib / 1024;
  return mib < 10 ? `${mib.toFixed(2)} MiB` : `${mib.toFixed(1)} MiB`;
}

export function formatRelativeTime(input?: string | number | null): string {
  const ts = parseTimestampMs(input);
  if (ts === null) return "刚刚";
  const diffSec = Math.max(0, Math.floor((Date.now() - ts) / 1000));
  if (diffSec < 10) return "刚刚";
  if (diffSec < 60) return `${diffSec} 秒前`;
  const min = Math.floor(diffSec / 60);
  if (min < 60) return `${min} 分钟前`;
  const hr = Math.floor(min / 60);
  if (hr < 24) return `${hr} 小时前`;
  return `${Math.floor(hr / 24)} 天前`;
}
