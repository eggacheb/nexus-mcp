import type {
  LogicalSession,
  SessionLifecycleStatus,
  SubagentMember,
} from "../workspace/workspaceTypes";

export type ConcurrencyPattern = "hive_parallel" | "serial_delegation" | "solo";

export interface SubagentWaveNode {
  sub: SubagentMember;
  primarySid: string;
  shortId: string;
  index: number;
  roleLabel: string;
  connectionCount: number;
  toolCallCount: number;
  errorCount: number;
  startedAt: number;
  endedAt: number;
  durationMs: number;
  offsetPct: number;
  widthPct: number;
  colorIndex: number;
  active: boolean;
  status: string;
}

export interface OrchestratorGenealogy {
  session: LogicalSession;
  primarySid: string;
  title: string;
  isOrphanGroup: boolean;
  treeStartMs: number;
  treeEndMs: number;
  spanMs: number;
  mainToolCalls: number;
  totalToolCalls: number;
  totalErrors: number;
  concurrencyMode: ConcurrencyPattern;
  subagents: SubagentWaveNode[];
}

export interface FlatSubagentEntry {
  node: SubagentWaveNode;
  orchestratorSid: string;
  orchestratorTitle: string;
  targetId: string | null;
  archived: boolean;
  lifecycleStatus: SessionLifecycleStatus;
}

function detectParallelOverlap(
  intervals: Array<{ start: number; end: number }>
): boolean {
  if (intervals.length < 2) return false;
  const sorted = [...intervals].sort((a, b) => a.start - b.start);
  let maxEndSoFar = sorted[0].end;
  let prevStart = sorted[0].start;

  for (let i = 1; i < sorted.length; i++) {
    const cur = sorted[i];
    // 区间真实重叠（预留 400ms 时钟抖动容差）或同一批爆发窗口内同时起跑
    if (cur.start + 400 < maxEndSoFar || Math.abs(cur.start - prevStart) <= 2500) {
      return true;
    }
    if (cur.end > maxEndSoFar) maxEndSoFar = cur.end;
    prevStart = cur.start;
  }
  return false;
}

export function buildOrchestratorGenealogies(
  sessions: LogicalSession[],
  resolveTitle: (s: LogicalSession) => string,
  nowMs = Date.now()
): OrchestratorGenealogy[] {
  return sessions.map((session) => {
    const title = resolveTitle(session);
    const sortedSubs = [...session.subagents].sort((a, b) => {
      const sa = a.startedAt || session.startedAt;
      const sb = b.startedAt || session.startedAt;
      return sa !== sb ? sa - sb : a.index - b.index;
    });

    const rawIntervals = sortedSubs.map((sa) => {
      const start = sa.startedAt || session.startedAt || session.lastSeen;
      const end = sa.active
        ? Math.max(start, nowMs)
        : Math.max(start, sa.lastSeen || start);
      return { sa, start, end };
    });

    const startCandidates = [
      session.startedAt,
      ...rawIntervals.map((r) => r.start),
    ].filter((t) => t > 0);
    const endCandidates = [
      session.active ? nowMs : session.lastSeen,
      ...rawIntervals.map((r) => r.end),
    ].filter((t) => t > 0);

    const treeStartMs =
      startCandidates.length > 0 ? Math.min(...startCandidates) : session.lastSeen;
    const treeEndMs =
      endCandidates.length > 0
        ? Math.max(treeStartMs, ...endCandidates)
        : treeStartMs;
    const spanMs = Math.max(0, treeEndMs - treeStartMs);
    const safeSpan = Math.max(1000, spanMs);

    const subagents: SubagentWaveNode[] = rawIntervals.map(({ sa, start, end }) => {
      const durationMs = Math.max(0, end - start);
      const rawOffset = treeStartMs > 0 ? ((start - treeStartMs) / safeSpan) * 100 : 0;
      const offsetPct = Math.min(96, Math.max(0, rawOffset));
      const rawWidth = (durationMs / safeSpan) * 100;
      const widthPct = Math.min(100 - offsetPct, Math.max(3.5, rawWidth));

      return {
        sub: sa,
        primarySid: sa.primarySid,
        shortId: sa.shortId,
        index: sa.index,
        roleLabel: sa.agentRole?.trim() || `子代理 #${sa.index}`,
        connectionCount: sa.sids.length,
        toolCallCount: sa.toolCallCount,
        errorCount: sa.errorCount,
        startedAt: start,
        endedAt: end,
        durationMs,
        offsetPct,
        widthPct,
        colorIndex: sa.colorIndex,
        active: sa.active,
        status: sa.status,
      };
    });

    let concurrencyMode: ConcurrencyPattern = "solo";
    if (subagents.length >= 2) {
      concurrencyMode = detectParallelOverlap(
        rawIntervals.map((r) => ({ start: r.start, end: r.end }))
      )
        ? "hive_parallel"
        : "serial_delegation";
    } else if (subagents.length === 1) {
      concurrencyMode = "serial_delegation";
    }

    return {
      session,
      primarySid: session.primarySid,
      title,
      isOrphanGroup: session.mainSids.length === 0,
      treeStartMs,
      treeEndMs,
      spanMs,
      mainToolCalls: session.mainToolCalls,
      totalToolCalls: session.totalToolCalls,
      totalErrors: session.errorCount,
      concurrencyMode,
      subagents,
    };
  });
}

export function flattenSubagentGenealogies(
  genealogies: OrchestratorGenealogy[]
): FlatSubagentEntry[] {
  const flat: FlatSubagentEntry[] = [];
  for (const g of genealogies) {
    for (const node of g.subagents) {
      flat.push({
        node,
        orchestratorSid: g.primarySid,
        orchestratorTitle: g.title,
        targetId: g.session.targetId,
        archived: g.session.archived,
        lifecycleStatus: g.session.lifecycleStatus,
      });
    }
  }
  return flat.sort((a, b) => b.node.startedAt - a.node.startedAt);
}
