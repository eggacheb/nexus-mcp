import React, { useCallback, useMemo, useState } from "react";
import type { TargetItem } from "../lib/api";
import { useDesktopConnectionInfo } from "../lib/tauriDesktop";
import { useToast } from "../components/ui";
import { CommandApprovalModal } from "../features/approvals/CommandApprovalModal";
import { useApprovalAttention } from "../features/approvals/useApprovalAttention";
import { SidebarRail } from "../features/workspace/SidebarRail";
import { WorkspaceContextMenu } from "../features/workspace/WorkspaceContextMenu";
import { WorkspaceModals } from "../features/workspace/WorkspaceModals";
import { useJobStreams } from "../features/workspace/useJobStreams";
import {
  usePathnameDocumentSync,
  usePathnameRouter,
} from "../features/workspace/usePathnameRouter";
import { useWorkspaceActions } from "../features/workspace/useWorkspaceActions";
import { useWorkspaceDerived } from "../features/workspace/useWorkspaceDerived";
import {
  useWorkspaceAutoSync,
  useWorkspacePolling,
} from "../features/workspace/useWorkspacePolling";
import {
  DEFAULT_WORKSPACE_ID,
  type AgentLaneFilter,
  type ContextMenuState,
  type JobsScopeMode,
  type WorkspacePageProps,
} from "../features/workspace/workspaceTypes";
import {
  SUBAGENT_IDLE_RUNNING_WINDOW_MS,
  subagentHasRunningJob,
} from "../features/workspace/workspaceUtils";
import { WorkspaceStageSwitch } from "./WorkspaceStageSwitch";

export function WorkspacePage({
  status,
  svcBusy,
  onServiceAction,
  onRefreshStatus,
  themeMode,
  resolvedTheme,
  onCycleTheme,
}: WorkspacePageProps) {
  const toast = useToast();
  const desktopConn = useDesktopConnectionInfo();
  const {
    initialRoute, mainView, setMainView, historyTab, historyTabRef,
    historyNavEpoch, setHistoryTab, syncHistoryTabSilent,
    historyReplaySid, historyLane, setHistoryLane, openHistoryTab,
    openHistoryReplay, backFromHistoryReplay, settingsTab, settingsTabRef,
    settingsNavEpoch, setSettingsTab, syncSettingsTabSilent,
    inspectorTab, setInspectorTab, selection, setSelection, skipNextHistoryPushRef,
  } = usePathnameRouter();

  const [jobsScope, setJobsScope] = useState<JobsScopeMode>("session");
  const [agentFilter, setAgentFilter] = useState<AgentLaneFilter>("ALL");
  const [focusActive, setFocusActive] = useState(false);
  const [ctxMenu, setCtxMenu] = useState<ContextMenuState>(null);
  const [historyRefreshEpoch, setHistoryRefreshEpoch] = useState(0);

  const serverInstanceKey = status ? `${status.pid}:${status.startedAt}` : "";
  const polling = useWorkspacePolling({ toast, serverInstanceKey });
  const {
    targets, defaultRoot, rawSessions, logsText, toolCalls, loading,
    bgJobs, jobsFetchedAt, nowTick, setNowTick, logBusy, remoteNodes,
    pendingKnocksCount, mouseEngagedRef, globalRunningJobs, loadAll, loadInspectorData,
  } = polling;

  const bumpHistoryRefresh = useCallback(() => {
    setHistoryRefreshEpoch((n) => n + 1);
  }, []);

  const actions = useWorkspaceActions({
    isRemoteMode: !status || Boolean(status.remoteAdminMode),
    localExecutorDisabled: Boolean(status?.localExecutorDisabled),
    managedLocalNodeId: desktopConn?.managedLocalNodeId ?? null,
    remoteNodes,
    targets, rawSessions, loading, mainView, setMainView, selection, setSelection,
    agentFilter, setAgentFilter, loadAll, onAfterSessionLifecycleMutate: bumpHistoryRefresh, toast,
  });

  const approvalController = useApprovalAttention({
    status,
    toast,
    onAfterDecision: () => {
      onRefreshStatus();
      void loadAll(true);
    },
  });

  const jobController = useJobStreams({
    bgJobs,
    onAfterKill: () => loadAll(true),
    toast,
  });

  const nodeMap = useMemo(() => new Map(remoteNodes.map((n) => [n.id, n])), [remoteNodes]);

  const derived = useWorkspaceDerived({
    loading, targets, defaultRoot, rawSessions, bgJobs, globalRunningJobs,
    nowTick, jobsFetchedAt, customTitles: actions.customTitles,
    pinnedIds: actions.pinnedIds, isSessionPinned: actions.isSessionPinned,
    focusActive, selection, setSelection, agentFilter, setMainView,
    setJobsScope, setInspectorTab, jobController, historyRefreshEpoch,
  });

  const selectedSidsKey = derived.selectedSession ? derived.selectedSession.sids.join(",") : "";
  const subagentLiveSnapshot = useMemo(() => {
    let alwaysLive = false;
    let latestIdleCandidateSeen = 0;
    for (const s of derived.logicalSessions) {
      for (const sa of s.subagents) {
        if (!sa.active || sa.status === "archived" || sa.status === "ended") continue;
        if ((sa.runningCalls ?? 0) > 0 || subagentHasRunningJob(sa, globalRunningJobs)) {
          alwaysLive = true;
          break;
        }
        if (sa.lastSeen > latestIdleCandidateSeen) {
          latestIdleCandidateSeen = sa.lastSeen;
        }
      }
      if (alwaysLive) break;
    }
    return { alwaysLive, latestIdleCandidateSeen };
  }, [derived.logicalSessions, globalRunningJobs]);

  const hasActiveSubagents =
    subagentLiveSnapshot.alwaysLive ||
    (subagentLiveSnapshot.latestIdleCandidateSeen > 0 &&
      nowTick - subagentLiveSnapshot.latestIdleCandidateSeen <=
        SUBAGENT_IDLE_RUNNING_WINDOW_MS);

  useWorkspaceAutoSync({
    selectedSidsKey,
    pollInspector: mainView === "workspace",
    runningJobCount: globalRunningJobs.length,
    hasActiveSubagents,
    setNowTick,
    mouseEngagedRef,
    loadAll,
    loadInspectorData,
  });

  const handleMouseEngagedChange = useCallback(
    (engaged: boolean) => {
      const wasEngaged = mouseEngagedRef.current;
      mouseEngagedRef.current = engaged;
      if (wasEngaged && !engaged) {
        const sids = selectedSidsKey ? selectedSidsKey.split(",") : [];
        void loadInspectorData(sids, true);
      }
    },
    [selectedSidsKey, loadInspectorData, mouseEngagedRef]
  );

  usePathnameDocumentSync({
    mainView,
    historyTab,
    historyTabRef,
    historyReplaySid,
    historyLane,
    settingsTab,
    settingsTabRef,
    inspectorTab,
    selection,
    selectedSession: derived.selectedSession,
    selectedWorkspaceProject: derived.selectedWorkspaceProject,
    resolveSessionTitle: actions.resolveSessionTitle,
    runningJobCount: globalRunningJobs.length,
    skipNextHistoryPushRef,
  });

  const openNewChatView = useCallback(
    (proj: TargetItem | typeof DEFAULT_WORKSPACE_ID | null) => {
      setMainView("workspace");
      setSelection({
        kind: "compose",
        targetId: proj === null ? null : typeof proj === "string" ? proj : proj.id,
      });
    },
    [setMainView, setSelection]
  );

  const openContextMenu = useCallback(
    (e: React.MouseEvent, menu: NonNullable<ContextMenuState>) => {
      e.preventDefault();
      e.stopPropagation();
      setCtxMenu({ ...menu, x: e.clientX, y: e.clientY });
    },
    []
  );

  const openAnchorMenu = useCallback(
    (e: React.MouseEvent<HTMLButtonElement>, menu: NonNullable<ContextMenuState>) => {
      e.preventDefault();
      e.stopPropagation();
      if (menu.menuKey && ctxMenu?.menuKey === menu.menuKey) {
        setCtxMenu(null);
        return;
      }
      const rect = e.currentTarget.getBoundingClientRect();
      setCtxMenu({ ...menu, x: rect.left, y: rect.bottom + 4 });
    },
    [ctxMenu?.menuKey]
  );

  const handleExpandTopRunningJob = useCallback(() => {
    if (globalRunningJobs[0]) jobController.expandJobAndPull(globalRunningJobs[0].jobId);
  }, [globalRunningJobs, jobController]);

  const handleOpenHistorySessions = useCallback(() => {
    openHistoryTab("sessions");
  }, [openHistoryTab]);

  const isFixedViewportStage =
    mainView === "jobs" ||
    (mainView === "workspace" && Boolean(derived.selectedSession) && selection?.kind !== "compose") ||
    (mainView === "history" && Boolean(historyReplaySid));

  return (
    <div className="app-canvas">
      <SidebarRail
        loading={loading} status={status} themeMode={themeMode} resolvedTheme={resolvedTheme}
        onCycleTheme={onCycleTheme} mainView={mainView} setMainView={setMainView}
        setSettingsTab={setSettingsTab} inspectorTab={inspectorTab} setInspectorTab={setInspectorTab}
        setJobsScope={setJobsScope} effectiveAgentFilter={derived.effectiveAgentFilter}
        setAgentFilter={setAgentFilter} selection={selection} setSelection={setSelection}
        selectedSession={derived.selectedSession} targets={targets} targetMap={derived.targetMap}
        nodeMap={nodeMap} defaultRoot={defaultRoot} logicalSessions={derived.logicalSessions}
        activeLogicalCount={derived.activeLogicalCount}
        dormantSessions={derived.dormantUnpinnedSessions} bgJobs={bgJobs}
        globalRunningJobs={globalRunningJobs} longestGlobalRunningMs={derived.longestGlobalRunningMs}
        toolCalls={toolCalls} nowTick={nowTick} pendingKnocksCount={pendingKnocksCount}
        focusActive={focusActive} setFocusActive={setFocusActive} ctxMenu={ctxMenu}
        resolveSessionTitle={actions.resolveSessionTitle} isSessionPinned={actions.isSessionPinned}
        openNewChatView={openNewChatView} openCreateProject={actions.openCreateProject}
        openContextMenu={openContextMenu} openAnchorMenu={openAnchorMenu}
        onExpandTopRunningJob={handleExpandTopRunningJob}
        onReloadAll={loadAll} archivedSessionsCount={derived.archivedSessionsCount}
        busySid={actions.busySid} onOpenHistory={handleOpenHistorySessions}
        onArchiveSession={actions.handleArchiveSession}
        onAfterSessionLifecycleMutate={bumpHistoryRefresh}
      />

      <WorkspaceStageSwitch
        isFixedViewportStage={isFixedViewportStage} mainView={mainView} setMainView={setMainView}
        initialSettingsTab={settingsTabRef.current || initialRoute.settingsTab}
        settingsTab={settingsTab}
        settingsNavEpoch={settingsNavEpoch}
        setSettingsTab={setSettingsTab}
        syncSettingsTabSilent={syncSettingsTabSilent}
        initialHistoryTab={historyTabRef.current || initialRoute.historyTab}
        historyTab={historyTab}
        historyNavEpoch={historyNavEpoch}
        setHistoryTab={setHistoryTab}
        syncHistoryTabSilent={syncHistoryTabSilent}
        historyReplaySid={historyReplaySid} historyLane={historyLane} setHistoryLane={setHistoryLane}
        openHistoryReplay={openHistoryReplay} backFromHistoryReplay={backFromHistoryReplay}
        inspectorTab={inspectorTab} setInspectorTab={setInspectorTab} jobsScope={jobsScope}
        setJobsScope={setJobsScope} effectiveAgentFilter={derived.effectiveAgentFilter}
        setAgentFilter={setAgentFilter} selection={selection} setSelection={setSelection}
        selectedSession={derived.selectedSession}
        selectedWorkspaceProject={derived.selectedWorkspaceProject}
        activeWorkspaceFolderId={derived.activeWorkspaceFolderId}
        activeWorkspaceChildren={derived.activeWorkspaceChildren} status={status} svcBusy={svcBusy}
        onServiceAction={onServiceAction} onRefreshStatus={onRefreshStatus} targets={targets}
        targetMap={derived.targetMap} validTargetIds={derived.validTargetIds} nodeMap={nodeMap}
        remoteNodes={remoteNodes} defaultRoot={defaultRoot}
        activeLogicalCount={derived.activeLogicalCount}
        logicalSessionsCount={derived.logicalSessions.length} customTitles={actions.customTitles}
        pinnedSet={derived.pinnedSet} toolCalls={toolCalls} logsText={logsText} logBusy={logBusy}
        busySid={actions.busySid} bgJobs={bgJobs} globalRunningJobs={globalRunningJobs}
        sessionAllJobs={derived.sessionAllJobs} sessionRunningJobs={derived.sessionRunningJobs}
        longestGlobalRunningMs={derived.longestGlobalRunningMs} nowTick={nowTick}
        jobsFetchedAt={jobsFetchedAt} subagentLookup={derived.subagentLookup}
        jobController={jobController} copiedKey={actions.copiedKey}
        resolveSessionTitle={actions.resolveSessionTitle}
        resolveSessionWorkspacePath={derived.resolveSessionWorkspacePath}
        onCopyText={(txt, msg, key) => void actions.copyText(txt, msg, key)}
        openCreateProject={actions.openCreateProject} openEditProject={actions.openEditProject}
        onDeleteProject={actions.setDeleteConfirm} openNewChatView={openNewChatView}
        openRenameSession={actions.openRenameSession} openWebLinkModal={actions.openWebLinkModal}
        openContextMenu={openContextMenu} openAnchorMenu={openAnchorMenu}
        jumpToRunningJobs={derived.jumpToRunningJobs}
        onTerminateSubagent={actions.handleTerminateSubagent} loadAll={loadAll}
        loadInspectorData={loadInspectorData} onMouseEngagedChange={handleMouseEngagedChange}
        onArchivedCountChange={derived.setArchivedSessionsCount}
        onOpenHistory={handleOpenHistorySessions}
        historyRefreshEpoch={historyRefreshEpoch}
        loading={loading}
      />

      <WorkspaceContextMenu
        ctxMenu={ctxMenu} onClose={() => setCtxMenu(null)} defaultRoot={defaultRoot}
        targetMap={derived.targetMap} focusActive={focusActive} setFocusActive={setFocusActive}
        remoteAdminMode={(!status || Boolean(status.remoteAdminMode)) && !status?.localExecutorDisabled}
        isSessionPinned={actions.isSessionPinned}
        resolveSessionWorkspacePath={derived.resolveSessionWorkspacePath}
        onCopyText={(txt, msg) => void actions.copyText(txt, msg)} openNewChatView={openNewChatView}
        openCreateProject={actions.openCreateProject} openEditProject={actions.openEditProject}
        onConfirmDeleteProject={actions.setDeleteConfirm} togglePinSession={actions.togglePinSession}
        openRenameSession={actions.openRenameSession} openWebLinkModal={actions.openWebLinkModal}
        handleArchiveSession={actions.handleArchiveSession}
        onConfirmPermanentDeleteSession={actions.setPermanentDeleteSession}
      />

      <WorkspaceModals
        webLinkModal={actions.webLinkModal} setWebLinkModal={actions.setWebLinkModal}
        onSaveWebLink={actions.handleSaveWebLink} renameModal={actions.renameModal}
        setRenameModal={actions.setRenameModal} onSaveRename={actions.handleSaveRename}
        projectModal={actions.projectModal} setProjectModal={actions.setProjectModal}
        onSaveProject={actions.handleSaveProject} remoteNodes={remoteNodes} nodeMap={nodeMap}
        remoteAdminMode={!status || Boolean(status.remoteAdminMode)}
        localExecutorDisabled={Boolean(status?.localExecutorDisabled)}
        deleteConfirm={actions.deleteConfirm} setDeleteConfirm={actions.setDeleteConfirm}
        onConfirmDeleteProject={actions.handleDeleteProject}
        permanentDeleteSession={actions.permanentDeleteSession}
        setPermanentDeleteSession={actions.setPermanentDeleteSession}
        onConfirmPermanentDeleteSession={actions.handleConfirmPermanentDeleteSession}
        resolveSessionTitle={actions.resolveSessionTitle}
      />

      <CommandApprovalModal controller={approvalController} />
    </div>
  );
}
