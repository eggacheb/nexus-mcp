import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  archiveSessions,
  deleteSessionsPermanent,
  fetchHistorySessions,
  pinSessions,
  restoreSessions,
  sessionCreatedAtMs,
  type BackgroundJobItem,
  type SessionItem,
  type TargetItem,
} from "../../lib/api";
import { IconRefresh } from "../../components/Icons";
import {
  Button,
  ConfirmDialog,
  PageHead,
  Segmented,
  TabSlidePanel,
  TabSlideViewport,
  useToast,
} from "../../components/ui";
import { buildLogicalSessions, buildSubagentLookup } from "../workspace/sessionClustering";
import type { JobStreamsController } from "../workspace/useJobStreams";
import {
  HISTORY_TAB_ORDER,
  PINNED_STORAGE_KEY,
  type AgentLaneFilter,
  type ContextMenuState,
  type HistorySubTab,
  type InspectorTab,
  type LogicalSession,
  type SubagentMember,
} from "../workspace/workspaceTypes";
import { shortSid } from "../workspace/workspaceUtils";
import { HistoryAgentsPanel } from "./HistoryAgentsPanel";
import { HistoryLifecyclePanel } from "./HistoryLifecyclePanel";
import { HistoryReplayView } from "./HistoryReplayView";
import { HistorySessionsPanel } from "./HistorySessionsPanel";
import { HistoryToolsTab } from "./HistoryToolsTab";

function purgeLocalPinnedCache(sids: string[]): void {
  if (typeof window === "undefined" || sids.length === 0) return;
  try {
    const raw = window.localStorage.getItem(PINNED_STORAGE_KEY);
    if (!raw) return;
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return;
    const removeSet = new Set<string>();
    for (const sid of sids) {
      removeSet.add(sid);
      removeSet.add(shortSid(sid));
    }
    const cleaned = parsed.filter(
      (item): item is string => typeof item === "string" && !removeSet.has(item)
    );
    if (cleaned.length !== parsed.length) {
      window.localStorage.setItem(PINNED_STORAGE_KEY, JSON.stringify(cleaned));
    }
  } catch {
    // ignore localStorage access/JSON errors
  }
}

const HISTORY_TAB_LABELS: Record<HistorySubTab, string> = {
  sessions: "历史会话",
  agents: "历史总代理",
  tools: "历史工具调用",
  jobs: "任务与自动治理",
};

const HISTORY_BACK_LABELS: Record<HistorySubTab, string> = {
  sessions: "历史会话",
  agents: "总代理",
  tools: "工具调用",
  jobs: "历史任务",
};

export interface HistoryStageProps {
  initialHistoryTab: HistorySubTab;
  historyTab: HistorySubTab;
  historyNavEpoch: number;
  onSyncHistoryTab: (tab: HistorySubTab) => void;
  historyReplaySid: string | null;
  historyLane: AgentLaneFilter;
  setHistoryLane: (lane: AgentLaneFilter) => void;
  onOpenReplay: (
    sid: string,
    opts?: { lane?: AgentLaneFilter; tab?: InspectorTab; fromTab?: HistorySubTab }
  ) => void;
  onBackFromReplay: () => void;
  inspectorTab: InspectorTab;
  setInspectorTab: (tab: InspectorTab) => void;
  targets: TargetItem[];
  targetMap: Map<string, TargetItem>;
  validTargetIds: Set<string>;
  customTitles: Record<string, string>;
  pinnedSet: Set<string>;
  bgJobs: BackgroundJobItem[];
  globalRunningJobs: BackgroundJobItem[];
  longestGlobalRunningMs: number;
  nowTick: number;
  jobsFetchedAt: number;
  jobController: JobStreamsController;
  busySid: string | null;
  copiedKey: string | null;
  resolveSessionTitle: (s: LogicalSession) => string;
  resolveSessionWorkspacePath: (s: LogicalSession) => string;
  onCopyText: (text: string, msg: string, inlineKey?: string) => void;
  openRenameSession: (s: LogicalSession) => void;
  openWebLinkModal: (s: LogicalSession) => Promise<void>;
  openAnchorMenu: (
    e: React.MouseEvent<HTMLButtonElement>,
    menu: NonNullable<ContextMenuState>
  ) => void;
  onTerminateSubagent: (sa: SubagentMember, e?: React.MouseEvent) => Promise<void>;
  onReloadWorkspace: (silent?: boolean) => Promise<void>;
  onArchivedCountChange: (count: number) => void;
  refreshEpoch: number;
}

const INITIAL_HISTORY_SESSION_LIMIT = 150;
const HISTORY_SESSION_LOAD_STEP = 200;
const EMPTY_TARGET_IDS = new Set<string>();

export const HistoryStage = React.memo(function HistoryStage(props: HistoryStageProps) {
  const {
    initialHistoryTab, historyTab, historyNavEpoch, onSyncHistoryTab,
    historyReplaySid, historyLane, setHistoryLane,
    onOpenReplay, onBackFromReplay, inspectorTab, setInspectorTab,
    targets, targetMap, validTargetIds, customTitles, pinnedSet,
    bgJobs, globalRunningJobs, longestGlobalRunningMs, nowTick, jobsFetchedAt,
    jobController, busySid, copiedKey, resolveSessionTitle, resolveSessionWorkspacePath,
    onCopyText, openRenameSession, openWebLinkModal, openAnchorMenu, onTerminateSubagent,
    onReloadWorkspace, onArchivedCountChange, refreshEpoch,
  } = props;

  const toast = useToast();
  const [activeTab, setActiveTab] = useState<HistorySubTab>(initialHistoryTab);
  const lastNavEpochRef = useRef(historyNavEpoch);
  const [visitedTabs, setVisitedTabs] = useState<Record<HistorySubTab, boolean>>(() => ({
    sessions: initialHistoryTab === "sessions",
    agents: initialHistoryTab === "agents",
    tools: initialHistoryTab === "tools",
    jobs: initialHistoryTab === "jobs",
  }));

  useEffect(() => {
    if (historyNavEpoch === lastNavEpochRef.current) return;
    lastNavEpochRef.current = historyNavEpoch;
    setActiveTab(historyTab);
    setVisitedTabs((prev) => (prev[historyTab] ? prev : { ...prev, [historyTab]: true }));
  }, [historyTab, historyNavEpoch]);

  useEffect(() => {
    if (historyReplaySid) return;
    onSyncHistoryTab(activeTab);
    if (typeof window !== "undefined") {
      const curPath = window.location.pathname;
      const isHistoryListPath =
        curPath === "/history" ||
        curPath === "/history/sessions" ||
        curPath === "/history/agents" ||
        curPath === "/history/tools" ||
        curPath === "/history/jobs";
      const targetUrl = `/history#${activeTab}`;
      const curFull = `${curPath}${window.location.search}${window.location.hash}`;
      if (isHistoryListPath && curFull !== targetUrl) {
        window.history.replaceState(null, "", targetUrl);
      }
    }
    document.title = `${HISTORY_TAB_LABELS[activeTab]} · 历史归档 · Nexus`;
  }, [activeTab, historyReplaySid, onSyncHistoryTab]);

  const handleSelectTab = useCallback((next: HistorySubTab) => {
    setActiveTab((cur) => (cur === next ? cur : next));
    setVisitedTabs((prev) => (prev[next] ? prev : { ...prev, [next]: true }));
  }, []);
  const [rawHistorySessions, setRawHistorySessions] = useState<SessionItem[]>([]);
  const [hasMoreFromServer, setHasMoreFromServer] = useState(false);
  const [sessionLimit, setSessionLimit] = useState(INITIAL_HISTORY_SESSION_LIMIT);
  const [loadingHistory, setLoadingHistory] = useState(true);
  const [loadingMoreSessions, setLoadingMoreSessions] = useState(false);
  const [mutatingSid, setMutatingSid] = useState<string | null>(null);
  const [confirmDeleteTarget, setConfirmDeleteTarget] = useState<LogicalSession | null>(null);
  const [purgedLocalPinKeys, setPurgedLocalPinKeys] = useState<Set<string>>(() => new Set());
  const firstSeenRef = useRef<Map<string, number>>(new Map());
  const sessionLimitRef = useRef(sessionLimit);
  sessionLimitRef.current = sessionLimit;

  const effectivePinnedSet = useMemo(() => {
    if (purgedLocalPinKeys.size === 0) return pinnedSet;
    const next = new Set<string>();
    for (const id of pinnedSet) {
      if (!purgedLocalPinKeys.has(id) && !purgedLocalPinKeys.has(shortSid(id))) {
        next.add(id);
      }
    }
    return next;
  }, [pinnedSet, purgedLocalPinKeys]);

  const loadHistory = useCallback(
    async (silent = false, overrideLimit?: number) => {
      const targetLimit = overrideLimit ?? sessionLimitRef.current;
      if (!silent) setLoadingHistory(true);
      try {
        // 并发拉取常规列表与已归档列表（按 archived_at 倒序），避免活跃/休眠大簇占满 limit 截断刚归档会话
        const [allRes, archRes] = await Promise.all([
          fetchHistorySessions({ limit: targetLimit }),
          fetchHistorySessions({ state: "archived", limit: targetLimit }),
        ]);
        const allList = Array.isArray(allRes?.sessions) ? allRes.sessions : [];
        const archList = Array.isArray(archRes?.sessions) ? archRes.sessions : [];
        const merged = new Map<string, SessionItem>();
        for (const item of allList) merged.set(item.sessionId, item);
        for (const item of archList) merged.set(item.sessionId, item);
        setRawHistorySessions(Array.from(merged.values()));
        setHasMoreFromServer(
          (allList.length >= targetLimit || archList.length >= targetLimit) && targetLimit < 1200
        );
      } catch (err) {
        if (!silent) toast((err as Error).message, "error");
      } finally {
        if (!silent) setLoadingHistory(false);
      }
    },
    [toast]
  );

  const hasMoreServerSessions = hasMoreFromServer;

  const handleLoadMoreServerSessions = useCallback(async () => {
    if (loadingMoreSessions) return;
    const nextLimit = Math.min(1200, sessionLimitRef.current + HISTORY_SESSION_LOAD_STEP);
    setSessionLimit(nextLimit);
    sessionLimitRef.current = nextLimit;
    setLoadingMoreSessions(true);
    try {
      await loadHistory(true, nextLimit);
    } finally {
      setLoadingMoreSessions(false);
    }
  }, [loadHistory, loadingMoreSessions]);

  useEffect(() => {
    void loadHistory(refreshEpoch > 0);
  }, [loadHistory, refreshEpoch]);

  const logicalHistory = useMemo(() => {
    const map = firstSeenRef.current;
    for (const s of rawHistorySessions) {
      const ts = sessionCreatedAtMs(s);
      if (ts > 0) {
        const prev = map.get(s.sessionId);
        if (!prev || ts < prev) map.set(s.sessionId, ts);
      }
    }
    return buildLogicalSessions(
      rawHistorySessions,
      EMPTY_TARGET_IDS,
      customTitles,
      effectivePinnedSet,
      map,
      { preserveHistoricalTargets: true }
    );
  }, [rawHistorySessions, customTitles, effectivePinnedSet]);

  const archivedLogicalCount = useMemo(
    () => logicalHistory.filter((s) => s.archived).length,
    [logicalHistory]
  );

  useEffect(() => {
    onArchivedCountChange(archivedLogicalCount);
  }, [archivedLogicalCount, onArchivedCountChange]);

  const historySubagentLookup = useMemo(
    () => buildSubagentLookup(logicalHistory),
    [logicalHistory]
  );

  const syncAll = useCallback(async () => {
    await Promise.all([loadHistory(true), onReloadWorkspace(true)]);
  }, [loadHistory, onReloadWorkspace]);

  const handleTogglePin = useCallback(
    (s: LogicalSession) => {
      const next = !s.pinned;
      if (!next) {
        purgeLocalPinnedCache(s.allSids);
        setPurgedLocalPinKeys((prev) => {
          const updated = new Set(prev);
          for (const sid of s.allSids) {
            updated.add(sid);
            updated.add(shortSid(sid));
          }
          return updated;
        });
      } else {
        setPurgedLocalPinKeys((prev) => {
          if (prev.size === 0) return prev;
          const updated = new Set(prev);
          for (const sid of s.allSids) {
            updated.delete(sid);
            updated.delete(shortSid(sid));
          }
          return updated;
        });
      }
      void pinSessions(s.allSids, next)
        .then(async () => {
          toast(next ? "已置顶历史会话" : "已取消置顶", "info");
          await syncAll();
        })
        .catch((err: unknown) => toast((err as Error).message, "error"));
    },
    [syncAll, toast]
  );

  const handleArchive = useCallback(
    async (s: LogicalSession) => {
      setMutatingSid(s.id);
      try {
        await archiveSessions(s.allSids, true);
        toast("已归档会话", "success");
        await syncAll();
      } catch (err) {
        toast((err as Error).message, "error");
      } finally {
        setMutatingSid(null);
      }
    },
    [syncAll, toast]
  );

  const handleRestore = useCallback(
    async (s: LogicalSession) => {
      setMutatingSid(s.id);
      try {
        await restoreSessions(s.allSids);
        toast("已恢复到工作区侧栏", "success");
        await syncAll();
      } catch (err) {
        toast((err as Error).message, "error");
      } finally {
        setMutatingSid(null);
      }
    },
    [syncAll, toast]
  );

  const handleConfirmDelete = async () => {
    if (!confirmDeleteTarget) return;
    const target = confirmDeleteTarget;
    setConfirmDeleteTarget(null);
    setMutatingSid(target.id);
    try {
      purgeLocalPinnedCache(target.allSids);
      await deleteSessionsPermanent(target.allSids, true);
      toast("已彻底删除历史会话记录", "success");
      if (
        historyReplaySid &&
        (target.allSids.includes(historyReplaySid) ||
          target.allSids.some((sid) => shortSid(sid) === shortSid(historyReplaySid)))
      ) {
        onBackFromReplay();
      }
      await syncAll();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setMutatingSid(null);
    }
  };

  const deleteDialog = (
    <ConfirmDialog
      open={Boolean(confirmDeleteTarget)}
      danger
      title="彻底删除历史会话"
      message={
        confirmDeleteTarget
          ? `确定从 SQLite 历史库中彻底删除会话「${resolveSessionTitle(confirmDeleteTarget)}」及其关联子代理与工具调用记录吗？此操作不可撤销。`
          : ""
      }
      confirmLabel="彻底删除"
      onConfirm={() => void handleConfirmDelete()}
      onCancel={() => setConfirmDeleteTarget(null)}
    />
  );

  const handleChangeReplayLane = useCallback(
    (lane: AgentLaneFilter, canonicalSid?: string) => {
      if (canonicalSid && canonicalSid !== historyReplaySid) {
        onOpenReplay(canonicalSid, { lane, tab: inspectorTab });
      } else {
        setHistoryLane(lane);
      }
    },
    [historyReplaySid, inspectorTab, onOpenReplay, setHistoryLane]
  );

  const handleRestoreFromReplay = useCallback(
    (s: LogicalSession) => {
      void handleRestore(s);
    },
    [handleRestore]
  );

  const backLabel = HISTORY_BACK_LABELS[activeTab] ?? "历史归档";

  return (
    <>
      {historyReplaySid && (
        <HistoryReplayView
          historyReplaySid={historyReplaySid}
          historyLane={historyLane}
          onChangeReplayLane={handleChangeReplayLane}
          logicalHistory={logicalHistory}
          loadingHistory={loadingHistory}
          validTargetIds={validTargetIds}
          customTitles={customTitles}
          pinnedSet={effectivePinnedSet}
          inspectorTab={inspectorTab}
          setInspectorTab={setInspectorTab}
          targetMap={targetMap}
          bgJobs={bgJobs}
          globalRunningJobs={globalRunningJobs}
          longestGlobalRunningMs={longestGlobalRunningMs}
          nowTick={globalRunningJobs.length > 0 ? nowTick : 0}
          jobsFetchedAt={jobsFetchedAt}
          subagentLookup={historySubagentLookup}
          jobController={jobController}
          busySid={mutatingSid || busySid}
          copiedKey={copiedKey}
          resolveSessionTitle={resolveSessionTitle}
          resolveSessionWorkspacePath={resolveSessionWorkspacePath}
          onCopyText={onCopyText}
          openRenameSession={openRenameSession}
          openWebLinkModal={openWebLinkModal}
          openAnchorMenu={openAnchorMenu}
          onTerminateSubagent={onTerminateSubagent}
          onBackFromReplay={onBackFromReplay}
          backToHistoryLabel={backLabel}
          onRestoreSession={handleRestoreFromReplay}
          onRequestDeleteSession={setConfirmDeleteTarget}
        />
      )}

      <div
        className="st-page-container"
        style={historyReplaySid ? { display: "none" } : undefined}
        aria-hidden={Boolean(historyReplaySid)}
      >
        <PageHead
          meta={
            <Segmented
              equalWidth
              value={activeTab}
              onChange={(v) => handleSelectTab(v as HistorySubTab)}
              options={[
                { value: "sessions", label: "会话" },
                { value: "agents", label: "总代理" },
                { value: "tools", label: "工具调用" },
                { value: "jobs", label: "任务" },
              ]}
            />
          }
          actions={
            <Button
              size="sm"
              variant="ghost"
              title="刷新"
              aria-label="刷新"
              disabled={loadingHistory}
              onClick={() => void loadHistory(false)}
            >
              <IconRefresh size={14} className={loadingHistory ? "is-spinning" : ""} />
            </Button>
          }
        />

        <TabSlideViewport activeKey={activeTab} order={HISTORY_TAB_ORDER}>
          {(visitedTabs.sessions || activeTab === "sessions") && (
            <TabSlidePanel tabKey="sessions">
              <div className="st-stage-body">
                <HistorySessionsPanel
                  sessions={logicalHistory}
                  loading={loadingHistory}
                  hasMoreServer={hasMoreServerSessions}
                  loadingMoreServer={loadingMoreSessions}
                  onLoadMoreServer={() => void handleLoadMoreServerSessions()}
                  targets={targets}
                  targetMap={targetMap}
                  busySid={mutatingSid || busySid}
                  resolveSessionTitle={resolveSessionTitle}
                  isSessionPinned={(s) => s.pinned}
                  onTogglePin={handleTogglePin}
                  onOpenReplay={(sid, lane) =>
                    onOpenReplay(sid, { lane: lane ?? "ALL", fromTab: "sessions" })
                  }
                  onArchiveSession={handleArchive}
                  onRestoreSession={handleRestore}
                  onRequestPermanentDelete={setConfirmDeleteTarget}
                />
              </div>
            </TabSlidePanel>
          )}

          {(visitedTabs.agents || activeTab === "agents") && (
            <TabSlidePanel tabKey="agents">
              <div className="st-stage-body">
                <HistoryAgentsPanel
                  sessions={logicalHistory}
                  loading={loadingHistory}
                  hasMoreServer={hasMoreServerSessions}
                  loadingMoreServer={loadingMoreSessions}
                  onLoadMoreServer={() => void handleLoadMoreServerSessions()}
                  targetMap={targetMap}
                  resolveSessionTitle={resolveSessionTitle}
                  onOpenReplay={(sid, lane) =>
                    onOpenReplay(sid, { lane: lane ?? "ALL", fromTab: "agents" })
                  }
                />
              </div>
            </TabSlidePanel>
          )}

          {(visitedTabs.tools || activeTab === "tools") && (
            <TabSlidePanel tabKey="tools">
              <div className="st-stage-body">
                <HistoryToolsTab
                  sessions={logicalHistory}
                  targets={targets}
                  targetMap={targetMap}
                  copiedKey={copiedKey}
                  onCopyText={onCopyText}
                  onJumpToReplay={(sid, lane) => onOpenReplay(sid, { lane, fromTab: "tools" })}
                />
              </div>
            </TabSlidePanel>
          )}

          {(visitedTabs.jobs || activeTab === "jobs") && (
            <TabSlidePanel tabKey="jobs">
              <div className="st-stage-body">
                <HistoryLifecyclePanel
                  bgJobs={bgJobs}
                  sessions={logicalHistory}
                  jobController={jobController}
                  nowTick={!historyReplaySid && activeTab === "jobs" ? nowTick : 0}
                  jobsFetchedAt={jobsFetchedAt}
                  resolveSessionTitle={resolveSessionTitle}
                  onOpenReplay={(sid, lane) =>
                    onOpenReplay(sid, { lane: lane ?? "ALL", fromTab: "jobs" })
                  }
                  onAfterLifecycleMutate={() => void syncAll()}
                />
              </div>
            </TabSlidePanel>
          )}
        </TabSlideViewport>
      </div>

      {deleteDialog}
    </>
  );
});
