import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  apiGet,
  fetchHistorySessions,
  sessionCreatedAtMs,
  type BackgroundJobItem,
  type SessionItem,
  type TargetItem,
  type ToolCallRecord,
} from "../../lib/api";
import { IconArrowLeft, IconHistory } from "../../components/Icons";
import { Button, Card, EmptyState } from "../../components/ui";
import { SessionInspector } from "../inspector/SessionInspector";
import {
  buildLogicalSessions,
  buildSubagentLookup,
  type SubagentLookupMap,
} from "../workspace/sessionClustering";
import type { JobStreamsController } from "../workspace/useJobStreams";
import type {
  AgentLaneFilter,
  ContextMenuState,
  InspectorTab,
  JobsScopeMode,
  LogicalSession,
  SubagentMember,
} from "../workspace/workspaceTypes";
import { shortSid } from "../workspace/workspaceUtils";

export interface HistoryReplayViewProps {
  historyReplaySid: string;
  historyLane: AgentLaneFilter;
  onChangeReplayLane: (lane: AgentLaneFilter, canonicalSid?: string) => void;
  logicalHistory: LogicalSession[];
  loadingHistory: boolean;
  validTargetIds: Set<string>;
  customTitles: Record<string, string>;
  pinnedSet: Set<string>;
  inspectorTab: InspectorTab;
  setInspectorTab: (tab: InspectorTab) => void;
  targetMap: Map<string, TargetItem>;
  bgJobs: BackgroundJobItem[];
  globalRunningJobs: BackgroundJobItem[];
  longestGlobalRunningMs: number;
  nowTick: number;
  jobsFetchedAt: number;
  subagentLookup: SubagentLookupMap;
  jobController: JobStreamsController;
  busySid: string | null;
  copiedKey: string | null;
  resolveSessionTitle: (s: LogicalSession) => string;
  resolveSessionWorkspacePath: (s: LogicalSession) => string;
  onCopyText: (text: string, msg: string, inlineKey?: string) => void;
  openRenameSession: (s: LogicalSession) => void;
  openWebLinkModal: (s: LogicalSession) => Promise<void>;
  openAnchorMenu: (e: React.MouseEvent<HTMLButtonElement>, menu: NonNullable<ContextMenuState>) => void;
  onTerminateSubagent: (sa: SubagentMember, e?: React.MouseEvent) => Promise<void>;
  onBackFromReplay: () => void;
  backToHistoryLabel?: string;
  onRestoreSession: (s: LogicalSession) => void;
  onRequestDeleteSession: (s: LogicalSession) => void;
}

function clusterContainsSid(s: LogicalSession, target: string): boolean {
  const tShort = shortSid(target);
  return (
    s.id === target ||
    shortSid(s.id) === tShort ||
    s.allSids.some((sid) => sid === target || shortSid(sid) === tShort)
  );
}

function mergeCrossArchiveClusters(
  base: LogicalSession,
  extra: LogicalSession,
  laneSid: string
): LogicalSession {
  const seenSubKeys = new Set(base.subagents.map((sa) => sa.primarySid));
  const mergedSubs: SubagentMember[] = [...base.subagents];

  for (const sa of extra.subagents) {
    if (!seenSubKeys.has(sa.primarySid)) {
      seenSubKeys.add(sa.primarySid);
      const nextIdx = mergedSubs.length + 1;
      mergedSubs.push({ ...sa, index: nextIdx, colorIndex: (nextIdx - 1) % 6 });
    }
  }

  const lShort = shortSid(laneSid);
  const laneInSubs = mergedSubs.some((sa) =>
    sa.sids.some((sid) => sid === laneSid || shortSid(sid) === lShort)
  );
  if (!laneInSubs && extra.subagents.length === 0) {
    const nextIdx = mergedSubs.length + 1;
    mergedSubs.push({
      sessionId: extra.primarySid,
      primarySid: extra.primarySid,
      sids: extra.allSids,
      shortId: shortSid(extra.primarySid),
      index: nextIdx,
      active: extra.active,
      createdAt: extra.startedAt,
      startedAt: extra.startedAt,
      lastSeen: extra.lastSeen,
      status: extra.lifecycleStatus,
      toolCallCount: extra.totalToolCalls,
      runningCalls: 0,
      errorCount: extra.errorCount,
      agentRole: extra.rawTitle,
      colorIndex: (nextIdx - 1) % 6,
    });
  }

  const mergedAllSids = Array.from(new Set([...base.allSids, ...extra.allSids]));
  const subSidSet = new Set(mergedSubs.flatMap((sa) => sa.sids));
  const mergedMainSids = Array.from(
    new Set([...base.mainSids, ...extra.mainSids].filter((sid) => !subSidSet.has(sid)))
  );

  return {
    ...base,
    sids: mergedAllSids,
    allSids: mergedAllSids,
    mainSids: mergedMainSids,
    subagents: mergedSubs,
    totalToolCalls: base.totalToolCalls + extra.totalToolCalls,
    errorCount: base.errorCount + extra.errorCount,
  };
}

function mergeToolCallsById(existing: ToolCallRecord[], incoming: ToolCallRecord[]): ToolCallRecord[] {
  const byId = new Map<string, ToolCallRecord>();
  for (const c of existing) byId.set(c.id, c);
  for (const c of incoming) byId.set(c.id, c);
  return Array.from(byId.values()).sort((a, b) =>
    a.startedAt !== b.startedAt ? a.startedAt - b.startedAt : (a.seq ?? 0) - (b.seq ?? 0)
  );
}

const EMPTY_TARGET_IDS = new Set<string>();
const EMPTY_JOBS: BackgroundJobItem[] = [];
const NOOP_MOUSE_ENGAGED = () => undefined;

export const HistoryReplayView = React.memo(function HistoryReplayView(props: HistoryReplayViewProps) {
  const {
    historyReplaySid, historyLane, onChangeReplayLane, logicalHistory, loadingHistory,
    customTitles, pinnedSet, inspectorTab, setInspectorTab,
    targetMap, bgJobs, nowTick, jobsFetchedAt,
    subagentLookup, jobController, busySid, copiedKey, resolveSessionTitle,
    resolveSessionWorkspacePath, onCopyText, openRenameSession, openWebLinkModal,
    openAnchorMenu, onTerminateSubagent, onBackFromReplay, backToHistoryLabel, onRestoreSession, onRequestDeleteSession,
  } = props;

  const [replayJobsScope, setReplayJobsScope] = useState<JobsScopeMode>("session");
  const [replayCalls, setReplayCalls] = useState<ToolCallRecord[]>([]);
  const [replayLogs, setReplayLogs] = useState("");
  const [replayBusy, setReplayBusy] = useState(false);
  const [loadedClusterKey, setLoadedClusterKey] = useState("");
  const [fallbackRawSessions, setFallbackRawSessions] = useState<SessionItem[]>([]);
  const [fallbackLoading, setFallbackLoading] = useState(false);
  const triedFallbackRef = useRef<Set<string>>(new Set());
  const fallbackFirstSeenRef = useRef<Map<string, number>>(new Map());
  const toppedUpLanesRef = useRef<Set<string>>(new Set());

  // 1. 超 800 条旧历史记录定向兜底补查
  useEffect(() => {
    if (loadingHistory) return;
    const queries: string[] = [];
    if (
      historyReplaySid &&
      !logicalHistory.some((s) => clusterContainsSid(s, historyReplaySid)) &&
      !triedFallbackRef.current.has(historyReplaySid)
    ) {
      queries.push(historyReplaySid);
    }
    if (
      historyLane &&
      historyLane !== "ALL" &&
      historyLane !== "MAIN" &&
      !logicalHistory.some((s) => clusterContainsSid(s, historyLane)) &&
      !triedFallbackRef.current.has(historyLane) &&
      !queries.includes(historyLane)
    ) {
      queries.push(historyLane);
    }
    if (queries.length === 0) return;

    for (const q of queries) triedFallbackRef.current.add(q);
    let cancelled = false;
    setFallbackLoading(true);

    void Promise.all(
      queries.map((q) =>
        fetchHistorySessions({ q, limit: 200 }).catch(() => ({ sessions: [] as SessionItem[] }))
      )
    )
      .then((results) => {
        if (cancelled) return;
        const incoming = results.flatMap((r) => r.sessions ?? []);
        if (incoming.length > 0) {
          setFallbackRawSessions((prev) => {
            const byId = new Map(prev.map((s) => [s.sessionId, s]));
            for (const item of incoming) byId.set(item.sessionId, item);
            return Array.from(byId.values());
          });
        }
      })
      .finally(() => {
        if (!cancelled) setFallbackLoading(false);
      });

    return () => {
      cancelled = true;
    };
  }, [loadingHistory, historyReplaySid, historyLane, logicalHistory]);

  const combinedLogicalHistory = useMemo(() => {
    if (fallbackRawSessions.length === 0) return logicalHistory;
    const seenMap = fallbackFirstSeenRef.current;
    for (const s of fallbackRawSessions) {
      const ts = sessionCreatedAtMs(s);
      if (ts > 0) {
        const prev = seenMap.get(s.sessionId);
        if (!prev || ts < prev) seenMap.set(s.sessionId, ts);
      }
    }
    const extraClusters = buildLogicalSessions(
      fallbackRawSessions,
      EMPTY_TARGET_IDS,
      customTitles,
      pinnedSet,
      seenMap,
      { preserveHistoricalTargets: true }
    );
    const existingIds = new Set(logicalHistory.map((s) => s.id));
    return [...logicalHistory, ...extraClusters.filter((cl) => !existingIds.has(cl.id))];
  }, [logicalHistory, fallbackRawSessions, customTitles, pinnedSet]);

  // 2. 主簇反查 + 跨归档边界泳道簇合并
  const replayMatch = useMemo(() => {
    const reqShort = shortSid(historyReplaySid);
    let primary: LogicalSession | null = null;
    let inferredSubSid: string | null = null;

    for (const s of combinedLogicalHistory) {
      if (s.id === historyReplaySid || shortSid(s.id) === reqShort) {
        primary = s;
        break;
      }
      if (s.mainSids.some((sid) => sid === historyReplaySid || shortSid(sid) === reqShort)) {
        primary = s;
        break;
      }
      const matchedSub = s.subagents.find((sa) =>
        sa.sids.some((sid) => sid === historyReplaySid || shortSid(sid) === reqShort)
      );
      if (matchedSub) {
        primary = s;
        inferredSubSid = matchedSub.primarySid;
        break;
      }
    }

    const specificLane =
      historyLane && historyLane !== "ALL" && historyLane !== "MAIN" ? historyLane : null;
    if (specificLane) {
      const primaryHasLane = primary ? clusterContainsSid(primary, specificLane) : false;
      if (!primaryHasLane) {
        const laneCluster =
          combinedLogicalHistory.find((s) => clusterContainsSid(s, specificLane)) ?? null;
        if (primary && laneCluster && laneCluster.id !== primary.id) {
          return {
            session: mergeCrossArchiveClusters(primary, laneCluster, specificLane),
            inferredSubSid,
          };
        }
        if (!primary && laneCluster) {
          const lShort = shortSid(specificLane);
          const subHit = laneCluster.subagents.find((sa) =>
            sa.sids.some((sid) => sid === specificLane || shortSid(sid) === lShort)
          );
          return { session: laneCluster, inferredSubSid: subHit ? subHit.primarySid : null };
        }
      }
    }

    return primary ? { session: primary, inferredSubSid } : null;
  }, [historyReplaySid, historyLane, combinedLogicalHistory]);

  const replaySession = replayMatch?.session ?? null;

  // 3. 以 URL historyLane (+ 无显式 ?lane= 时子代理入口推导) 为唯一真相源计算 effectiveLane
  const effectiveLane: AgentLaneFilter = useMemo(() => {
    if (!replaySession) return "ALL";
    const hasExplicitUrlLane =
      typeof window !== "undefined" && new URLSearchParams(window.location.search).has("lane");
    const desired =
      historyLane && historyLane !== "ALL"
        ? historyLane
        : hasExplicitUrlLane
          ? "ALL"
          : (replayMatch?.inferredSubSid ?? "ALL");
    if (desired === "ALL") return "ALL";
    if (desired === "MAIN") return replaySession.mainSids.length > 0 ? "MAIN" : "ALL";

    const dShort = shortSid(desired);
    const matchedSub = replaySession.subagents.find(
      (sa) =>
        sa.sessionId === desired ||
        sa.primarySid === desired ||
        sa.sids.some((sid) => sid === desired || shortSid(sid) === dShort)
    );
    return matchedSub ? matchedSub.sessionId : "ALL";
  }, [replaySession, historyLane, replayMatch?.inferredSubSid]);

  const handleSetAgentFilter = useCallback<React.Dispatch<React.SetStateAction<AgentLaneFilter>>>(
    (updater) => {
      const next = typeof updater === "function" ? updater(effectiveLane) : updater;
      if (next !== effectiveLane) {
        onChangeReplayLane(next, replaySession?.id);
      }
    },
    [effectiveLane, onChangeReplayLane, replaySession?.id]
  );

  const effectiveSubagentLookup = useMemo(() => {
    if (!replaySession) return subagentLookup;
    return buildSubagentLookup([...combinedLogicalHistory, replaySession]);
  }, [replaySession, combinedLogicalHistory, subagentLookup]);

  const replaySidsKey = replaySession ? replaySession.allSids.join(",") : "";

  const replaySeqRef = useRef(0);

  const loadReplayData = useCallback(async (sidsCsv: string) => {
    if (!sidsCsv) return;
    const seq = ++replaySeqRef.current;
    setReplayBusy(true);
    try {
      const encoded = encodeURIComponent(sidsCsv);
      const [callsRes, logsRes] = await Promise.all([
        apiGet<{ calls?: ToolCallRecord[] }>(`/api/tool-calls?limit=2000&sids=${encoded}`).catch(
          () => ({ calls: [] })
        ),
        apiGet<{ lines?: string[] }>(`/api/logs?limit=1000&sids=${encoded}`).catch(
          (): { lines?: string[] } => ({ lines: [] })
        ),
      ]);
      if (seq !== replaySeqRef.current) return;
      setReplayCalls(callsRes.calls ?? []);
      setReplayLogs(Array.isArray(logsRes.lines) ? logsRes.lines.join("\n") : "");
      setLoadedClusterKey(sidsCsv);
    } finally {
      if (seq === replaySeqRef.current) {
        setReplayBusy(false);
      }
    }
  }, []);

  useEffect(() => {
    toppedUpLanesRef.current.clear();
    if (!replaySidsKey) return;
    void loadReplayData(replaySidsKey);
  }, [replaySidsKey, loadReplayData]);

  // 4. 大蜂巢单泳道补齐拉取：已加载条数少于该泳道 toolCallCount 时自动按泳道 sids 补查合并
  useEffect(() => {
    if (
      !replaySession ||
      replayBusy ||
      loadedClusterKey !== replaySidsKey ||
      effectiveLane === "ALL"
    ) {
      return;
    }

    let laneSids: string[] = [];
    let expectedCount = 0;
    if (effectiveLane === "MAIN") {
      laneSids = replaySession.mainSids;
      expectedCount = replaySession.mainToolCalls;
    } else {
      const sa = replaySession.subagents.find((x) => x.sessionId === effectiveLane);
      if (sa) {
        laneSids = sa.sids;
        expectedCount = sa.toolCallCount;
      }
    }
    if (laneSids.length === 0 || expectedCount <= 0) return;

    const fullSet = new Set(laneSids);
    const shortSet = new Set(laneSids.map(shortSid));
    const loadedLaneCount = replayCalls.filter(
      (c) =>
        fullSet.has(c.sessionId) ||
        fullSet.has(c.sid) ||
        shortSet.has(shortSid(c.sessionId)) ||
        shortSet.has(shortSid(c.sid))
    ).length;

    const topUpKey = `${replaySidsKey}::${laneSids.join(",")}`;
    if (loadedLaneCount >= expectedCount || toppedUpLanesRef.current.has(topUpKey)) return;
    toppedUpLanesRef.current.add(topUpKey);

    let cancelled = false;
    const encodedLane = encodeURIComponent(laneSids.join(","));
    void apiGet<{ calls?: ToolCallRecord[] }>(`/api/tool-calls?limit=2000&sids=${encodedLane}`)
      .then((res) => {
        if (cancelled || !res.calls || res.calls.length === 0) return;
        setReplayCalls((prev) => mergeToolCallsById(prev, res.calls!));
      })
      .catch(() => undefined);

    return () => {
      cancelled = true;
    };
  }, [replaySession, replayBusy, loadedClusterKey, replaySidsKey, effectiveLane, replayCalls]);

  const replayAllJobs = useMemo(() => {
    if (!replaySession || bgJobs.length === 0) return EMPTY_JOBS;
    const sidSet = new Set(replaySession.allSids);
    const shortSet = new Set(replaySession.allSids.map(shortSid));
    const matched = bgJobs.filter(
      (j) => Boolean(j.sessionId) && (sidSet.has(j.sessionId!) || shortSet.has(shortSid(j.sessionId!)))
    );
    return matched.length > 0 ? matched : EMPTY_JOBS;
  }, [replaySession, bgJobs]);

  const replayRunningJobs = useMemo(() => {
    if (replayAllJobs.length === 0) return EMPTY_JOBS;
    const running = replayAllJobs.filter((j) => j.status === "running");
    return running.length > 0 ? running : EMPTY_JOBS;
  }, [replayAllJobs]);

  const handleJumpToRunningJobs = useCallback(() => {
    setInspectorTab("jobs");
  }, [setInspectorTab]);

  const handleRefreshInspector = useCallback(() => {
    toppedUpLanesRef.current.clear();
    void loadReplayData(replaySidsKey);
  }, [loadReplayData, replaySidsKey]);

  const handleRestoreCurrent = useCallback(() => {
    if (replaySession) onRestoreSession(replaySession);
  }, [onRestoreSession, replaySession]);

  const handleDeleteCurrent = useCallback(() => {
    if (replaySession) onRequestDeleteSession(replaySession);
  }, [onRequestDeleteSession, replaySession]);

  if ((loadingHistory || fallbackLoading) && !replaySession) {
    return (
      <Card>
        <div className="hist-loading-hint nx-muted">正在检索并加载历史回放轨迹…</div>
      </Card>
    );
  }

  if (!replaySession) {
    return (
      <Card noPad>
        <EmptyState
          icon={<IconHistory size={20} />}
          title="未找到该历史会话记录"
          desc={`会话 #${shortSid(historyReplaySid)} 可能已被彻底删除或超出保留周期。`}
          action={
            <Button size="sm" onClick={onBackFromReplay}>
              <IconArrowLeft size={14} />
              返回{backToHistoryLabel || "历史归档"}
            </Button>
          }
        />
      </Card>
    );
  }

  const replayProject = replaySession.targetId ? (targetMap.get(replaySession.targetId) ?? null) : null;
  const hasLiveReplayJobs = replayRunningJobs.length > 0;

  return (
    <SessionInspector
      selectedSession={replaySession}
      selectedWorkspaceProject={replayProject}
      inspectorTab={inspectorTab}
      setInspectorTab={setInspectorTab}
      jobsScope={replayJobsScope}
      setJobsScope={setReplayJobsScope}
      effectiveAgentFilter={effectiveLane}
      setAgentFilter={handleSetAgentFilter}
      toolCalls={replayCalls}
      logsText={replayLogs}
      logBusy={replayBusy}
      busySid={busySid}
      bgJobs={replayAllJobs}
      globalRunningJobs={EMPTY_JOBS}
      sessionAllJobs={replayAllJobs}
      sessionRunningJobs={replayRunningJobs}
      longestGlobalRunningMs={0}
      nowTick={hasLiveReplayJobs ? nowTick : 0}
      jobsFetchedAt={hasLiveReplayJobs ? jobsFetchedAt : 0}
      subagentLookup={effectiveSubagentLookup}
      jobController={jobController}
      copiedKey={copiedKey}
      resolveSessionTitle={resolveSessionTitle}
      resolveSessionWorkspacePath={resolveSessionWorkspacePath}
      onCopyText={onCopyText}
      openRenameSession={openRenameSession}
      openWebLinkModal={openWebLinkModal}
      openAnchorMenu={openAnchorMenu}
      jumpToRunningJobs={handleJumpToRunningJobs}
      onTerminateSubagent={onTerminateSubagent}
      onRefreshInspector={handleRefreshInspector}
      onMouseEngagedChange={NOOP_MOUSE_ENGAGED}
      replayMode
      onBackToHistory={onBackFromReplay}
      backToHistoryLabel={backToHistoryLabel}
      onRestoreSession={handleRestoreCurrent}
      onDeletePermanent={handleDeleteCurrent}
    />
  );
});
