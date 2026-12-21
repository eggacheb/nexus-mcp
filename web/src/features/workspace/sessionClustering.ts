import { parseTimestampMs, sessionLastSeenMs, type SessionItem } from "../../lib/api";
import {
  DEFAULT_WORKSPACE_ID,
  SESSION_MERGE_GAP_MS,
  type LogicalSession,
  type SessionLifecycleStatus,
  type SubagentMember,
} from "./workspaceTypes";
import { shortSid } from "./workspaceUtils";

export * from "./subagentLanes";

export interface SessionClusteringOptions {
  preserveHistoricalTargets?: boolean;
}

const hasExplicitWebTitle = (s: SessionItem): boolean =>
  !s.webTitleAuto && Boolean(s.webTitle?.trim());

export function isExplicitSubagentItem(s: SessionItem): boolean {
  if (s.isSubagent === false) return false;
  if (s.isSubagent === true) return true;
  if (hasExplicitWebTitle(s) || s.webChatId?.trim()) return false;
  return Boolean(s.parentSessionId?.trim() || s.agentRole?.trim());
}

const isItemArchived = (s: SessionItem): boolean => s.status === "archived";
const isClusterArchived = (cl: SessionItem[]): boolean => cl.some(isItemArchived);
const itemExactCalls = (s: SessionItem): number =>
  Math.max(s.toolCallCount ?? 0, s.exactToolCallCount ?? 0);

function isEmptyTransportProbe(s: SessionItem): boolean {
  if (isExplicitSubagentItem(s) || isItemArchived(s) || s.pinned) return false;
  if (s.webUrl || s.webChatId || hasExplicitWebTitle(s) || s.targetId) {
    return false;
  }
  return (s.clientName ?? "").trim().toLowerCase() === "mcp" && itemExactCalls(s) === 0;
}

export function buildLogicalSessions(
  rawSessions: SessionItem[],
  validTargetIds: Set<string>,
  customTitles: Record<string, string>,
  pinnedSet: Set<string>,
  firstSeenMap: Map<string, number>,
  options?: SessionClusteringOptions
): LogicalSession[] {
  const preserveHistoricalTargets = Boolean(options?.preserveHistoricalTargets);
  const dedupedById = new Map<string, SessionItem>();
  for (const s of rawSessions) {
    const sid = s.sessionId?.trim();
    if (!sid) continue;
    const prev = dedupedById.get(sid);
    if (!prev || sessionLastSeenMs(s) >= sessionLastSeenMs(prev)) {
      dedupedById.set(sid, s.sessionId === sid ? s : { ...s, sessionId: sid });
    }
  }
  const effectiveRaw = Array.from(dedupedById.values()).filter((s) => !isEmptyTransportProbe(s));

  const birthMsOf = (s: SessionItem): number => {
    const explicitCreated = parseTimestampMs(s.createdAt);
    const firstCall = parseTimestampMs(s.firstToolCallAt);
    if (explicitCreated && firstCall) return Math.min(explicitCreated, firstCall);
    if (explicitCreated) return explicitCreated;
    if (firstCall) return firstCall;
    const cached = firstSeenMap.get(s.sessionId);
    return cached && cached > 0 ? cached : sessionLastSeenMs(s);
  };

  const endMsOf = (s: SessionItem): number =>
    Math.max(birthMsOf(s), sessionLastSeenMs(s), parseTimestampMs(s.lastToolCallAt) ?? 0);

  // 1. 全局父子表先行：子代理强制跟随父会话工作区，preserveHistoricalTargets 保留已移除的历史 targetId
  const sessionById = new Map<string, SessionItem>();
  const sessionByShortId = new Map<string, SessionItem>();
  for (const s of effectiveRaw) {
    sessionById.set(s.sessionId, s);
    sessionByShortId.set(shortSid(s.sessionId), s);
  }

  const normalizeTargetKey = (tid?: string | null): string | null => {
    const t = tid?.trim();
    if (!t || t === DEFAULT_WORKSPACE_ID) return null;
    return preserveHistoricalTargets || validTargetIds.has(t) ? t : null;
  };

  const resolveWsKey = (s: SessionItem): string => {
    const visited = new Set<string>();
    let cur: SessionItem | undefined = s;
    while (cur && !visited.has(cur.sessionId)) {
      visited.add(cur.sessionId);
      const pid: string | undefined = cur.parentSessionId?.trim();
      if (!pid) break;
      const parent: SessionItem | undefined =
        sessionById.get(pid) ?? sessionByShortId.get(shortSid(pid));
      if (!parent || parent.sessionId === cur.sessionId) break;
      cur = parent;
    }
    const directKey = normalizeTargetKey(cur?.targetId) ?? normalizeTargetKey(s.targetId);
    if (directKey) return directKey;
    if (!s.parentSessionId?.trim() && isExplicitSubagentItem(s) && (s.webUrl || s.webChatId)) {
      const sArch = isItemArchived(s);
      const webMain = effectiveRaw.find(
        (m) =>
          !isExplicitSubagentItem(m) &&
          isItemArchived(m) === sArch &&
          ((s.webUrl && m.webUrl === s.webUrl) || (s.webChatId && m.webChatId === s.webChatId)) &&
          Boolean(normalizeTargetKey(m.targetId))
      );
      const inherited = normalizeTargetKey(webMain?.targetId);
      if (inherited) return inherited;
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
      const diff = birthMsOf(a) - birthMsOf(b);
      return diff !== 0 ? diff : a.sessionId.localeCompare(b.sessionId);
    });

    const clusters: SessionItem[][] = [];
    const deferredChildren: SessionItem[] = [];

    const findBestTimeWindowCluster = (item: SessionItem, requireMain: boolean): SessionItem[] | null => {
      const itemArch = isItemArchived(item);
      const subStart = birthMsOf(item);
      const subEnd = endMsOf(item);
      let best: SessionItem[] | null = null;
      let bestGap = Number.POSITIVE_INFINITY;
      let bestTie = Number.POSITIVE_INFINITY;

      for (const cl of clusters) {
        if (isClusterArchived(cl) !== itemArch) continue;
        if (cl.some((c) => !isExplicitSubagentItem(c)) !== requireMain) continue;
        const clStart = Math.min(...cl.map(birthMsOf));
        const clEnd = Math.max(...cl.map(endMsOf));
        const overlaps = subStart <= clEnd && subEnd >= clStart;
        const gap = overlaps ? 0 : subStart > clEnd ? subStart - clEnd : clStart - subEnd;
        if (gap > SESSION_MERGE_GAP_MS) continue;
        const tie = Math.abs(subStart - clStart);
        if (gap < bestGap || (gap === bestGap && tie < bestTie)) {
          best = cl;
          bestGap = gap;
          bestTie = tie;
        }
      }
      return best;
    };

    const isPinnedItem = (c: SessionItem): boolean =>
      Boolean(c.pinned) || pinnedSet.has(c.sessionId) || pinnedSet.has(shortSid(c.sessionId));

    const hasIdentity = (c: SessionItem): boolean =>
      !isExplicitSubagentItem(c) &&
      Boolean(
        c.webUrl ||
          c.webChatId ||
          hasExplicitWebTitle(c) ||
          customTitles[c.sessionId]?.trim() ||
          isPinnedItem(c)
      );

    const findWebMainCluster = (item: SessionItem, itemArch: boolean) => {
      if (!item.webUrl && !item.webChatId) return undefined;
      return clusters.find(
        (cl) =>
          isClusterArchived(cl) === itemArch &&
          cl.some(
            (c) =>
              !isExplicitSubagentItem(c) &&
              ((item.webUrl && c.webUrl === item.webUrl) ||
                (item.webChatId && c.webChatId === item.webChatId))
          )
      );
    };

    const tryAttachToCluster = (item: SessionItem): void => {
      const itemArch = isItemArchived(item);
      const itemCreated = birthMsOf(item);

      if (isExplicitSubagentItem(item)) {
        const matchedWebMain = findWebMainCluster(item, itemArch);
        if (matchedWebMain) {
          matchedWebMain.push(item);
          return;
        }
        const best =
          findBestTimeWindowCluster(item, true) ?? findBestTimeWindowCluster(item, false);
        if (best) best.push(item);
        else clusters.push([item]);
        return;
      }

      const matchedWeb = findWebMainCluster(item, itemArch);
      if (matchedWeb) {
        matchedWeb.push(item);
        return;
      }

      let candidate: SessionItem[] | null = null;
      for (let i = clusters.length - 1; i >= 0; i--) {
        if (
          isClusterArchived(clusters[i]) === itemArch &&
          clusters[i].some((c) => !isExplicitSubagentItem(c))
        ) {
          candidate = clusters[i];
          break;
        }
      }
      if (!candidate) {
        clusters.push([item]);
        return;
      }

      const clusterWeb = candidate.find((c) => !isExplicitSubagentItem(c) && (c.webUrl || c.webChatId));
      if (clusterWeb && (item.webUrl || item.webChatId)) {
        const sameWeb =
          (clusterWeb.webUrl && clusterWeb.webUrl === item.webUrl) ||
          (clusterWeb.webChatId && clusterWeb.webChatId === item.webChatId);
        if (sameWeb) candidate.push(item);
        else clusters.push([item]);
        return;
      }

      const clusterMaxLastSeen = Math.max(0, ...candidate.map(endMsOf));
      const realGap =
        itemCreated > 0 && clusterMaxLastSeen > 0
          ? Math.max(0, itemCreated - clusterMaxLastSeen)
          : 0;
      const withinWindow = realGap <= SESSION_MERGE_GAP_MS;

      if (withinWindow && !(hasIdentity(item) && candidate.some(hasIdentity))) {
        candidate.push(item);
      } else {
        clusters.push([item]);
      }
    };

    const findParentCluster = (pTrim: string, itemArch: boolean) => {
      const pShort = shortSid(pTrim);
      return clusters.find(
        (cl) =>
          isClusterArchived(cl) === itemArch &&
          cl.some((c) => c.sessionId === pTrim || shortSid(c.sessionId) === pShort)
      );
    };

    for (const item of asc) {
      const pTrim = isExplicitSubagentItem(item) ? item.parentSessionId?.trim() : undefined;
      const itemArch = isItemArchived(item);
      if (pTrim) {
        const hit = findParentCluster(pTrim, itemArch);
        if (hit) {
          hit.push(item);
          continue;
        }
        const pShort = shortSid(pTrim);
        if (
          list.some(
            (c) =>
              isItemArchived(c) === itemArch &&
              (c.sessionId === pTrim || shortSid(c.sessionId) === pShort)
          )
        ) {
          deferredChildren.push(item);
          continue;
        }
      } else if (isExplicitSubagentItem(item) && (item.webUrl || item.webChatId)) {
        const hitWeb = findWebMainCluster(item, itemArch);
        if (hitWeb) {
          hitWeb.push(item);
          continue;
        }
        if (
          list.some(
            (c) =>
              !isExplicitSubagentItem(c) &&
              isItemArchived(c) === itemArch &&
              ((item.webUrl && c.webUrl === item.webUrl) ||
                (item.webChatId && c.webChatId === item.webChatId))
          )
        ) {
          deferredChildren.push(item);
          continue;
        }
      }
      tryAttachToCluster(item);
    }

    let pending = deferredChildren;
    let progress = true;
    while (progress && pending.length > 0) {
      progress = false;
      const nextPending: SessionItem[] = [];
      for (const child of pending) {
        const pTrim = (child.parentSessionId ?? "").trim();
        const hit = pTrim ? findParentCluster(pTrim, isItemArchived(child)) : undefined;
        if (hit) {
          hit.push(child);
          progress = true;
        } else {
          nextPending.push(child);
        }
      }
      pending = nextPending;
    }
    for (const orphan of pending) tryAttachToCluster(orphan);

    clusters.forEach((cluster, idx) => {
      const nonExplicit = cluster.filter((c) => !isExplicitSubagentItem(c));
      const pool = nonExplicit.length > 0 ? nonExplicit : cluster;
      const anchor = pool.find(hasIdentity) ?? pool[0];
      const mainSids: string[] = nonExplicit.length > 0 ? [anchor.sessionId] : [];
      const rawSubagents: SessionItem[] = [];

      for (const c of cluster) {
        if (nonExplicit.length > 0 && c.sessionId === anchor.sessionId) continue;
        if (isExplicitSubagentItem(c)) rawSubagents.push(c);
        else mainSids.push(c.sessionId);
      }

      const sortedRawSubs = [...rawSubagents].sort((a, b) => {
        const diff = birthMsOf(a) - birthMsOf(b);
        return diff !== 0 ? diff : a.sessionId.localeCompare(b.sessionId);
      });

      const groupedSubs: Array<{ primary: SessionItem; members: SessionItem[]; role?: string }> = [];
      const roleGroupIdx = new Map<string, number>();
      for (const sa of sortedRawSubs) {
        const cleanRole = sa.agentRole?.trim() || undefined;
        const roleKey = cleanRole ? cleanRole.toLowerCase() : null;
        if (roleKey !== null && roleGroupIdx.has(roleKey)) {
          groupedSubs[roleGroupIdx.get(roleKey)!].members.push(sa);
        } else {
          if (roleKey !== null) roleGroupIdx.set(roleKey, groupedSubs.length);
          groupedSubs.push({ primary: sa, members: [sa], role: cleanRole });
        }
      }

      const subagents: SubagentMember[] = groupedSubs.map((g, sIdx) => {
        const uniq = Array.from(new Map(g.members.map((m) => [m.sessionId, m])).values());
        const births = uniq.map(birthMsOf).filter((t) => t > 0);
        const seens = uniq.map(endMsOf).filter((t) => t > 0);
        const startedAt = births.length > 0 ? Math.min(...births) : 0;
        const lastSeen = seens.length > 0 ? Math.max(...seens) : startedAt;
        const saActive = uniq.some((m) => m.active || m.status === "active");
        const saStatus = uniq.some(isItemArchived)
          ? "archived"
          : saActive
            ? "active"
            : uniq.some((m) => m.status === "dormant")
              ? "dormant"
              : "ended";
        return {
          sessionId: g.primary.sessionId,
          primarySid: g.primary.sessionId,
          sids: uniq.map((m) => m.sessionId),
          shortId: shortSid(g.primary.sessionId),
          index: sIdx + 1,
          active: saActive,
          createdAt: startedAt,
          startedAt,
          lastSeen,
          status: saStatus,
          toolCallCount: uniq.reduce((acc, m) => acc + itemExactCalls(m), 0),
          errorCount: uniq.reduce((acc, m) => acc + (m.errorCount ?? 0), 0),
          agentRole: g.role,
          colorIndex: sIdx % 6,
        };
      });

      const uniqueMainSids = Array.from(new Set(mainSids));
      const allSids = Array.from(
        new Set([...uniqueMainSids, ...subagents.flatMap((sa) => sa.sids)])
      );
      const archived = isClusterArchived(cluster);
      const active = !archived && cluster.some((c) => c.active || c.status === "active");
      const archivedAtMax = Math.max(0, ...cluster.map((c) => c.archivedAt ?? 0));
      const archivedAt = archived && archivedAtMax > 0 ? archivedAtMax : null;
      const pinned = cluster.some(isPinnedItem);
      const lifecycleStatus: SessionLifecycleStatus = archived
        ? "archived"
        : active
          ? "active"
          : cluster.some((c) => c.status === "ended") &&
              !cluster.some((c) => c.status === "dormant" || !c.status)
            ? "ended"
            : "dormant";

      const sumCalls = (ids: string[]) =>
        ids.reduce((acc, sid) => acc + (sessionById.get(sid) ? itemExactCalls(sessionById.get(sid)!) : 0), 0);
      const errorCount = allSids.reduce(
        (acc, sid) => acc + (sessionById.get(sid)?.errorCount ?? 0),
        0
      );

      const birthTimes = cluster.map(birthMsOf).filter((t) => t > 0);
      const seenTimes = cluster.map(endMsOf).filter((t) => t > 0);
      const startedAt = birthTimes.length > 0 ? Math.min(...birthTimes) : 0;
      const lastSeen = seenTimes.length > 0 ? Math.max(...seenTimes) : startedAt;

      const reversedMain = [...nonExplicit].reverse();
      const linkSource = reversedMain.find((c) => c.webUrl || c.webChatId || c.webProvider);
      const titleSource =
        reversedMain.find(hasExplicitWebTitle) ?? reversedMain.find((c) => c.webTitle?.trim());
      const firstRole = subagents.find((sa) => sa.agentRole?.trim())?.agentRole?.trim() || "子代理";
      const rawTitle =
        uniqueMainSids.length === 0
          ? `蜂巢子代理组 · ${firstRole}`
          : titleSource?.webTitle?.trim();
      const clientName =
        nonExplicit.find((c) => c.clientName?.trim() && c.clientName !== "未知")?.clientName?.trim() ??
        cluster.find((c) => c.clientName?.trim() && c.clientName !== "未知")?.clientName?.trim();

      result.push({
        id: anchor.sessionId,
        primarySid: anchor.sessionId,
        sids: allSids,
        allSids,
        mainSids: uniqueMainSids,
        subagents,
        targetId: wsKey === DEFAULT_WORKSPACE_ID ? null : wsKey,
        active,
        archived,
        archivedAt,
        pinned,
        lifecycleStatus,
        totalToolCalls: sumCalls(allSids),
        mainToolCalls: sumCalls(uniqueMainSids),
        errorCount,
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
    if (a.pinned !== b.pinned) return a.pinned ? -1 : 1;
    if (a.active !== b.active) return a.active ? -1 : 1;
    return b.lastSeen - a.lastSeen;
  });
}
