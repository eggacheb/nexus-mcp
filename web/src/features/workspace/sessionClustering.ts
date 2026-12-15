import { parseTimestampMs, sessionLastSeenMs } from "../../lib/api";
import type {
  BackgroundJobItem,
  SessionItem,
  ToolCallRecord,
} from "../../lib/api";
import {
  DEFAULT_WORKSPACE_ID,
  SESSION_MERGE_GAP_MS,
  SUBAGENT_BURST_WINDOW_MS,
  type AgentLaneFilter,
  type LogicalSession,
  type SubagentMember,
} from "./workspaceTypes";
import { shortSid, summarizeToolArgs } from "./workspaceUtils";

export function isExplicitSubagentItem(s: SessionItem): boolean {
  return Boolean(s.isSubagent || s.agentRole?.trim() || s.parentSessionId?.trim());
}

export function buildLogicalSessions(
  rawSessions: SessionItem[],
  validTargetIds: Set<string>,
  customTitles: Record<string, string>,
  pinnedSet: Set<string>,
  firstSeenMap: Map<string, number>
): LogicalSession[] {
  const birthMsOf = (s: SessionItem): number => {
    const explicitCreated = parseTimestampMs(s.createdAt);
    if (explicitCreated) return explicitCreated;
    const cached = firstSeenMap.get(s.sessionId);
    if (cached && cached > 0) return cached;
    return sessionLastSeenMs(s);
  };

  const byId = new Map<string, SessionItem>();
  const byShortId = new Map<string, SessionItem>();
  for (const s of rawSessions) {
    byId.set(s.sessionId, s);
    byShortId.set(shortSid(s.sessionId), s);
  }

  const resolveWsKey = (s: SessionItem): string => {
    if (s.targetId && validTargetIds.has(s.targetId)) return s.targetId;
    if (s.parentSessionId) {
      const p = byId.get(s.parentSessionId) ?? byShortId.get(shortSid(s.parentSessionId));
      if (p?.targetId && validTargetIds.has(p.targetId)) return p.targetId;
    }
    return DEFAULT_WORKSPACE_ID;
  };

  const byWorkspace = new Map<string, SessionItem[]>();
  for (const s of rawSessions) {
    const wsKey = resolveWsKey(s);
    const list = byWorkspace.get(wsKey) ?? [];
    list.push(s);
    byWorkspace.set(wsKey, list);
  }

  const result: LogicalSession[] = [];

  for (const [wsKey, list] of byWorkspace.entries()) {
    const asc = [...list].sort((a, b) => {
      const ca = birthMsOf(a);
      const cb = birthMsOf(b);
      if (ca !== cb) return ca - cb;
      return a.sessionId.localeCompare(b.sessionId);
    });
    const clusters: SessionItem[][] = [];

    for (const item of asc) {
      const itemCreated = birthMsOf(item);
      const itemExplicitSub = isExplicitSubagentItem(item);
      const hasExplicitIdentity =
        !itemExplicitSub &&
        Boolean(
          item.webUrl ||
            item.webChatId ||
            item.webTitle?.trim() ||
            item.title?.trim() ||
            customTitles[item.sessionId]?.trim() ||
            pinnedSet.has(item.sessionId)
        );

      if (clusters.length === 0) {
        clusters.push([item]);
        continue;
      }

      if (item.parentSessionId) {
        const pTrim = item.parentSessionId.trim();
        const matchedCluster = clusters.find((cl) =>
          cl.some((c) => c.sessionId === pTrim || shortSid(c.sessionId) === shortSid(pTrim))
        );
        if (matchedCluster) {
          matchedCluster.push(item);
          continue;
        }
      }

      const currentCluster = clusters[clusters.length - 1];
      const clusterMaxLastSeen = Math.max(0, ...currentCluster.map(sessionLastSeenMs));
      const clusterAnyActive = currentCluster.some((c) => c.active);
      const clusterWebKey = currentCluster.find(
        (c) => !isExplicitSubagentItem(c) && (c.webUrl || c.webChatId)
      );
      const itemWebKey = !itemExplicitSub ? item.webUrl || item.webChatId : undefined;

      if (clusterWebKey && itemWebKey) {
        const sameWeb =
          (clusterWebKey.webUrl && clusterWebKey.webUrl === item.webUrl) ||
          (clusterWebKey.webChatId && clusterWebKey.webChatId === item.webChatId);
        if (sameWeb) {
          currentCluster.push(item);
        } else {
          clusters.push([item]);
        }
        continue;
      }

      const withinWindow =
        clusterAnyActive ||
        clusterMaxLastSeen === 0 ||
        itemCreated === 0 ||
        Math.max(0, itemCreated - clusterMaxLastSeen) <= SESSION_MERGE_GAP_MS;

      if (itemExplicitSub && withinWindow) {
        currentCluster.push(item);
        continue;
      }

      const clusterHasTitle = currentCluster.some(
        (c) =>
          !isExplicitSubagentItem(c) &&
          Boolean(c.webTitle?.trim() || c.title?.trim() || customTitles[c.sessionId]?.trim())
      );

      if (withinWindow && !(hasExplicitIdentity && clusterHasTitle)) {
        currentCluster.push(item);
      } else {
        clusters.push([item]);
      }
    }

    clusters.forEach((cluster, idx) => {
      const nonExplicitCandidates = cluster.filter((c) => !isExplicitSubagentItem(c));
      const pool = nonExplicitCandidates.length > 0 ? nonExplicitCandidates : cluster;
      const anchor =
        pool.find(
          (c) =>
            c.webUrl ||
            c.webChatId ||
            c.webTitle?.trim() ||
            customTitles[c.sessionId]?.trim() ||
            pinnedSet.has(c.sessionId) ||
            c.title?.trim()
        ) ?? pool[0];

      const others = cluster.filter((c) => c.sessionId !== anchor.sessionId);
      const activeTotal = cluster.filter((c) => c.active).length;

      const mainSids: string[] = [anchor.sessionId];
      let mainMaxLastSeen = sessionLastSeenMs(anchor);
      let mainAnyActive = anchor.active;
      const rawSubagents: SessionItem[] = [];

      for (const c of others) {
        const cCreated = birthMsOf(c);
        const cLastSeen = sessionLastSeenMs(c);
        const explicitSub = isExplicitSubagentItem(c);
        const concurrentActive = (mainAnyActive && c.active) || (activeTotal >= 2 && c.active);
        const overlappedMain =
          cCreated > 0 &&
          mainMaxLastSeen > 0 &&
          cCreated <= mainMaxLastSeen + 5_000 &&
          mainMaxLastSeen > cCreated + 1_500;
        const burstWithSibling = others.some(
          (sib) =>
            sib.sessionId !== c.sessionId &&
            Math.abs(birthMsOf(sib) - cCreated) <= SUBAGENT_BURST_WINDOW_MS
        );

        if (explicitSub || concurrentActive || overlappedMain || burstWithSibling) {
          rawSubagents.push(c);
        } else {
          mainSids.push(c.sessionId);
          mainMaxLastSeen = Math.max(mainMaxLastSeen, cLastSeen);
          if (c.active) mainAnyActive = true;
        }
      }

      const subagents: SubagentMember[] = rawSubagents
        .sort((a, b) => {
          const ba = birthMsOf(a);
          const bb = birthMsOf(b);
          if (ba !== bb) return ba - bb;
          return a.sessionId.localeCompare(b.sessionId);
        })
        .map((sa, sIdx) => ({
          sessionId: sa.sessionId,
          shortId: shortSid(sa.sessionId),
          index: sIdx + 1,
          active: sa.active,
          createdAt: birthMsOf(sa),
          lastSeen: sessionLastSeenMs(sa),
          agentRole: sa.agentRole?.trim() || undefined,
          colorIndex: sIdx % 6,
        }));

      const sids = [...mainSids, ...subagents.map((sa) => sa.sessionId)];
      const active = cluster.some((c) => c.active);
      const birthTimes = cluster.map(birthMsOf).filter((t) => t > 0);
      const seenTimes = cluster.map(sessionLastSeenMs).filter((t) => t > 0);
      const startedAt = birthTimes.length > 0 ? Math.min(...birthTimes) : 0;
      const lastSeen = seenTimes.length > 0 ? Math.max(...seenTimes) : 0;
      const mainPool = cluster.filter((c) => mainSids.includes(c.sessionId));
      const metaSource =
        [...mainPool]
          .reverse()
          .find((c) => c.webUrl || c.webChatId || c.webTitle || c.webProvider) ??
        [...cluster]
          .reverse()
          .find((c) => c.webUrl || c.webChatId || c.webTitle || c.webProvider);
      const rawTitle =
        metaSource?.webTitle?.trim() ||
        mainPool.find((c) => c.title?.trim())?.title?.trim() ||
        cluster.find((c) => c.title?.trim())?.title?.trim();
      const clientName = cluster
        .find((c) => c.clientName?.trim() && c.clientName !== "未知")
        ?.clientName?.trim();

      result.push({
        id: anchor.sessionId,
        sids,
        mainSids,
        subagents,
        targetId: wsKey === DEFAULT_WORKSPACE_ID ? null : wsKey,
        active,
        startedAt,
        lastSeen,
        rawTitle,
        clientName,
        webProvider: metaSource?.webProvider,
        webChatId: metaSource?.webChatId,
        webUrl: metaSource?.webUrl,
        webTitle: metaSource?.webTitle,
        indexInWorkspace: idx + 1,
      });
    });
  }

  return result.sort((a, b) => {
    if (a.active !== b.active) return a.active ? -1 : 1;
    return b.lastSeen - a.lastSeen;
  });
}

export type SubagentLookupMap = Map<string, { sa: SubagentMember; parent: LogicalSession }>;

export function buildSubagentLookup(logicalSessions: LogicalSession[]): SubagentLookupMap {
  const map: SubagentLookupMap = new Map();
  for (const s of logicalSessions) {
    for (const sa of s.subagents) {
      map.set(sa.sessionId, { sa, parent: s });
      map.set(sa.shortId, { sa, parent: s });
    }
  }
  return map;
}

export function resolveSubagentDisplayInfo(
  sa: SubagentMember,
  bgJobs: BackgroundJobItem[],
  toolCalls: ToolCallRecord[]
): { roleLabel: string; actionHint: string; hasRunningJob: boolean } {
  const runningJob = bgJobs.find(
    (j) =>
      j.status === "running" &&
      j.sessionId &&
      (j.sessionId === sa.sessionId || shortSid(j.sessionId) === sa.shortId)
  );
  const saCalls = toolCalls.filter(
    (c) =>
      c.sessionId === sa.sessionId ||
      c.sid === sa.shortId ||
      shortSid(c.sessionId) === sa.shortId
  );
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

export function matchesAgentLane(
  selectedSession: LogicalSession | null,
  effectiveAgentFilter: AgentLaneFilter,
  rawSid?: string | null
): boolean {
  if (!selectedSession || effectiveAgentFilter === "ALL") return true;
  if (!rawSid) return effectiveAgentFilter === "MAIN";
  const sShort = shortSid(rawSid);
  if (effectiveAgentFilter === "MAIN") {
    return selectedSession.mainSids.some(
      (msid) => msid === rawSid || shortSid(msid) === sShort
    );
  }
  return rawSid === effectiveAgentFilter || sShort === shortSid(effectiveAgentFilter);
}
