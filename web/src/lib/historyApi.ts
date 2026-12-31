import { apiDelete, apiGet, apiPost } from "./httpClient";
import type { SessionItem, ToolCallRecord } from "./api";

export interface ToolCallAttribution {
  sessionStatus: string;
  isSubagent: boolean;
  agentRole?: string;
  parentSessionId?: string;
  orchestratorSid?: string;
  orchestratorTitle?: string;
  webChatId?: string;
  webUrl?: string;
}

export type HistoryClearCategory =
  | "logs"
  | "disk_logs"
  | "tool_calls"
  | "jobs"
  | "sessions"
  | "archived_sessions"
  | "all";

export interface DiskLogStats {
  logFilesCount: number;
  diskLogBytes: number;
  spillFilesCount: number;
  spillOutputBytes: number;
}

export interface LogSweepReport {
  deletedLogFiles: number;
  truncatedLogFiles: number;
  deletedSpillFiles: number;
  reclaimedBytes: number;
}

export interface HistoryStatsData {
  dbBytes: number;
  walBytes: number;
  totalBytes: number;
  freeBytes: number;
  uncompressedPayloadBytes: number;
  compressedBlobBytes: number;
  savedBytes: number;
  sessionsCount: number;
  archivedSessionsCount: number;
  subagentsCount: number;
  pinnedSessionsCount: number;
  toolCallsCount: number;
  jobsCount: number;
  logsCount: number;
  retentionDays: number;
  logRetentionDays: number;
  autoArchiveIdleHours: number;
  diskLogs: DiskLogStats;
  oldestTsMs?: number;
}

export type HistoryStatsSnapshot = HistoryStatsData;

export interface PruneReportData {
  deletedSessions: number;
  deletedToolCalls: number;
  deletedJobs: number;
  deletedLogs: number;
  autoArchivedSessions?: number;
  deletedLogFiles?: number;
  truncatedLogFiles?: number;
  deletedSpillFiles?: number;
  reclaimedDiskBytes?: number;
}

export interface HistorySessionCounts {
  total: number;
  archived: number;
  ended: number;
  active: number;
  subagents: number;
  pinned: number;
}

export interface HistorySessionsParams {
  q?: string;
  targetId?: string;
  state?: "all" | "archived" | "ended" | "active";
  pinned?: boolean;
  limit?: number;
}

export interface HistorySessionsResponse {
  sessions: SessionItem[];
  counts: HistorySessionCounts;
}

export interface PagedToolCallsParams {
  beforeSeq?: number | null;
  limit?: number;
  category?: string;
  tools?: string[];
  status?: string;
  source?: string;
  targetId?: string;
  q?: string;
  sids?: string[];
}

export interface GlobalToolCallCounts {
  all: number;
  shell: number;
  write: number;
  read: number;
  upstream: number;
  statusAll: number;
  error: number;
  ok: number;
}

export interface PagedToolCallsResponse {
  calls: ToolCallRecord[];
  hasMore: boolean;
  nextBeforeSeq: number | null;
  scannedCount: number;
  counts?: GlobalToolCallCounts | null;
}

export interface SessionArchiveResponse {
  ok: boolean;
  archivedIds: string[];
  count: number;
  sessions: SessionItem[];
}

export interface SessionRestoreResponse {
  ok: boolean;
  restoredIds: string[];
  count: number;
  sessions: SessionItem[];
}

export interface SessionPinResponse {
  ok: boolean;
  updated: number;
  pinned: boolean;
  sessions: SessionItem[];
}

export interface SessionDeleteResponse {
  ok: boolean;
  deleted: number;
  sessions: SessionItem[];
}

export interface SessionTerminateResponse {
  ok: boolean;
  sessionId: string;
  terminated: boolean;
  permanent: boolean;
  sessions: SessionItem[];
}

export const archiveSessions = (sessionIds: string[], cascadeSubagents = true) =>
  apiPost<SessionArchiveResponse>("/api/sessions/archive", {
    sessionIds,
    cascadeSubagents,
  });

export const restoreSessions = (sessionIds: string[]) =>
  apiPost<SessionRestoreResponse>("/api/sessions/restore", { sessionIds });

export const pinSessions = (sessionIds: string[], pinned: boolean) =>
  apiPost<SessionPinResponse>("/api/sessions/pin", { sessionIds, pinned });

export const deleteSessionsPermanent = (
  sessionIds: string[],
  deleteToolCalls = true
) =>
  apiPost<SessionDeleteResponse>("/api/sessions/delete", {
    sessionIds,
    deleteToolCalls,
  });

export const terminateSession = (sid: string, permanent = false) =>
  apiDelete<SessionTerminateResponse>(
    `/api/sessions/${encodeURIComponent(sid)}${permanent ? "?permanent=1" : ""}`
  );

export function fetchHistorySessions(
  params: HistorySessionsParams = {}
): Promise<HistorySessionsResponse> {
  const qs = new URLSearchParams();
  if (params.q && params.q.trim()) qs.set("q", params.q.trim());
  const targetId = params.targetId?.trim();
  if (targetId && targetId.toLowerCase() !== "all") {
    qs.set("targetId", targetId);
  }
  if (params.state && params.state !== "all") qs.set("state", params.state);
  if (params.pinned) qs.set("pinned", "1");
  if (typeof params.limit === "number" && params.limit >= 1) {
    qs.set("limit", String(Math.floor(params.limit)));
  }
  const suffix = qs.toString();
  return apiGet<HistorySessionsResponse>(
    suffix ? `/api/history/sessions?${suffix}` : "/api/history/sessions"
  );
}

export function fetchPagedToolCalls(
  params: PagedToolCallsParams = {}
): Promise<PagedToolCallsResponse> {
  const qs = new URLSearchParams();
  qs.set("paged", "1");
  qs.set("includeAttribution", "1");
  if (typeof params.beforeSeq === "number" && params.beforeSeq > 0) {
    qs.set("beforeSeq", String(Math.floor(params.beforeSeq)));
  }
  if (typeof params.limit === "number" && params.limit >= 1) {
    qs.set("limit", String(Math.floor(params.limit)));
  }
  if (params.category && params.category !== "all") {
    qs.set("category", params.category);
  }
  if (params.tools && params.tools.length > 0) {
    qs.set("tools", params.tools.join(","));
  }
  if (params.status && params.status !== "all") {
    qs.set("status", params.status);
  }
  if (params.source && params.source !== "all") {
    qs.set("source", params.source);
  }
  const targetId = params.targetId?.trim();
  if (targetId && targetId.toLowerCase() !== "all") {
    qs.set("targetId", targetId);
  }
  if (params.q && params.q.trim()) {
    qs.set("q", params.q.trim());
  }
  if (params.sids && params.sids.length > 0) {
    qs.set("sids", params.sids.join(","));
  }
  return apiGet<PagedToolCallsResponse>(`/api/tool-calls?${qs.toString()}`);
}

export const fetchHistoryStats = () =>
  apiGet<{
    stats: HistoryStatsData;
    logRetentionDays?: number;
    autoArchiveIdleHours?: number;
    diskLogs?: DiskLogStats;
  }>("/api/history/stats");

export const pruneHistory = (retentionDays?: number) =>
  apiPost<{
    ok: boolean;
    pruned: PruneReportData;
    autoArchivedIds?: string[];
    disk?: LogSweepReport;
    stats: HistoryStatsData;
  }>(
    "/api/history/prune",
    retentionDays !== undefined ? { retentionDays } : {}
  );

export const clearHistoryCategory = (category: HistoryClearCategory) =>
  apiPost<{
    ok: boolean;
    cleared: PruneReportData;
    disk?: LogSweepReport;
    stats: HistoryStatsData;
  }>("/api/history/clear", { category });
