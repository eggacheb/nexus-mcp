import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  archiveSessions,
  deleteSessionsPermanent,
  fetchHistorySessions,
  formatByteSize,
  pinSessions,
  pruneHistory,
  restoreSessions,
  sessionCreatedAtMs,
  type BackgroundJobItem,
  type SessionItem,
  type TargetItem,
} from "../../lib/api";
import { IconDatabase, IconRefresh } from "../../components/Icons";
import {
  Button,
  ConfirmDialog,
  PageHead,
  Segmented,
  TabStage,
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

export interface HistoryStageProps {
  historyTab: HistorySubTab;
  setHistoryTab: (tab: HistorySubTab) => void;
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

export function HistoryStage(props: HistoryStageProps) {
  const {
    historyTab, setHistoryTab, historyReplaySid, historyLane, setHistoryLane,
    onOpenReplay, onBackFromReplay, inspectorTab, setInspectorTab,
    targets, targetMap, validTargetIds, customTitles, pinnedSet,
    bgJobs, globalRunningJobs, longestGlobalRunningMs, nowTick, jobsFetchedAt,
    jobController, busySid, copiedKey, resolveSessionTitle, resolveSessionWorkspacePath,
    onCopyText, openRenameSession, openWebLinkModal, openAnchorMenu, onTerminateSubagent,
    onReloadWorkspace, onArchivedCountChange, refreshEpoch,
  } = props;

  const toast = useToast();
  const [rawHistorySessions, setRawHistorySessions] = useState<SessionItem[]>([]);
  const [loadingHistory, setLoadingHistory] = useState(true);
  const [sweeping, setSweeping] = useState(false);
  const [mutatingSid, setMutatingSid] = useState<string | null>(null);
  const [confirmDeleteTarget, setConfirmDeleteTarget] = useState<LogicalSession | null>(null);
  const [purgedLocalPinKeys, setPurgedLocalPinKeys] = useState<Set<string>>(() => new Set());
  const firstSeenRef = useRef<Map<string, number>>(new Map());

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
    async (silent = false) => {
      if (!silent) setLoadingHistory(true);
      try {
        const res = await fetchHistorySessions({ limit: 800 });
        setRawHistorySessions(Array.isArray(res?.sessions) ? res.sessions : []);
      } catch (err) {
        if (!silent) toast((err as Error).message, "error");
      } finally {
        if (!silent) setLoadingHistory(false);
      }
    },
    [toast]
  );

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
      validTargetIds,
      customTitles,
      effectivePinnedSet,
      map,
      { preserveHistoricalTargets: true }
    );
  }, [rawHistorySessions, validTargetIds, customTitles, effectivePinnedSet]);

  const archivedLogicalCount = useMemo(
    () => logicalHistory.filter((s) => s.archived).length,
    [logicalHistory]
  );
  const totalSubagentsCount = useMemo(
    () => logicalHistory.reduce((acc, s) => acc + s.subagents.length, 0),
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

  const handleQuickSweep = async () => {
    setSweeping(true);
    try {
      const res = await pruneHistory();
      const p = res?.pruned;
      const deletedRows =
        (p?.deletedSessions ?? 0) +
        (p?.deletedToolCalls ?? 0) +
        (p?.deletedJobs ?? 0) +
        (p?.deletedLogs ?? 0);
      toast(
        `巡检完成：自动归档 ${p?.autoArchivedSessions ?? 0} 个会话，清理 ${deletedRows} 条记录，释放 ${formatByteSize(p?.reclaimedDiskBytes ?? 0)}`,
        "success"
      );
      await syncAll();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setSweeping(false);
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

  if (historyReplaySid) {
    return (
      <>
        <HistoryReplayView
          historyReplaySid={historyReplaySid}
          historyLane={historyLane}
          onChangeReplayLane={(lane, canonicalSid) => {
            if (canonicalSid && canonicalSid !== historyReplaySid) {
              onOpenReplay(canonicalSid, { lane, tab: inspectorTab });
            } else {
              setHistoryLane(lane);
            }
          }}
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
          nowTick={nowTick}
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
          onRestoreSession={(s) => void handleRestore(s)}
          onRequestDeleteSession={setConfirmDeleteTarget}
        />
        {deleteDialog}
      </>
    );
  }

  return (
    <div className="st-page-container">
      <PageHead
        meta={
          <div className="hist-page-head-titles">
            <h2 className="st-page-head__title">历史归档</h2>
            <span className="nx-muted">
              归档会话、历史总代理蜂巢谱系、跨会话工具调用检索与自动生命周期治理
            </span>
          </div>
        }
        actions={
          <>
            <Button
              size="sm"
              variant="tonal"
              disabled={sweeping}
              onClick={() => void handleQuickSweep()}
            >
              <IconDatabase size={14} />
              {sweeping ? "巡检中…" : "立即清理巡检"}
            </Button>
            <Button
              size="sm"
              variant="ghost"
              disabled={loadingHistory}
              onClick={() => void loadHistory(false)}
            >
              <IconRefresh size={14} className={loadingHistory ? "is-spinning" : ""} />
              刷新
            </Button>
          </>
        }
      />

      <div className="hist-subnav-bar">
        <Segmented
          value={historyTab}
          onChange={setHistoryTab}
          options={[
            {
              value: "sessions",
              label: `历史会话 (${logicalHistory.length}/${archivedLogicalCount})`,
            },
            {
              value: "agents",
              label: `历史总代理 (${logicalHistory.length}/${totalSubagentsCount})`,
            },
            { value: "tools", label: "历史工具调用" },
            { value: "jobs", label: "任务与自动治理" },
          ]}
        />
      </div>

      <TabStage activeKey={historyTab} order={HISTORY_TAB_ORDER} className="st-stage-body">
        {historyTab === "sessions" ? (
          <HistorySessionsPanel
            sessions={logicalHistory}
            loading={loadingHistory}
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
        ) : historyTab === "agents" ? (
          <HistoryAgentsPanel
            sessions={logicalHistory}
            loading={loadingHistory}
            targetMap={targetMap}
            nowTick={nowTick}
            resolveSessionTitle={resolveSessionTitle}
            onOpenReplay={(sid, lane) =>
              onOpenReplay(sid, { lane: lane ?? "ALL", fromTab: "agents" })
            }
          />
        ) : historyTab === "tools" ? (
          <HistoryToolsTab
            sessions={logicalHistory}
            targets={targets}
            targetMap={targetMap}
            copiedKey={copiedKey}
            onCopyText={onCopyText}
            onJumpToReplay={(sid, lane) => onOpenReplay(sid, { lane, fromTab: "tools" })}
          />
        ) : (
          <HistoryLifecyclePanel
            bgJobs={bgJobs}
            sessions={logicalHistory}
            jobController={jobController}
            nowTick={nowTick}
            jobsFetchedAt={jobsFetchedAt}
            resolveSessionTitle={resolveSessionTitle}
            onOpenReplay={(sid, lane) =>
              onOpenReplay(sid, { lane: lane ?? "ALL", fromTab: "jobs" })
            }
            onAfterLifecycleMutate={() => void syncAll()}
          />
        )}
      </TabStage>

      {deleteDialog}
    </div>
  );
}
