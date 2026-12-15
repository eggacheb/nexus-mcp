import { parseTimestampMs, sessionLastSeenMs } from "../../lib/api";
import type {
  BackgroundJobItem,
  SessionItem,
  ToolCallRecord,
} from "../../lib/api";
import {
  DEFAULT_WORKSPACE_ID,
  SESSION_MERGE_GAP_MS,
  type AgentLaneFilter,
  type LogicalSession,
  type SubagentMember,
} from "./workspaceTypes";
import { shortSid, summarizeToolArgs } from "./workspaceUtils";

export function isExplicitSubagentItem(s: SessionItem): boolean {
  return Boolean(s.isSubagent || s.agentRole?.trim() || s.parentSessionId?.trim());
}

function isEmptyTransportProbe(s: SessionItem): boolean {
  if (isExplicitSubagentItem(s)) return false;
  if (s.webUrl || s.webChatId || s.webTitle?.trim() || s.title?.trim() || s.targetId) {
    return false;
  }
  const client = (s.clientName ?? "").trim().toLowerCase();
  return client === "mcp" && s.toolCallCount === 0;
}

export function buildLogicalSessions(
  rawSessions: SessionItem[],
  validTargetIds: Set<string>,
  customTitles: Record<string, string>,
  pinnedSet: Set<string>,
  firstSeenMap: Map<string, number>
): LogicalSession[] {
  const effectiveRaw = rawSessions.filter((s) => !isEmptyTransportProbe(s));

  const birthMsOf = (s: SessionItem): number => {
    const explicitCreated = parseTimestampMs(s.createdAt);
    if (explicitCreated) return explicitCreated;
    const cached = firstSeenMap.get(s.sessionId);
    if (cached && cached > 0) return cached;
    return sessionLastSeenMs(s);
  };

  const byId = new Map<string, SessionItem>();
  const byShortId = new Map<string, SessionItem>();
  for (const s of effectiveRaw) {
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
  for (const s of effectiveRaw) {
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
    const deferredChildren: SessionItem[] = [];

    const tryAttachToCluster = (item: SessionItem): void => {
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
        return;
      }

      if (!itemExplicitSub && (item.webUrl || item.webChatId)) {
        const matchedWebCluster = clusters.find((cl) =>
          cl.some(
            (c) =>
              !isExplicitSubagentItem(c) &&
              ((item.webUrl && c.webUrl === item.webUrl) ||
                (item.webChatId && c.webChatId === item.webChatId))
          )
        );
        if (matchedWebCluster) {
          matchedWebCluster.push(item);
          return;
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
        return;
      }

      const withinWindow =
        clusterAnyActive ||
        clusterMaxLastSeen === 0 ||
        itemCreated === 0 ||
        Math.max(0, itemCreated - clusterMaxLastSeen) <= SESSION_MERGE_GAP_MS;

      if (itemExplicitSub && withinWindow) {
        currentCluster.push(item);
        return;
      }

      const clusterHasExplicitIdentity = currentCluster.some(
        (c) =>
          !isExplicitSubagentItem(c) &&
          Boolean(
            c.webUrl ||
              c.webChatId ||
              c.webTitle?.trim() ||
              c.title?.trim() ||
              customTitles[c.sessionId]?.trim() ||
              pinnedSet.has(c.sessionId)
          )
      );

      if (withinWindow && !(hasExplicitIdentity && clusterHasExplicitIdentity)) {
        currentCluster.push(item);
      } else {
        clusters.push([item]);
      }
    };

    // 第一遍：先处理非 parentSessionId 显式指向未来的会话，若父会话已在簇内则直接吸附
    for (const item of asc) {
      if (item.parentSessionId) {
        const pTrim = item.parentSessionId.trim();
        const pShort = shortSid(pTrim);
        const matchedCluster = clusters.find((cl) =>
          cl.some((c) => c.sessionId === pTrim || shortSid(c.sessionId) === pShort)
        );
        if (matchedCluster) {
          matchedCluster.push(item);
          continue;
        }
        if (list.some((c) => c.sessionId === pTrim || shortSid(c.sessionId) === pShort)) {
          deferredChildren.push(item);
          continue;
        }
      }
      tryAttachToCluster(item);
    }

    // 第二遍：将乱序先到的显式子代理吸附回其真实父簇
    for (const child of deferredChildren) {
      const pTrim = (child.parentSessionId ?? "").trim();
      const pShort = shortSid(pTrim);
      const matchedCluster = clusters.find((cl) =>
        cl.some((c) => c.sessionId === pTrim || shortSid(c.sessionId) === pShort)
      );
      if (matchedCluster) {
        matchedCluster.push(child);
      } else {
        tryAttachToCluster(child);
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

      const mainSids: string[] =
        nonExplicitCandidates.length > 0 ? [anchor.sessionId] : [];
      const rawSubagents: SessionItem[] = [];

      for (const c of cluster) {
        if (nonExplicitCandidates.length > 0 && c.sessionId === anchor.sessionId) continue;
        // 仅显式声明为子代理（isSubagent / agentRole / parentSessionId）的连接进入子代理树；
        // 云端分布式 MCP Worker 连接池产生的无标签并发连接统一折叠进主控会话 mainSids，保留全部调用与日志且绝不制造假子代理。
        if (isExplicitSubagentItem(c)) {
          rawSubagents.push(c);
        } else {
          mainSids.push(c.sessionId);
        }
      }

      const sortedRawSubs = [...rawSubagents].sort((a, b) => {
        const ba = birthMsOf(a);
        const bb = birthMsOf(b);
        if (ba !== bb) return ba - bb;
        return a.sessionId.localeCompare(b.sessionId);
      });

      // 同一簇内具有相同 agentRole 的多条池化子代理连接自动聚合为 1 个逻辑子代理泳道
      const groupedSubs: Array<{
        primary: SessionItem;
        members: SessionItem[];
        role?: string;
      }> = [];
      const roleGroupIdx = new Map<string, number>();

      for (const sa of sortedRawSubs) {
        const cleanRole = sa.agentRole?.trim() || undefined;
        const roleKey = cleanRole ? cleanRole.toLowerCase() : null;
        if (roleKey !== null && roleGroupIdx.has(roleKey)) {
          const gIdx = roleGroupIdx.get(roleKey)!;
          groupedSubs[gIdx].members.push(sa);
        } else {
          if (roleKey !== null) {
            roleGroupIdx.set(roleKey, groupedSubs.length);
          }
          groupedSubs.push({
            primary: sa,
            members: [sa],
            role: cleanRole,
          });
        }
      }

      const subagents: SubagentMember[] = groupedSubs.map((g, sIdx) => {
        const memberSids = g.members.map((m) => m.sessionId);
        const births = g.members.map(birthMsOf).filter((t) => t > 0);
        const seens = g.members.map(sessionLastSeenMs).filter((t) => t > 0);
        return {
          sessionId: g.primary.sessionId,
          sids: memberSids,
          shortId: shortSid(g.primary.sessionId),
          index: sIdx + 1,
          active: g.members.some((m) => m.active),
          createdAt: births.length > 0 ? Math.min(...births) : 0,
          lastSeen: seens.length > 0 ? Math.max(...seens) : 0,
          agentRole: g.role,
          colorIndex: sIdx % 6,
        };
      });

      const allSubSids = subagents.flatMap((sa) => sa.sids);
      const sids = [...mainSids, ...allSubSids];
      const active = cluster.some((c) => c.active);
      const birthTimes = cluster.map(birthMsOf).filter((t) => t > 0);
      const seenTimes = cluster.map(sessionLastSeenMs).filter((t) => t > 0);
      const startedAt = birthTimes.length > 0 ? Math.min(...birthTimes) : 0;
      const lastSeen = seenTimes.length > 0 ? Math.max(...seenTimes) : 0;

      // 严格仅从主控会话池分别提取链接与标题元数据，防止多连接池分片互相覆盖或子代理污染父会话链接
      const mainPool = nonExplicitCandidates;
      const reversedMain = [...mainPool].reverse();
      const linkSource = reversedMain.find(
        (c) => c.webUrl || c.webChatId || c.webProvider
      );
      const titleSource = reversedMain.find((c) => c.webTitle?.trim());
      const rawTitle =
        titleSource?.webTitle?.trim() ||
        mainPool.find((c) => c.title?.trim())?.title?.trim();
      const clientName =
        mainPool
          .find((c) => c.clientName?.trim() && c.clientName !== "未知")
          ?.clientName?.trim() ??
        cluster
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
        webProvider: linkSource?.webProvider ?? titleSource?.webProvider,
        webChatId: linkSource?.webChatId,
        webUrl: linkSource?.webUrl,
        webTitle: titleSource?.webTitle,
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
      for (const sid of sa.sids) {
        map.set(sid, { sa, parent: s });
        map.set(shortSid(sid), { sa, parent: s });
      }
    }
  }
  return map;
}

export function resolveSubagentDisplayInfo(
  sa: SubagentMember,
  bgJobs: BackgroundJobItem[],
  toolCalls: ToolCallRecord[]
): { roleLabel: string; actionHint: string; hasRunningJob: boolean } {
  const fullSet = new Set(sa.sids);
  const shortSet = new Set(sa.sids.map(shortSid));

  const runningJob = bgJobs.find(
    (j) =>
      j.status === "running" &&
      Boolean(
        j.sessionId && (fullSet.has(j.sessionId) || shortSet.has(shortSid(j.sessionId)))
      )
  );
  const saCalls = toolCalls.filter(
    (c) =>
      fullSet.has(c.sessionId) ||
      fullSet.has(c.sid) ||
      shortSet.has(shortSid(c.sessionId)) ||
      shortSet.has(c.sid)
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

export function resolveLaneSids(
  selectedSession: LogicalSession,
  effectiveAgentFilter: AgentLaneFilter
): string[] {
  if (effectiveAgentFilter === "ALL") return selectedSession.sids;
  if (effectiveAgentFilter === "MAIN") return selectedSession.mainSids;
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
