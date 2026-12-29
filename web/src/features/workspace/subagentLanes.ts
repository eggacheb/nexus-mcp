import type { BackgroundJobItem, ToolCallRecord } from "../../lib/api";
import type {
  AgentLaneFilter,
  LogicalSession,
  SubagentMember,
} from "./workspaceTypes";
import { findSubagentRunningJob, shortSid, summarizeToolArgs } from "./workspaceUtils";

export type SubagentLookupMap = Map<string, { sa: SubagentMember; parent: LogicalSession }>;

export function buildSubagentLookup(logicalSessions: LogicalSession[]): SubagentLookupMap {
  const map: SubagentLookupMap = new Map();
  for (const s of logicalSessions) {
    for (const sa of s.subagents) {
      for (const sid of sa.sids) {
        map.set(sid, { sa, parent: s });
        map.set(shortSid(sid), { sa, parent: s });
      }
    }
  }
  return map;
}

export interface SubagentDisplayInfo {
  roleLabel: string;
  actionHint: string;
  hasRunningJob: boolean;
}

/**
 * O(N + S) batch computation of display metadata for all subagents in a session,
 * replacing O(S * N log N) per-subagent scanning & sorting.
 */
export function buildSubagentDisplayInfoMap(
  subagents: readonly SubagentMember[],
  bgJobs: readonly BackgroundJobItem[],
  toolCalls: readonly ToolCallRecord[]
): Map<string, SubagentDisplayInfo> {
  const result = new Map<string, SubagentDisplayInfo>();
  if (subagents.length === 0) return result;

  const sidToSa = new Map<string, SubagentMember>();
  const runningJobBySa = new Map<string, BackgroundJobItem>();
  for (const sa of subagents) {
    for (const sid of sa.sids) {
      sidToSa.set(sid, sa);
      sidToSa.set(shortSid(sid), sa);
    }
  }

  for (const j of bgJobs) {
    if (j.status !== "running" || !j.sessionId) continue;
    const sa = sidToSa.get(j.sessionId) ?? sidToSa.get(shortSid(j.sessionId));
    if (sa && !runningJobBySa.has(sa.sessionId)) {
      runningJobBySa.set(sa.sessionId, j);
    }
  }

  const firstCallBySa = new Map<string, ToolCallRecord>();
  const firstWorkCallBySa = new Map<string, ToolCallRecord>();
  const latestCallBySa = new Map<string, ToolCallRecord>();
  const latestRunningBySa = new Map<string, ToolCallRecord>();

  const isEarlier = (a: ToolCallRecord, b: ToolCallRecord) =>
    a.startedAt !== b.startedAt ? a.startedAt < b.startedAt : (a.seq ?? 0) < (b.seq ?? 0);

  for (const c of toolCalls) {
    const sa =
      sidToSa.get(c.sessionId) ??
      sidToSa.get(c.sid) ??
      sidToSa.get(shortSid(c.sessionId));
    if (!sa) continue;
    const key = sa.sessionId;
    const curFirst = firstCallBySa.get(key);
    if (!curFirst || isEarlier(c, curFirst)) firstCallBySa.set(key, c);

    if (c.tool !== "target_bind") {
      const curFirstWork = firstWorkCallBySa.get(key);
      if (!curFirstWork || isEarlier(c, curFirstWork)) firstWorkCallBySa.set(key, c);
    }

    const curLatest = latestCallBySa.get(key);
    if (!curLatest || !isEarlier(c, curLatest)) latestCallBySa.set(key, c);

    if (c.status === "running") {
      const curRun = latestRunningBySa.get(key);
      if (!curRun || !isEarlier(c, curRun)) latestRunningBySa.set(key, c);
    }
  }

  for (const sa of subagents) {
    const key = sa.sessionId;
    const runningJob = runningJobBySa.get(key);
    let roleLabel = sa.agentRole?.trim() ?? "";
    if (!roleLabel) {
      const firstWorkCall = firstWorkCallBySa.get(key) ?? firstCallBySa.get(key);
      if (firstWorkCall) {
        const argBrief = summarizeToolArgs(firstWorkCall.tool, firstWorkCall.args);
        const concise = argBrief.length > 18 ? `${argBrief.slice(0, 18)}…` : argBrief;
        roleLabel = `${firstWorkCall.tool} ${concise}`.trim();
      } else {
        roleLabel = `子代理 #${sa.index}`;
      }
    }
    let actionHint = "";
    if (runningJob) {
      actionHint = `后台: ${runningJob.commandSummary}`;
    } else {
      const latestCall = latestRunningBySa.get(key) ?? latestCallBySa.get(key);
      if (latestCall) {
        actionHint = `${latestCall.status === "running" ? "执行中: " : ""}${latestCall.tool} ${summarizeToolArgs(latestCall.tool, latestCall.args)}`;
      }
    }
    const info: SubagentDisplayInfo = {
      roleLabel,
      actionHint,
      hasRunningJob: Boolean(runningJob),
    };
    result.set(sa.sessionId, info);
    result.set(sa.shortId, info);
  }
  return result;
}

export function resolveSubagentDisplayInfo(
  sa: SubagentMember,
  bgJobs: BackgroundJobItem[],
  toolCalls: ToolCallRecord[]
): { roleLabel: string; actionHint: string; hasRunningJob: boolean } {
  const fullSet = new Set(sa.sids);
  const shortSet = new Set(sa.sids.map(shortSid));
  const runningJob = findSubagentRunningJob(sa, bgJobs);
  const saCalls = toolCalls
    .filter(
      (c) =>
        fullSet.has(c.sessionId) ||
        fullSet.has(c.sid) ||
        shortSet.has(shortSid(c.sessionId)) ||
        shortSet.has(c.sid)
    )
    .sort((a, b) => a.startedAt - b.startedAt || (a.seq ?? 0) - (b.seq ?? 0));
  let roleLabel = sa.agentRole?.trim() ?? "";
  if (!roleLabel) {
    const firstWorkCall = saCalls.find((c) => c.tool !== "target_bind") ?? saCalls[0];
    if (firstWorkCall) {
      const argBrief = summarizeToolArgs(firstWorkCall.tool, firstWorkCall.args);
      const concise = argBrief.length > 18 ? `${argBrief.slice(0, 18)}…` : argBrief;
      roleLabel = `${firstWorkCall.tool} ${concise}`.trim();
    } else {
      roleLabel = `子代理 #${sa.index}`;
    }
  }
  let actionHint = "";
  if (runningJob) {
    actionHint = `后台: ${runningJob.commandSummary}`;
  } else {
    const runningCall = [...saCalls].reverse().find((c) => c.status === "running");
    const latestCall = runningCall ?? saCalls[saCalls.length - 1];
    if (latestCall) {
      actionHint = `${latestCall.status === "running" ? "执行中: " : ""}${latestCall.tool} ${summarizeToolArgs(latestCall.tool, latestCall.args)}`;
    }
  }
  return { roleLabel, actionHint, hasRunningJob: Boolean(runningJob) };
}

export function normalizeLaneForSession(
  session: LogicalSession | null | undefined,
  rawLane?: AgentLaneFilter | null
): AgentLaneFilter {
  const trimmed = rawLane?.trim();
  if (!session || !trimmed || trimmed === "ALL") return "ALL";
  if (trimmed === "MAIN") {
    return session.mainSids.length > 0 ? "MAIN" : "ALL";
  }
  const targetShort = shortSid(trimmed);
  const matched = session.subagents.find(
    (sa) =>
      sa.sessionId === trimmed ||
      sa.primarySid === trimmed ||
      sa.sids.some((sid) => sid === trimmed || shortSid(sid) === targetShort)
  );
  return matched ? matched.sessionId : "ALL";
}

export function resolveLaneSids(
  selectedSession: LogicalSession,
  effectiveAgentFilter: AgentLaneFilter
): string[] {
  if (effectiveAgentFilter === "ALL") return selectedSession.sids;
  if (effectiveAgentFilter === "MAIN") {
    return selectedSession.mainSids.length > 0 ? selectedSession.mainSids : selectedSession.sids;
  }
  const targetShort = shortSid(effectiveAgentFilter);
  const matchedSa = selectedSession.subagents.find(
    (sa) =>
      sa.sessionId === effectiveAgentFilter ||
      sa.sids.some((sid) => sid === effectiveAgentFilter || shortSid(sid) === targetShort)
  );
  return matchedSa ? matchedSa.sids : [effectiveAgentFilter];
}

export function matchesAgentLane(
  selectedSession: LogicalSession | null,
  effectiveAgentFilter: AgentLaneFilter,
  rawSid?: string | null
): boolean {
  if (!selectedSession || effectiveAgentFilter === "ALL") return true;
  if (!rawSid) return effectiveAgentFilter === "MAIN";
  const sShort = shortSid(rawSid);
  const laneSids = resolveLaneSids(selectedSession, effectiveAgentFilter);
  return laneSids.some((sid) => sid === rawSid || shortSid(sid) === sShort);
}
