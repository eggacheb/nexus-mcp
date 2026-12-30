import type { ToolCallAttribution } from "./historyApi";

export * from "./httpClient";
export * from "./historyApi";
export * from "./policyApi";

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
  runningCalls?: number;
  status?: string;
  pinned?: boolean;
  archivedAt?: number | null;
  toolCallCount?: number;
  exactToolCallCount?: number;
  errorCount?: number;
  firstToolCallAt?: number | null;
  lastToolCallAt?: number | null;
  createdAt?: number;
  lastSeen?: number;
  targetId?: string | null;
  clientName?: string;
  webProvider?: WebSessionProvider;
  webChatId?: string;
  webUrl?: string;
  webTitle?: string;
  webTitleAuto?: boolean;
  agentRole?: string;
  isSubagent?: boolean;
  parentSessionId?: string;
}

export type SessionSummary = SessionItem;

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
  seq?: number;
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
  attribution?: ToolCallAttribution;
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
}

export interface RelayTunnelInfo {
  configured: boolean;
  connected: boolean;
  connecting: boolean;
  serverUrl?: string | null;
  username?: string | null;
  role?: string | null;
  slug?: string | null;
  spaceUrl?: string | null;
  error?: string | null;
  authFailed?: boolean;
  updateRequired?: boolean;
  minClientVersion?: string | null;
  serverVersion?: string | null;
}

export interface UpdateSnapshot {
  currentVersion: string;
  state:
    | "idle"
    | "checking"
    | "available"
    | "up_to_date"
    | "downloading"
    | "verifying"
    | "installing"
    | "installed_dry_run"
    | "error"
    | string;
  hasUpdate: boolean;
  latestVersion?: string | null;
  releaseNotes?: string | null;
  releaseUrl?: string | null;
  downloadUrl?: string | null;
  fileName?: string | null;
  checksumUrl?: string | null;
  publishedAt?: string | null;
  downloadedBytes: number;
  totalBytes?: number | null;
  checkedAt?: number | null;
  error?: string | null;
  canAutoInstall: boolean;
  required: boolean;
  minClientVersion?: string | null;
  serverVersion?: string | null;
}

export interface StatusPayload {
  service: {
    state: "running" | "stopped";
    label: string;
    port: number;
    url: string;
    sessions: number;
  };
  executor: { state?: string; ok?: boolean; label?: string; detail?: string; ms?: number };
  tunnel: {
    mode?: string;
    state?: string;
    label?: string;
    detail?: string;
    url?: string;
    publicUrl?: string;
    ingressHint?: string;
    process?: {
      running?: boolean;
      autoRestarting?: boolean;
      configPath?: string;
    };
    tailscale?: {
      installed?: boolean;
      loggedIn?: boolean;
      funnelActive?: boolean;
      dnsName?: string;
      url?: string;
      approvalUrl?: string;
      error?: string;
    };
    relay?: RelayTunnelInfo;
  };
  relay?: RelayTunnelInfo;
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
    pairingCode?: string | null;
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
  remoteAdminMode?: boolean;
  localExecutorDisabled?: boolean;
  nodeDistDisabled?: boolean;
  tenantSlug?: string | null;
  tenantsEnabled?: boolean;
  accountUsername?: string | null;
  accountRole?: "admin" | "user" | string;
  passwordAuthEnabled?: boolean;
  oauthRecoveryWarning?: string | null;
}

export interface TenantSummaryItem {
  slug: string;
  username?: string;
  label: string;
  note?: string | null;
  enabled: boolean;
  hasPassword?: boolean;
  createdAt: number;
  updatedAt: number;
  mcpUrl: string;
  remoteUrl: string;
  ingressMode: string;
  pairingLocked: boolean;
  pairingOpenUntil?: number | null;
  authorizedClients: number;
  nodeCount: number;
  onlineNodeCount: number;
  online?: boolean;
  connectedAt?: number | null;
  targetCount: number;
  activeSessions: number;
  pendingApprovalsCount: number;
}

export interface TenantsListResponse {
  hubBaseUrl: string;
  relayMode?: boolean;
  localExecutorDisabled: boolean;
  nodeDistDisabled?: boolean;
  serverVersion?: string | null;
  minClientVersion?: string | null;
  tenants: TenantSummaryItem[];
}

export interface TenantCredentialsBundle {
  serverUrl?: string;
  username?: string;
  password?: string | null;
  mcpUrl: string;
  mcpToken?: string | null;
  remoteUrl: string;
  remoteAdminToken?: string | null;
}

export interface TenantCreateResponse {
  ok: boolean;
  tenant: TenantSummaryItem;
  credentials: TenantCredentialsBundle;
  pairCode?: PairCodePayload | null;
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
  nodeDistDisabled?: boolean;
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
  tokenHidden?: boolean;
  tunnelMode: string;
  ephemeral: boolean;
  oauth: { url: string; available: boolean };
}

export interface SettingsPayload {
  shell: string;
  supportedShells: string[];
  maxOutputBytes: number;
  defaultTimeoutMs: number;
  logLevel: string;
  ingressMode: string;
  toolAnnotationMode?: "standard" | "balanced" | "full" | string;
  tunnelUrl: string;
  commandPolicy: string;
  historyRetentionDays?: number;
  logRetentionDays?: number;
  autoArchiveIdleHours?: number;
}

export type SettingsSnapshot = SettingsPayload;

export interface UpstreamItem {
  id: string;
  url: string;
  enabled: boolean;
  transport?: string;
  prefix?: string;
  state?: string;
  toolCount?: number;
  error?: string;
  headerKeys?: string[];
  timeoutMs?: number;
  allow?: string[];
  deny?: string[];
  descriptionHint?: string;
}

export interface UpstreamsSnapshot {
  upstreams?: UpstreamItem[];
  servers?: UpstreamItem[];
  mediaLimits?: { maxImageMb: number; maxTotalMb: number; maxTextKb?: number };
}

export function parseTimestampMs(input?: string | number | null): number | null {
  if (typeof input === "number" && Number.isFinite(input) && input > 0) return input;
  if (typeof input === "string" && input.trim()) {
    const asNum = Number(input);
    if (Number.isFinite(asNum) && asNum > 0) return asNum;
    const parsed = Date.parse(input);
    if (!Number.isNaN(parsed)) return parsed;
  }
  return null;
}

export function sessionLastSeenMs(s: Pick<SessionItem, "lastSeen">): number {
  return parseTimestampMs(s.lastSeen) ?? 0;
}

export function sessionCreatedAtMs(
  s: Pick<SessionItem, "createdAt" | "lastSeen">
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
  return hr > 0 ? `${hr}:${pad(min)}:${pad(sec)}` : `${pad(min)}:${pad(sec)}`;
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
