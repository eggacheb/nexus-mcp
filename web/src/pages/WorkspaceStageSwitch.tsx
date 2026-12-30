import React from "react";
import type {
  BackgroundJobItem,
  NodeItem,
  StatusPayload,
  TargetItem,
  ToolCallRecord,
} from "../lib/api";
import {
  IconCompose,
  IconFolder,
  IconHistory,
  IconMessage,
} from "../components/Icons";
import { Button, Card, EmptyState } from "../components/ui";
import { HistoryStage } from "../features/history/HistoryStage";
import { SessionInspector } from "../features/inspector/SessionInspector";
import type { SubagentLookupMap } from "../features/workspace/sessionClustering";
import type { JobStreamsController } from "../features/workspace/useJobStreams";
import {
  DEFAULT_WORKSPACE_ID,
  type AgentLaneFilter,
  type ContextMenuState,
  type HistorySubTab,
  type InspectorTab,
  type JobsScopeMode,
  type LogicalSession,
  type MainView,
  type Selection,
  type SettingsSubTab,
  type SubagentMember,
} from "../features/workspace/workspaceTypes";
import { DashboardPage } from "./DashboardPage";
import { JobsPage } from "./JobsPage";
import { NewChatPage } from "./NewChatPage";
import { SettingsStage } from "./SettingsStage";
import { WorkspaceFolderPage } from "./WorkspaceFolderPage";

export interface WorkspaceStageSwitchProps {
  isFixedViewportStage: boolean;
  mainView: MainView;
  setMainView: (v: MainView) => void;
  initialSettingsTab: SettingsSubTab;
  settingsTab: SettingsSubTab;
  settingsNavEpoch: number;
  setSettingsTab: (t: SettingsSubTab) => void;
  syncSettingsTabSilent: (t: SettingsSubTab) => void;
  initialHistoryTab: HistorySubTab;
  historyTab: HistorySubTab;
  historyNavEpoch: number;
  setHistoryTab: (t: HistorySubTab) => void;
  syncHistoryTabSilent: (t: HistorySubTab) => void;
  historyReplaySid: string | null;
  historyLane: AgentLaneFilter;
  setHistoryLane: (lane: AgentLaneFilter) => void;
  openHistoryReplay: (
    sid: string,
    opts?: { lane?: AgentLaneFilter; tab?: InspectorTab; fromTab?: HistorySubTab }
  ) => void;
  backFromHistoryReplay: () => void;
  inspectorTab: InspectorTab;
  setInspectorTab: (t: InspectorTab) => void;
  jobsScope: JobsScopeMode;
  setJobsScope: (s: JobsScopeMode) => void;
  effectiveAgentFilter: AgentLaneFilter;
  setAgentFilter: React.Dispatch<React.SetStateAction<AgentLaneFilter>>;
  selection: Selection;
  setSelection: (s: Selection) => void;
  selectedSession: LogicalSession | null;
  selectedWorkspaceProject: TargetItem | null;
  activeWorkspaceFolderId: string | null;
  activeWorkspaceChildren: LogicalSession[];
  status: StatusPayload | null;
  svcBusy: boolean;
  onServiceAction: (action: "start" | "stop" | "restart" | "reload") => void;
  onRefreshStatus: (patched?: StatusPayload) => void | Promise<unknown>;
  targets: TargetItem[];
  targetMap: Map<string, TargetItem>;
  validTargetIds: Set<string>;
  nodeMap: Map<string, NodeItem>;
  remoteNodes: NodeItem[];
  defaultRoot: string;
  activeLogicalCount: number;
  logicalSessionsCount: number;
  customTitles: Record<string, string>;
  pinnedSet: Set<string>;
  toolCalls: ToolCallRecord[];
  logsText: string;
  logBusy: boolean;
  busySid: string | null;
  bgJobs: BackgroundJobItem[];
  globalRunningJobs: BackgroundJobItem[];
  sessionAllJobs: BackgroundJobItem[];
  sessionRunningJobs: BackgroundJobItem[];
  longestGlobalRunningMs: number;
  nowTick: number;
  jobsFetchedAt: number;
  subagentLookup: SubagentLookupMap;
  jobController: JobStreamsController;
  copiedKey: string | null;
  resolveSessionTitle: (s: LogicalSession) => string;
  resolveSessionWorkspacePath: (s: LogicalSession) => string;
  onCopyText: (text: string, msg: string, inlineKey?: string) => void;
  openCreateProject: () => void;
  openEditProject: (t: TargetItem) => void;
  onDeleteProject: (t: TargetItem) => void;
  openNewChatView: (proj: TargetItem | typeof DEFAULT_WORKSPACE_ID | null) => void;
  openRenameSession: (s: LogicalSession) => void;
  openWebLinkModal: (s: LogicalSession) => Promise<void>;
  openContextMenu: (e: React.MouseEvent, menu: NonNullable<ContextMenuState>) => void;
  openAnchorMenu: (e: React.MouseEvent<HTMLButtonElement>, menu: NonNullable<ContextMenuState>) => void;
  jumpToRunningJobs: (preferGlobalStage?: boolean) => void;
  onTerminateSubagent: (sa: SubagentMember, e?: React.MouseEvent) => Promise<void>;
  loadAll: (silent?: boolean) => Promise<void>;
  loadInspectorData: (sids: string[], silent?: boolean) => Promise<void>;
  onMouseEngagedChange: (engaged: boolean) => void;
  onArchivedCountChange: (count: number) => void;
  onOpenHistory: () => void;
  historyRefreshEpoch: number;
  loading?: boolean;
}

export function WorkspaceStageSwitch(p: WorkspaceStageSwitchProps) {
  let content: React.ReactNode = null;

  if (p.mainView === "jobs") {
    content = (
      <JobsPage
        bgJobs={p.bgJobs} globalRunningJobs={p.globalRunningJobs} toolCalls={p.toolCalls}
        subagentLookup={p.subagentLookup} jobController={p.jobController}
        nowTick={p.nowTick} jobsFetchedAt={p.jobsFetchedAt} onReloadAll={p.loadAll}
      />
    );
  } else if (p.mainView === "history") {
    content = (
      <HistoryStage
        initialHistoryTab={p.initialHistoryTab}
        historyTab={p.historyTab}
        historyNavEpoch={p.historyNavEpoch}
        onSyncHistoryTab={p.syncHistoryTabSilent}
        historyReplaySid={p.historyReplaySid} historyLane={p.historyLane}
        setHistoryLane={p.setHistoryLane} onOpenReplay={p.openHistoryReplay}
        onBackFromReplay={p.backFromHistoryReplay} inspectorTab={p.inspectorTab}
        setInspectorTab={p.setInspectorTab} targets={p.targets} targetMap={p.targetMap}
        validTargetIds={p.validTargetIds} customTitles={p.customTitles} pinnedSet={p.pinnedSet}
        bgJobs={p.bgJobs} globalRunningJobs={p.globalRunningJobs}
        longestGlobalRunningMs={p.longestGlobalRunningMs} nowTick={p.nowTick}
        jobsFetchedAt={p.jobsFetchedAt} jobController={p.jobController}
        busySid={p.busySid} copiedKey={p.copiedKey} resolveSessionTitle={p.resolveSessionTitle}
        resolveSessionWorkspacePath={p.resolveSessionWorkspacePath} onCopyText={p.onCopyText}
        openRenameSession={p.openRenameSession} openWebLinkModal={p.openWebLinkModal}
        openAnchorMenu={p.openAnchorMenu} onTerminateSubagent={p.onTerminateSubagent}
        onReloadWorkspace={p.loadAll} onArchivedCountChange={p.onArchivedCountChange}
        refreshEpoch={p.historyRefreshEpoch}
      />
    );
  } else if (p.mainView === "dashboard") {
    content = (
      <DashboardPage
        status={p.status} targetCount={p.targets.length} defaultRoot={p.defaultRoot}
        activeSessions={p.activeLogicalCount}
        dormantSessions={Math.max(0, p.logicalSessionsCount - p.activeLogicalCount)}
        nodeCount={p.remoteNodes.length}
        onlineNodeCount={p.remoteNodes.filter((n) => n.online).length}
        svcBusy={p.svcBusy} onServiceAction={p.onServiceAction}
        onRefreshStatus={p.onRefreshStatus}
        onNavigate={(dest) => {
          if (dest === "workspace") p.setMainView("workspace");
          else if (dest === "jobs") p.setMainView("jobs");
          else {
            p.setSettingsTab(dest);
            p.setMainView("settings");
          }
        }}
      />
    );
  } else if (p.mainView === "settings") {
    content = (
      <SettingsStage
        initialSettingsTab={p.initialSettingsTab}
        settingsTab={p.settingsTab}
        settingsNavEpoch={p.settingsNavEpoch}
        onSyncSettingsTab={p.syncSettingsTabSilent}
        status={p.status}
        onRefreshStatus={p.onRefreshStatus}
        onOpenHistory={p.onOpenHistory}
      />
    );
  } else if (p.selection?.kind === "compose") {
    content = (
      <NewChatPage
        status={p.status} targets={p.targets} composeTargetId={p.selection.targetId}
        selectedProject={p.selectedWorkspaceProject} defaultRoot={p.defaultRoot}
        nodeMap={p.nodeMap}
        onSelectTarget={(targetId) => p.setSelection({ kind: "compose", targetId })}
        onOpenCreateProject={p.openCreateProject}
        onOpenSettingsTab={(tab) => { p.setSettingsTab(tab); p.setMainView("settings"); }}
        onCopyText={(txt, msg) => p.onCopyText(txt, msg)}
      />
    );
  } else if (p.selectedSession) {
    content = (
      <SessionInspector
        selectedSession={p.selectedSession} selectedWorkspaceProject={p.selectedWorkspaceProject}
        inspectorTab={p.inspectorTab} setInspectorTab={p.setInspectorTab}
        jobsScope={p.jobsScope} setJobsScope={p.setJobsScope}
        effectiveAgentFilter={p.effectiveAgentFilter} setAgentFilter={p.setAgentFilter}
        toolCalls={p.toolCalls} logsText={p.logsText} logBusy={p.logBusy} busySid={p.busySid}
        bgJobs={p.bgJobs} globalRunningJobs={p.globalRunningJobs}
        sessionAllJobs={p.sessionAllJobs} sessionRunningJobs={p.sessionRunningJobs}
        longestGlobalRunningMs={p.longestGlobalRunningMs} nowTick={p.nowTick}
        jobsFetchedAt={p.jobsFetchedAt} subagentLookup={p.subagentLookup}
        jobController={p.jobController} copiedKey={p.copiedKey}
        resolveSessionTitle={p.resolveSessionTitle}
        resolveSessionWorkspacePath={p.resolveSessionWorkspacePath}
        onCopyText={p.onCopyText} openRenameSession={p.openRenameSession}
        openWebLinkModal={p.openWebLinkModal} openAnchorMenu={p.openAnchorMenu}
        jumpToRunningJobs={p.jumpToRunningJobs} onTerminateSubagent={p.onTerminateSubagent}
        onRefreshInspector={() => {
          void p.loadAll(true);
          if (p.selectedSession) void p.loadInspectorData(p.selectedSession.sids, false);
        }}
        onMouseEngagedChange={p.onMouseEngagedChange}
      />
    );
  } else if (p.activeWorkspaceFolderId) {
    content = (
      <WorkspaceFolderPage
        folderId={p.activeWorkspaceFolderId} selectedProject={p.selectedWorkspaceProject}
        defaultRoot={p.defaultRoot}
        remoteAdminMode={!p.status || Boolean(p.status.remoteAdminMode)}
        localExecutorDisabled={Boolean(p.status?.localExecutorDisabled)}
        onDefaultRootUpdated={() => {
          p.onRefreshStatus();
          void p.loadAll(true);
        }}
        sessions={p.activeWorkspaceChildren}
        globalRunningJobs={p.globalRunningJobs} longestGlobalRunningMs={p.longestGlobalRunningMs}
        nowTick={p.nowTick}
        resolveSessionTitle={p.resolveSessionTitle}
        onCopyText={(txt, msg) => p.onCopyText(txt, msg)}
        onEditProject={p.openEditProject} onDeleteProject={p.onDeleteProject}
        onOpenNewChat={p.openNewChatView}
        onEnterSession={(sid) => {
          p.setAgentFilter("ALL");
          p.setMainView("workspace");
          p.setSelection({ kind: "session", id: sid });
        }}
        onJumpToRunningJobs={() => p.jumpToRunningJobs(true)} openContextMenu={p.openContextMenu}
      />
    );
  } else {
    content = (
      <div className="st-page-container">
        <Card noPad>
          <EmptyState
            icon={<IconMessage size={20} />}
            title={p.loading ? "正在加载工作区…" : "当前会话已归档或未选择"}
            desc={
              p.loading
                ? "正在同步工作区目录、活跃会话与后台节点状态…"
                : "该会话可能已移入历史归档中心，可返回默认工作区、发起新建会话或前往历史归档查看回放。"
            }
            action={
              p.loading ? undefined : (
                <div className="nx-row" style={{ gap: 8 }}>
                  <Button
                    size="sm"
                    variant="primary"
                    onClick={() => p.openNewChatView(DEFAULT_WORKSPACE_ID)}
                  >
                    <IconCompose size={14} />
                    新建会话
                  </Button>
                  <Button
                    size="sm"
                    onClick={() => {
                      p.setAgentFilter("ALL");
                      p.setMainView("workspace");
                      p.setSelection({ kind: "workspace", id: DEFAULT_WORKSPACE_ID });
                    }}
                  >
                    <IconFolder size={14} />
                    默认工作区
                  </Button>
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() => {
                      p.setHistoryTab("sessions");
                      p.setMainView("history");
                    }}
                  >
                    <IconHistory size={14} />
                    历史归档
                  </Button>
                </div>
              )
            }
          />
        </Card>
      </div>
    );
  }

  return (
    <main className={`nx-inset-stage ${p.isFixedViewportStage ? "is-fixed" : ""}`.trim()}>
      {content}
    </main>
  );
}
