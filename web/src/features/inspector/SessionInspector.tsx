import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { BackgroundJobItem, TargetItem, ToolCallRecord } from "../../lib/api";
import { IconChevronDown, IconRefresh, IconSearch } from "../../components/Icons";
import { Button, Segmented, TabStage, TextInput } from "../../components/ui";
import { buildStructuredTerminalRows, buildVisibleToolCalls } from "../workspace/logParser";
import { matchesAgentLane, type SubagentLookupMap } from "../workspace/sessionClustering";
import type { JobStreamsController } from "../workspace/useJobStreams";
import {
  INSPECTOR_TAB_ORDER,
  type AgentLaneFilter,
  type ContextMenuState,
  type InspectorTab,
  type JobsScopeMode,
  type LogLevelFilter,
  type LogicalSession,
  type SubagentMember,
} from "../workspace/workspaceTypes";
import { shortSid } from "../workspace/workspaceUtils";
import { AgentSwimlaneBar } from "./AgentSwimlaneBar";
import { SessionInspectorHead } from "./SessionInspectorHead";
import { SessionJobsPanel } from "./SessionJobsPanel";
import { SessionLogsPanel } from "./SessionLogsPanel";
import { ToolCallsPanel } from "./ToolCallsPanel";

export interface SessionInspectorProps {
  selectedSession: LogicalSession;
  selectedWorkspaceProject: TargetItem | null;
  inspectorTab: InspectorTab;
  setInspectorTab: (tab: InspectorTab) => void;
  jobsScope: JobsScopeMode;
  setJobsScope: (scope: JobsScopeMode) => void;
  effectiveAgentFilter: AgentLaneFilter;
  setAgentFilter: React.Dispatch<React.SetStateAction<AgentLaneFilter>>;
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
  openRenameSession: (s: LogicalSession) => void;
  openWebLinkModal: (s: LogicalSession) => Promise<void>;
  openAnchorMenu: (e: React.MouseEvent<HTMLButtonElement>, menu: NonNullable<ContextMenuState>) => void;
  jumpToRunningJobs: (preferGlobalStage?: boolean) => void;
  onTerminateSubagent: (sa: SubagentMember, e?: React.MouseEvent) => Promise<void>;
  onRefreshInspector: () => void;
  onMouseEngagedChange: (engaged: boolean) => void;
  replayMode?: boolean;
  initialAgentFilter?: AgentLaneFilter;
  onAgentFilterChange?: (lane: AgentLaneFilter) => void;
  onBackToHistory?: () => void;
  backToHistoryLabel?: string;
  onRestoreSession?: () => void;
  onDeletePermanent?: () => void;
}

export const SessionInspector = React.memo(function SessionInspector(props: SessionInspectorProps) {
  const {
    selectedSession, selectedWorkspaceProject, inspectorTab, setInspectorTab,
    jobsScope, setJobsScope, effectiveAgentFilter, setAgentFilter,
    toolCalls, logsText, logBusy, busySid, bgJobs, globalRunningJobs,
    sessionAllJobs, sessionRunningJobs, longestGlobalRunningMs, nowTick,
    jobsFetchedAt, subagentLookup, jobController, copiedKey, resolveSessionTitle,
    resolveSessionWorkspacePath, onCopyText, openRenameSession, openWebLinkModal,
    openAnchorMenu, jumpToRunningJobs, onTerminateSubagent, onRefreshInspector,
    onMouseEngagedChange, replayMode = false, initialAgentFilter,
    onAgentFilterChange, onBackToHistory, backToHistoryLabel, onRestoreSession, onDeletePermanent,
  } = props;

  const [levelFilter, setLevelFilter] = useState<LogLevelFilter>("ALL");
  const [logFilter, setLogFilter] = useState("");
  const termViewportRef = useRef<HTMLDivElement | null>(null);
  const [pinnedToBottom, setPinnedToBottom] = useState(!replayMode);
  const [mouseInTerminal, setMouseInTerminal] = useState(false);
  const [pointerDownInTerminal, setPointerDownInTerminal] = useState(false);
  const forceScrollBottomRef = useRef(!replayMode);
  const mouseEngaged = mouseInTerminal || pointerDownInTerminal;

  useEffect(() => {
    onMouseEngagedChange(mouseEngaged);
  }, [mouseEngaged, onMouseEngagedChange]);

  useEffect(() => {
    setLogFilter("");
    setLevelFilter("ALL");
  }, [selectedSession.id]);

  const resolvedAgentFilter: AgentLaneFilter = useMemo(() => {
    if (effectiveAgentFilter === "ALL") return "ALL";
    if (effectiveAgentFilter === "MAIN") {
      return selectedSession.mainSids.length > 0 ? "MAIN" : "ALL";
    }
    const targetShort = shortSid(effectiveAgentFilter);
    const matched = selectedSession.subagents.find(
      (sa) =>
        sa.sessionId === effectiveAgentFilter ||
        sa.sids.some((sid) => sid === effectiveAgentFilter || shortSid(sid) === targetShort)
    );
    return matched ? matched.sessionId : "ALL";
  }, [effectiveAgentFilter, selectedSession.mainSids.length, selectedSession.subagents]);

  useEffect(() => {
    if (effectiveAgentFilter === "MAIN" && selectedSession.mainSids.length === 0) {
      setAgentFilter("ALL");
    }
  }, [effectiveAgentFilter, selectedSession.mainSids.length, setAgentFilter]);

  useEffect(() => {
    if (initialAgentFilter === undefined) return;
    if (initialAgentFilter === "ALL") {
      setAgentFilter("ALL");
      return;
    }
    if (initialAgentFilter === "MAIN") {
      setAgentFilter(selectedSession.mainSids.length > 0 ? "MAIN" : "ALL");
      return;
    }
    const targetShort = shortSid(initialAgentFilter);
    const matched = selectedSession.subagents.find(
      (sa) =>
        sa.sessionId === initialAgentFilter ||
        sa.sids.some((sid) => sid === initialAgentFilter || shortSid(sid) === targetShort)
    );
    setAgentFilter(matched ? matched.sessionId : "ALL");
  }, [
    initialAgentFilter,
    selectedSession.id,
    selectedSession.mainSids.length,
    selectedSession.subagents,
    setAgentFilter,
  ]);

  const handleSelectLane = useCallback(
    (next: AgentLaneFilter) => {
      setAgentFilter(next);
      onAgentFilterChange?.(next);
    },
    [onAgentFilterChange, setAgentFilter]
  );

  useEffect(() => {
    if (replayMode) {
      forceScrollBottomRef.current = false;
      setPinnedToBottom(false);
      if (termViewportRef.current) termViewportRef.current.scrollTop = 0;
      return;
    }
    forceScrollBottomRef.current = true;
    setPinnedToBottom(true);
  }, [selectedSession.id, inspectorTab, replayMode]);

  useEffect(() => {
    if (!pointerDownInTerminal) return;
    const release = () => setPointerDownInTerminal(false);
    window.addEventListener("pointerup", release);
    window.addEventListener("pointercancel", release);
    return () => {
      window.removeEventListener("pointerup", release);
      window.removeEventListener("pointercancel", release);
    };
  }, [pointerDownInTerminal]);

  const sessionLaneJobs = useMemo(
    () =>
      sessionAllJobs.filter((j) =>
        matchesAgentLane(selectedSession, resolvedAgentFilter, j.sessionId)
      ),
    [sessionAllJobs, selectedSession, resolvedAgentFilter]
  );

  const visibleInspectorJobs = useMemo(() => {
    const base = jobsScope === "global" ? bgJobs : sessionLaneJobs;
    const kw = logFilter.trim().toLowerCase();
    if (!kw) return base;
    return base.filter(
      (j) =>
        (j.command ?? j.commandSummary).toLowerCase().includes(kw) ||
        j.commandSummary.toLowerCase().includes(kw) ||
        j.jobId.toLowerCase().includes(kw) ||
        j.nodeId.toLowerCase().includes(kw) ||
        (j.nodeLabel ?? "").toLowerCase().includes(kw) ||
        (j.cwd ?? "").toLowerCase().includes(kw) ||
        String(j.pid ?? "").includes(kw)
    );
  }, [jobsScope, bgJobs, sessionLaneJobs, logFilter]);

  const visibleToolCalls = useMemo(
    () =>
      buildVisibleToolCalls({
        selectedSession,
        toolCalls,
        logsText,
        logFilter,
        effectiveAgentFilter: resolvedAgentFilter,
      }),
    [selectedSession, toolCalls, logsText, logFilter, resolvedAgentFilter]
  );

  const structuredTerminalRows = useMemo(
    () =>
      buildStructuredTerminalRows({
        selectedSession,
        logsText,
        toolCalls,
        logFilter,
        levelFilter,
        effectiveAgentFilter: resolvedAgentFilter,
      }),
    [selectedSession, logsText, toolCalls, logFilter, levelFilter, resolvedAgentFilter]
  );

  useLayoutEffect(() => {
    if (replayMode || inspectorTab === "jobs") return;
    const el = termViewportRef.current;
    if (!el) return;
    if (forceScrollBottomRef.current || (pinnedToBottom && !mouseEngaged)) {
      el.scrollTop = el.scrollHeight;
      forceScrollBottomRef.current = false;
    }
  }, [
    replayMode, visibleToolCalls, structuredTerminalRows,
    inspectorTab, selectedSession.id, pinnedToBottom, mouseEngaged,
  ]);

  const handleTerminalScroll = useCallback((e: React.UIEvent<HTMLDivElement>) => {
    const el = e.currentTarget;
    setPinnedToBottom(el.scrollHeight - el.scrollTop - el.clientHeight <= 24);
  }, []);

  const handleTerminalWheel = useCallback((e: React.WheelEvent<HTMLDivElement>) => {
    if (e.deltaY < 0) setPinnedToBottom(false);
  }, []);

  const scrollToLatest = useCallback(() => {
    forceScrollBottomRef.current = true;
    setPinnedToBottom(true);
    if (termViewportRef.current) {
      termViewportRef.current.scrollTop = termViewportRef.current.scrollHeight;
    }
  }, []);

  return (
    <div className="ws-workbench">
      <SessionInspectorHead
        selectedSession={selectedSession}
        selectedWorkspaceProject={selectedWorkspaceProject}
        globalRunningJobs={globalRunningJobs}
        sessionRunningJobs={sessionRunningJobs}
        longestGlobalRunningMs={longestGlobalRunningMs}
        nowTick={nowTick}
        jobsFetchedAt={jobsFetchedAt}
        copiedKey={copiedKey}
        resolveSessionTitle={resolveSessionTitle}
        resolveSessionWorkspacePath={resolveSessionWorkspacePath}
        onCopyText={onCopyText}
        openRenameSession={openRenameSession}
        openWebLinkModal={openWebLinkModal}
        openAnchorMenu={openAnchorMenu}
        jumpToRunningJobs={jumpToRunningJobs}
        replayMode={replayMode}
        onBackToHistory={onBackToHistory}
        backToHistoryLabel={backToHistoryLabel}
        onRestoreSession={onRestoreSession}
        onDeletePermanent={onDeletePermanent}
      />

      <div key={selectedSession.id} className="ws-terminal-wrap st-stage-in">
        <div className="ws-terminal">
          <div className="ws-terminal__bar">
            <div className="nx-row" style={{ gap: 12 }}>
              <Segmented
                size="sm"
                value={inspectorTab}
                onChange={(next) => {
                  if (!replayMode && next === "jobs" && sessionAllJobs.length === 0 && bgJobs.length > 0) {
                    setJobsScope("global");
                  }
                  setInspectorTab(next as InspectorTab);
                }}
                options={[
                  {
                    value: "tools",
                    label: visibleToolCalls.length > 0 ? `工具调用 ${visibleToolCalls.length}` : "工具调用",
                  },
                  {
                    value: "jobs",
                    label:
                      (jobsScope === "global" ? bgJobs.length : sessionLaneJobs.length) > 0
                        ? `后台进程 ${jobsScope === "global" ? bgJobs.length : sessionLaneJobs.length}`
                        : "后台进程",
                    icon:
                      sessionRunningJobs.length > 0 ||
                      (jobsScope === "global" && globalRunningJobs.length > 0) ? (
                        <span className="ws-term-tab__live-dot" />
                      ) : undefined,
                  },
                  {
                    value: "logs",
                    label: structuredTerminalRows.length > 0 ? `服务日志 ${structuredTerminalRows.length}` : "服务日志",
                  },
                ]}
              />

              {inspectorTab === "jobs" && !replayMode && (
                <div className="ws-lvl-pills nx-fade-in">
                  <button
                    type="button"
                    className={`ws-lvl-pill ${jobsScope === "session" ? "is-active" : ""}`}
                    onClick={() => setJobsScope("session")}
                  >
                    本会话 {sessionLaneJobs.length}
                  </button>
                  <button
                    type="button"
                    className={`ws-lvl-pill ${jobsScope === "global" ? "is-active" : ""}`}
                    onClick={() => setJobsScope("global")}
                  >
                    全部 {bgJobs.length}
                  </button>
                </div>
              )}

              {inspectorTab === "logs" && (
                <div className="ws-lvl-pills nx-fade-in">
                  {(["ALL", "INFO", "WARN", "ERROR"] as LogLevelFilter[]).map((lvl) => (
                    <button
                      key={lvl}
                      type="button"
                      className={`ws-lvl-pill ${levelFilter === lvl ? "is-active" : ""}`}
                      onClick={() => setLevelFilter(lvl)}
                    >
                      {lvl === "ALL" ? "全部" : lvl}
                    </button>
                  ))}
                </div>
              )}
            </div>

            <div className="nx-row">
              <div className="ws-terminal__filter">
                <TextInput
                  size="sm"
                  value={logFilter}
                  onChange={setLogFilter}
                  placeholder={
                    inspectorTab === "tools"
                      ? "筛选工具、路径或命令…"
                      : inspectorTab === "jobs"
                        ? "筛选命令、节点或 PID…"
                        : "筛选日志…"
                  }
                  prefix={<IconSearch size={14} />}
                />
              </div>
              <Button size="sm" variant="ghost" disabled={logBusy} title="刷新" onClick={onRefreshInspector}>
                <IconRefresh size={14} className={logBusy ? "is-spinning" : ""} />
              </Button>
            </div>
          </div>

          <AgentSwimlaneBar
            selectedSession={selectedSession}
            effectiveAgentFilter={resolvedAgentFilter}
            onSelectLane={handleSelectLane}
            bgJobs={bgJobs}
            toolCalls={toolCalls}
            nowTick={nowTick}
            busySid={busySid}
            replayMode={replayMode}
            onTerminateSubagent={onTerminateSubagent}
          />

          <div
            className="ws-term-viewport-wrap"
            onMouseEnter={() => setMouseInTerminal(true)}
            onMouseLeave={() => setMouseInTerminal(false)}
            onPointerDown={() => setPointerDownInTerminal(true)}
          >
            <TabStage activeKey={inspectorTab} order={INSPECTOR_TAB_ORDER} className="ws-term-stage">
              {inspectorTab === "tools" ? (
                <ToolCallsPanel
                  selectedSession={selectedSession}
                  visibleToolCalls={visibleToolCalls}
                  allToolCalls={toolCalls}
                  bgJobs={bgJobs}
                  effectiveAgentFilter={resolvedAgentFilter}
                  subagentLookup={subagentLookup}
                  copiedKey={copiedKey}
                  onCopyText={onCopyText}
                  viewportRef={termViewportRef}
                  onScroll={handleTerminalScroll}
                  onWheel={handleTerminalWheel}
                  loading={logBusy}
                  hasKeywordFilter={Boolean(logFilter.trim())}
                />
              ) : inspectorTab === "jobs" ? (
                <SessionJobsPanel
                  jobs={visibleInspectorJobs}
                  allJobs={bgJobs}
                  toolCalls={toolCalls}
                  emptyHint={
                    jobsScope === "session" && !replayMode && bgJobs.length > 0 ? (
                      <span>
                        当前会话暂无匹配的后台进程（全部节点共有 {bgJobs.length} 条记录，可切换至{" "}
                        <button
                          type="button"
                          className="ws-inline-switch-link"
                          onClick={() => setJobsScope("global")}
                        >
                          全部节点
                        </button>{" "}
                        查看）。
                      </span>
                    ) : resolvedAgentFilter !== "ALL" && sessionAllJobs.length > 0 ? (
                      "该代理泳道暂无后台进程；可切回「全部」查看会话内其他进程。"
                    ) : (
                      "该会话暂无后台进程记录。"
                    )
                  }
                  showProjectBadge={jobsScope === "global"}
                  subagentLookup={subagentLookup}
                  jobController={jobController}
                  nowTick={nowTick}
                  jobsFetchedAt={jobsFetchedAt}
                  copiedKey={copiedKey}
                  onCopyText={onCopyText}
                />
              ) : (
                <SessionLogsPanel
                  rows={structuredTerminalRows}
                  viewportRef={termViewportRef}
                  onScroll={handleTerminalScroll}
                  onWheel={handleTerminalWheel}
                />
              )}
            </TabStage>

            {!replayMode && inspectorTab !== "jobs" && !pinnedToBottom && (
              <button type="button" className="ws-jump-latest nx-fade-in" onClick={scrollToLatest}>
                <IconChevronDown size={14} />
                <span>回到底部跟随</span>
              </button>
            )}
          </div>
        </div>
      </div>
    </div>
  );
});
