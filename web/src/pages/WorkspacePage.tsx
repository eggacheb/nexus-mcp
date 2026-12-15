import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { sessionCreatedAtMs } from "../lib/api";
import type { TargetItem } from "../lib/api";
import { useToast } from "../components/ui";
import { CommandApprovalModal } from "../features/approvals/CommandApprovalModal";
import { useApprovalAttention } from "../features/approvals/useApprovalAttention";
import { SessionInspector } from "../features/inspector/SessionInspector";
import { SidebarRail } from "../features/workspace/SidebarRail";
import { WorkspaceContextMenu } from "../features/workspace/WorkspaceContextMenu";
import { WorkspaceModals } from "../features/workspace/WorkspaceModals";
import { buildLogicalSessions, buildSubagentLookup } from "../features/workspace/sessionClustering";
import { useJobStreams } from "../features/workspace/useJobStreams";
import {
  usePathnameDocumentSync,
  usePathnameRouter,
} from "../features/workspace/usePathnameRouter";
import { useWorkspaceActions } from "../features/workspace/useWorkspaceActions";
import {
  useWorkspaceAutoSync,
  useWorkspacePolling,
} from "../features/workspace/useWorkspacePolling";
import {
  DEFAULT_WORKSPACE_ID,
  type AgentLaneFilter,
  type ContextMenuState,
  type JobsScopeMode,
  type LogicalSession,
  type WorkspacePageProps,
} from "../features/workspace/workspaceTypes";
import {
  computeJobLiveElapsed,
  formatPath,
  shortSid,
} from "../features/workspace/workspaceUtils";
import { DashboardPage } from "./DashboardPage";
import { JobsPage } from "./JobsPage";
import { NewChatPage } from "./NewChatPage";
import { SettingsStage } from "./SettingsStage";
import { WorkspaceFolderPage } from "./WorkspaceFolderPage";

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
  const {
    initialRoute,
    mainView,
    setMainView,
    settingsTab,
    setSettingsTab,
    inspectorTab,
    setInspectorTab,
    selection,
    setSelection,
    skipNextHistoryPushRef,
  } = usePathnameRouter();

  const [jobsScope, setJobsScope] = useState<JobsScopeMode>("session");
  const [agentFilter, setAgentFilter] = useState<AgentLaneFilter>("ALL");
  const [focusActive, setFocusActive] = useState(false);
  const [ctxMenu, setCtxMenu] = useState<ContextMenuState>(null);

  const polling = useWorkspacePolling({ toast });
  const {
    targets,
    defaultRoot,
    rawSessions,
    logsText,
    toolCalls,
    loading,
    bgJobs,
    jobsFetchedAt,
    nowTick,
    setNowTick,
    logBusy,
    remoteNodes,
    pendingKnocksCount,
    mouseEngagedRef,
    globalRunningJobs,
    loadAll,
    loadInspectorData,
  } = polling;

  const actions = useWorkspaceActions({
    targets,
    mainView,
    setMainView,
    selection,
    setSelection,
    agentFilter,
    setAgentFilter,
    loadAll,
    toast,
  });

  const approvalController = useApprovalAttention({
    status,
    toast,
    onAfterDecision: () => {
      onRefreshStatus();
      void loadAll(true);
    },
  });

  const nodeMap = useMemo(() => new Map(remoteNodes.map((n) => [n.id, n])), [remoteNodes]);
  const targetMap = useMemo(() => new Map(targets.map((t) => [t.id, t])), [targets]);
  const validTargetIds = useMemo(() => new Set(targets.map((t) => t.id)), [targets]);
  const pinnedSet = useMemo(() => new Set(actions.pinnedIds), [actions.pinnedIds]);
  const firstSeenAtRef = useRef<Map<string, number>>(new Map());

  const logicalSessions = useMemo(() => {
    const map = firstSeenAtRef.current;
    for (const s of rawSessions) {
      const ts = sessionCreatedAtMs(s);
      if (ts > 0) {
        const prev = map.get(s.sessionId);
        if (!prev || ts < prev) map.set(s.sessionId, ts);
      }
    }
    return buildLogicalSessions(
      rawSessions,
      validTargetIds,
      actions.customTitles,
      pinnedSet,
      map
    );
  }, [rawSessions, validTargetIds, actions.customTitles, pinnedSet]);

  const activeLogicalCount = useMemo(
    () => logicalSessions.filter((s) => s.active).length,
    [logicalSessions]
  );

  const selectedSession = useMemo(
    () =>
      selection?.kind === "session"
        ? logicalSessions.find(
            (s) =>
              s.id === selection.id ||
              s.sids.includes(selection.id) ||
              shortSid(s.id) === selection.id ||
              s.sids.some((sid) => shortSid(sid) === selection.id)
          ) ?? null
        : null,
    [selection, logicalSessions]
  );

  const jobController = useJobStreams({
    bgJobs,
    onAfterKill: () => loadAll(true),
    toast,
  });

  const selectedSidsKey = selectedSession ? selectedSession.sids.join(",") : "";
  const hasActiveSubagents = useMemo(
    () => logicalSessions.some((s) => s.subagents.some((sa) => sa.active)),
    [logicalSessions]
  );

  useWorkspaceAutoSync({
    selectedSidsKey,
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

  const isSessionPinned = useCallback(
    (s: LogicalSession) => s.sids.some((sid) => pinnedSet.has(sid)),
    [pinnedSet]
  );

  useEffect(() => {
    if (loading) return;
    if (selection) {
      if (selection.kind === "compose") {
        if (
          selection.targetId !== null &&
          selection.targetId !== DEFAULT_WORKSPACE_ID &&
          !targets.some((t) => t.id === selection.targetId)
        ) {
          setSelection({ kind: "compose", targetId: null });
        }
        return;
      }
      if (selection.kind === "workspace") {
        if (
          selection.id === DEFAULT_WORKSPACE_ID ||
          targets.some((t) => t.id === selection.id)
        ) {
          return;
        }
      }
      if (selection.kind === "session") {
        const matched = logicalSessions.find(
          (s) =>
            s.id === selection.id ||
            s.sids.includes(selection.id) ||
            shortSid(s.id) === selection.id ||
            s.sids.some((sid) => shortSid(sid) === selection.id)
        );
        if (matched) {
          if (matched.id !== selection.id) setSelection({ kind: "session", id: matched.id });
          return;
        }
      }
    }
    if (logicalSessions.length > 0) {
      setSelection({ kind: "session", id: logicalSessions[0].id });
    } else {
      setSelection({ kind: "workspace", id: DEFAULT_WORKSPACE_ID });
    }
  }, [loading, targets, logicalSessions, selection, setSelection]);

  const selectedWorkspaceProject = useMemo(() => {
    if (selection?.kind === "workspace") {
      return selection.id === DEFAULT_WORKSPACE_ID ? null : targetMap.get(selection.id) ?? null;
    }
    if (selection?.kind === "compose") {
      return selection.targetId && selection.targetId !== DEFAULT_WORKSPACE_ID
        ? targetMap.get(selection.targetId) ?? null
        : null;
    }
    if (selectedSession?.targetId) {
      return targetMap.get(selectedSession.targetId) ?? null;
    }
    return null;
  }, [selection, selectedSession, targetMap]);

  usePathnameDocumentSync({
    mainView,
    settingsTab,
    inspectorTab,
    selection,
    selectedSession,
    selectedWorkspaceProject,
    resolveSessionTitle: actions.resolveSessionTitle,
    runningJobCount: globalRunningJobs.length,
    skipNextHistoryPushRef,
  });

  const effectiveAgentFilter: AgentLaneFilter = useMemo(() => {
    if (!selectedSession || agentFilter === "ALL" || agentFilter === "MAIN") {
      return agentFilter;
    }
    const matched = selectedSession.subagents.find(
      (sa) => sa.sessionId === agentFilter || sa.sids.includes(agentFilter)
    );
    return matched ? matched.sessionId : "ALL";
  }, [selectedSession, agentFilter]);

  const subagentLookup = useMemo(() => buildSubagentLookup(logicalSessions), [logicalSessions]);

  const longestGlobalRunningMs = useMemo(() => {
    if (globalRunningJobs.length === 0) return 0;
    return Math.max(
      ...globalRunningJobs.map((j) => computeJobLiveElapsed(j, nowTick, jobsFetchedAt))
    );
  }, [globalRunningJobs, nowTick, jobsFetchedAt]);

  const sessionAllJobs = useMemo(() => {
    if (!selectedSession) return [];
    const sidSet = new Set(selectedSession.sids);
    const shortSet = new Set(selectedSession.sids.map(shortSid));
    return bgJobs.filter((j) => {
      if (j.sessionId) {
        return sidSet.has(j.sessionId) || shortSet.has(shortSid(j.sessionId));
      }
      if (selectedSession.targetId) {
        return j.targetId === selectedSession.targetId || j.scope === selectedSession.targetId;
      }
      return !j.targetId;
    });
  }, [bgJobs, selectedSession]);

  const sessionRunningJobs = useMemo(
    () => sessionAllJobs.filter((j) => j.status === "running"),
    [sessionAllJobs]
  );

  const jumpToRunningJobs = useCallback(
    (preferGlobalStage = false) => {
      const targetJob = sessionRunningJobs[0] ?? globalRunningJobs[0] ?? bgJobs[0];
      if (targetJob) jobController.expandJobAndPull(targetJob.jobId);
      if (preferGlobalStage || !selectedSession) {
        if (targetJob?.sessionId && !preferGlobalStage) {
          const owner = logicalSessions.find((s) =>
            s.sids.some(
              (sid) =>
                sid === targetJob.sessionId ||
                shortSid(sid) === shortSid(targetJob.sessionId ?? "")
            )
          );
          if (owner) {
            setMainView("workspace");
            setSelection({ kind: "session", id: owner.id });
            setJobsScope("session");
            setInspectorTab("jobs");
            return;
          }
        }
        setMainView("jobs");
        return;
      }
      setMainView("workspace");
      setJobsScope(
        sessionRunningJobs.length === 0 && globalRunningJobs.length > 0 ? "global" : "session"
      );
      setInspectorTab("jobs");
    },
    [
      sessionRunningJobs,
      globalRunningJobs,
      bgJobs,
      selectedSession,
      logicalSessions,
      jobController,
      setMainView,
      setSelection,
      setInspectorTab,
    ]
  );

  const { copiedKey, copyText } = actions;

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

  const resolveSessionWorkspacePath = useCallback(
    (s: LogicalSession): string => {
      const proj = s.targetId ? targetMap.get(s.targetId) : null;
      return formatPath(proj ? proj.path : defaultRoot);
    },
    [targetMap, defaultRoot]
  );

  const dormantUnpinnedSessions = useMemo(
    () => logicalSessions.filter((s) => !s.active && !isSessionPinned(s)),
    [logicalSessions, isSessionPinned]
  );

  const activeWorkspaceFolderId = selection?.kind === "workspace" ? selection.id : null;
  const activeWorkspaceChildren = useMemo(() => {
    if (!activeWorkspaceFolderId) return [];
    return logicalSessions.filter((s) => {
      if (focusActive && !s.active) return false;
      const folderKey = s.targetId && targetMap.has(s.targetId) ? s.targetId : DEFAULT_WORKSPACE_ID;
      return folderKey === activeWorkspaceFolderId;
    });
  }, [activeWorkspaceFolderId, logicalSessions, focusActive, targetMap]);

  const isFixedViewportStage =
    mainView === "workspace" && Boolean(selectedSession) && selection?.kind !== "compose";

  return (
    <div className="app-canvas">
      <SidebarRail
        loading={loading}
        status={status}
        themeMode={themeMode}
        resolvedTheme={resolvedTheme}
        onCycleTheme={onCycleTheme}
        mainView={mainView}
        setMainView={setMainView}
        setSettingsTab={setSettingsTab}
        inspectorTab={inspectorTab}
        setInspectorTab={setInspectorTab}
        setJobsScope={setJobsScope}
        effectiveAgentFilter={effectiveAgentFilter}
        setAgentFilter={setAgentFilter}
        selection={selection}
        setSelection={setSelection}
        selectedSession={selectedSession}
        targets={targets}
        targetMap={targetMap}
        nodeMap={nodeMap}
        defaultRoot={defaultRoot}
        logicalSessions={logicalSessions}
        activeLogicalCount={activeLogicalCount}
        dormantSessions={dormantUnpinnedSessions}
        bgJobs={bgJobs}
        globalRunningJobs={globalRunningJobs}
        longestGlobalRunningMs={longestGlobalRunningMs}
        toolCalls={toolCalls}
        nowTick={nowTick}
        pendingKnocksCount={pendingKnocksCount}
        focusActive={focusActive}
        setFocusActive={setFocusActive}
        ctxMenu={ctxMenu}
        resolveSessionTitle={actions.resolveSessionTitle}
        isSessionPinned={isSessionPinned}
        openNewChatView={openNewChatView}
        openCreateProject={actions.openCreateProject}
        openContextMenu={openContextMenu}
        openAnchorMenu={openAnchorMenu}
        onExpandTopRunningJob={() => {
          if (globalRunningJobs[0]) {
            jobController.expandJobAndPull(globalRunningJobs[0].jobId);
          }
        }}
        onReloadAll={loadAll}
      />

      <main className={`vgo-inset-stage ${isFixedViewportStage ? "is-fixed" : ""}`.trim()}>
        {mainView === "jobs" ? (
          <JobsPage
            bgJobs={bgJobs}
            globalRunningJobs={globalRunningJobs}
            toolCalls={toolCalls}
            subagentLookup={subagentLookup}
            jobController={jobController}
            nowTick={nowTick}
            jobsFetchedAt={jobsFetchedAt}
            onReloadAll={loadAll}
          />
        ) : mainView === "dashboard" ? (
          <DashboardPage
            status={status}
            targetCount={targets.length}
            defaultRoot={defaultRoot}
            activeSessions={activeLogicalCount}
            dormantSessions={Math.max(0, logicalSessions.length - activeLogicalCount)}
            nodeCount={remoteNodes.length}
            onlineNodeCount={remoteNodes.filter((n) => n.online).length}
            svcBusy={svcBusy}
            onServiceAction={onServiceAction}
            onNavigate={(dest) => {
              if (dest === "workspace") setMainView("workspace");
              else if (dest === "jobs") setMainView("jobs");
              else {
                setSettingsTab(dest);
                setMainView("settings");
              }
            }}
          />
        ) : mainView === "settings" ? (
          <SettingsStage
            initialSettingsTab={initialRoute.settingsTab}
            settingsTab={settingsTab}
            setSettingsTab={setSettingsTab}
            status={status}
            onRefreshStatus={onRefreshStatus}
          />
        ) : selection?.kind === "compose" ? (
          <NewChatPage
            status={status}
            targets={targets}
            composeTargetId={selection.targetId}
            selectedProject={selectedWorkspaceProject}
            defaultRoot={defaultRoot}
            nodeMap={nodeMap}
            onSelectTarget={(targetId) => setSelection({ kind: "compose", targetId })}
            onOpenCreateProject={actions.openCreateProject}
            onOpenSettingsTab={(tab) => {
              setSettingsTab(tab);
              setMainView("settings");
            }}
            onCopyText={(txt, msg) => copyText(txt, msg)}
          />
        ) : selectedSession ? (
          <SessionInspector
            selectedSession={selectedSession}
            selectedWorkspaceProject={selectedWorkspaceProject}
            inspectorTab={inspectorTab}
            setInspectorTab={setInspectorTab}
            jobsScope={jobsScope}
            setJobsScope={setJobsScope}
            effectiveAgentFilter={effectiveAgentFilter}
            setAgentFilter={setAgentFilter}
            toolCalls={toolCalls}
            logsText={logsText}
            logBusy={logBusy}
            busySid={actions.busySid}
            bgJobs={bgJobs}
            globalRunningJobs={globalRunningJobs}
            sessionAllJobs={sessionAllJobs}
            sessionRunningJobs={sessionRunningJobs}
            longestGlobalRunningMs={longestGlobalRunningMs}
            nowTick={nowTick}
            jobsFetchedAt={jobsFetchedAt}
            subagentLookup={subagentLookup}
            jobController={jobController}
            copiedKey={copiedKey}
            resolveSessionTitle={actions.resolveSessionTitle}
            resolveSessionWorkspacePath={resolveSessionWorkspacePath}
            onCopyText={(txt, msg, key) => void copyText(txt, msg, key)}
            openRenameSession={actions.openRenameSession}
            openWebLinkModal={actions.openWebLinkModal}
            openAnchorMenu={openAnchorMenu}
            jumpToRunningJobs={jumpToRunningJobs}
            onTerminateSubagent={actions.handleTerminateSubagent}
            onRefreshInspector={() => {
              void loadAll(true);
              void loadInspectorData(selectedSession.sids, false);
            }}
            onMouseEngagedChange={handleMouseEngagedChange}
          />
        ) : activeWorkspaceFolderId ? (
          <WorkspaceFolderPage
            folderId={activeWorkspaceFolderId}
            selectedProject={selectedWorkspaceProject}
            defaultRoot={defaultRoot}
            sessions={activeWorkspaceChildren}
            globalRunningJobs={globalRunningJobs}
            longestGlobalRunningMs={longestGlobalRunningMs}
            resolveSessionTitle={actions.resolveSessionTitle}
            onCopyText={(txt, msg) => void copyText(txt, msg)}
            onEditProject={actions.openEditProject}
            onDeleteProject={actions.setDeleteConfirm}
            onOpenNewChat={openNewChatView}
            onEnterSession={(sid) => {
              setMainView("workspace");
              setSelection({ kind: "session", id: sid });
            }}
            onJumpToRunningJobs={() => jumpToRunningJobs(true)}
            openContextMenu={openContextMenu}
          />
        ) : null}
      </main>

      <WorkspaceContextMenu
        ctxMenu={ctxMenu}
        onClose={() => setCtxMenu(null)}
        defaultRoot={defaultRoot}
        targetMap={targetMap}
        focusActive={focusActive}
        setFocusActive={setFocusActive}
        isSessionPinned={isSessionPinned}
        resolveSessionWorkspacePath={resolveSessionWorkspacePath}
        onCopyText={(txt, msg) => void copyText(txt, msg)}
        openNewChatView={openNewChatView}
        openCreateProject={actions.openCreateProject}
        openEditProject={actions.openEditProject}
        onConfirmDeleteProject={actions.setDeleteConfirm}
        togglePinSession={actions.togglePinSession}
        openRenameSession={actions.openRenameSession}
        openWebLinkModal={actions.openWebLinkModal}
        handleArchiveSession={actions.handleArchiveSession}
      />

      <WorkspaceModals
        webLinkModal={actions.webLinkModal}
        setWebLinkModal={actions.setWebLinkModal}
        onSaveWebLink={actions.handleSaveWebLink}
        renameModal={actions.renameModal}
        setRenameModal={actions.setRenameModal}
        onSaveRename={actions.handleSaveRename}
        projectModal={actions.projectModal}
        setProjectModal={actions.setProjectModal}
        onSaveProject={actions.handleSaveProject}
        remoteNodes={remoteNodes}
        nodeMap={nodeMap}
        deleteConfirm={actions.deleteConfirm}
        setDeleteConfirm={actions.setDeleteConfirm}
        onConfirmDeleteProject={actions.handleDeleteProject}
      />

      <CommandApprovalModal controller={approvalController} />
    </div>
  );
}
