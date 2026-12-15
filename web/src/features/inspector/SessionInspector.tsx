import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { formatLiveElapsed } from "../../lib/api";
import type {
  BackgroundJobItem,
  TargetItem,
  ToolCallRecord,
} from "../../lib/api";
import {
  IconChevronDown,
  IconRefresh,
  IconSearch,
  IconSubagent,
  IconX,
} from "../../components/Icons";
import {
  Button,
  Segmented,
  TabStage,
  TextInput,
} from "../../components/ui";
import { buildStructuredTerminalRows, buildVisibleToolCalls } from "../workspace/logParser";
import {
  matchesAgentLane,
  resolveSubagentDisplayInfo,
  type SubagentLookupMap,
} from "../workspace/sessionClustering";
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
import { computeSubagentElapsed } from "../workspace/workspaceUtils";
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
  openAnchorMenu: (
    e: React.MouseEvent<HTMLButtonElement>,
    menu: NonNullable<ContextMenuState>
  ) => void;
  jumpToRunningJobs: (preferGlobalStage?: boolean) => void;
  onTerminateSubagent: (sa: SubagentMember, e?: React.MouseEvent) => Promise<void>;
  onRefreshInspector: () => void;
  onMouseEngagedChange: (engaged: boolean) => void;
}

export function SessionInspector({
  selectedSession,
  selectedWorkspaceProject,
  inspectorTab,
  setInspectorTab,
  jobsScope,
  setJobsScope,
  effectiveAgentFilter,
  setAgentFilter,
  toolCalls,
  logsText,
  logBusy,
  busySid,
  bgJobs,
  globalRunningJobs,
  sessionAllJobs,
  sessionRunningJobs,
  longestGlobalRunningMs,
  nowTick,
  jobsFetchedAt,
  subagentLookup,
  jobController,
  copiedKey,
  resolveSessionTitle,
  resolveSessionWorkspacePath,
  onCopyText,
  openRenameSession,
  openWebLinkModal,
  openAnchorMenu,
  jumpToRunningJobs,
  onTerminateSubagent,
  onRefreshInspector,
  onMouseEngagedChange,
}: SessionInspectorProps) {
  const [levelFilter, setLevelFilter] = useState<LogLevelFilter>("ALL");
  const [logFilter, setLogFilter] = useState("");
  const termViewportRef = useRef<HTMLDivElement | null>(null);
  const [pinnedToBottom, setPinnedToBottom] = useState(true);
  const [mouseInTerminal, setMouseInTerminal] = useState(false);
  const [pointerDownInTerminal, setPointerDownInTerminal] = useState(false);
  const forceScrollBottomRef = useRef(true);

  const mouseEngaged = mouseInTerminal || pointerDownInTerminal;

  useEffect(() => {
    onMouseEngagedChange(mouseEngaged);
  }, [mouseEngaged, onMouseEngagedChange]);

  useEffect(() => {
    forceScrollBottomRef.current = true;
    setPinnedToBottom(true);
  }, [selectedSession.id, inspectorTab]);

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
        matchesAgentLane(selectedSession, effectiveAgentFilter, j.sessionId)
      ),
    [sessionAllJobs, selectedSession, effectiveAgentFilter]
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
        effectiveAgentFilter,
      }),
    [selectedSession, toolCalls, logsText, logFilter, effectiveAgentFilter]
  );

  const structuredTerminalRows = useMemo(
    () =>
      buildStructuredTerminalRows({
        selectedSession,
        logsText,
        toolCalls,
        logFilter,
        levelFilter,
        effectiveAgentFilter,
      }),
    [selectedSession, logsText, toolCalls, logFilter, levelFilter, effectiveAgentFilter]
  );

  useLayoutEffect(() => {
    if (inspectorTab === "jobs") return;
    const el = termViewportRef.current;
    if (!el) return;
    if (forceScrollBottomRef.current || (pinnedToBottom && !mouseEngaged)) {
      el.scrollTop = el.scrollHeight;
      forceScrollBottomRef.current = false;
    }
  }, [
    visibleToolCalls,
    structuredTerminalRows,
    inspectorTab,
    selectedSession.id,
    pinnedToBottom,
    mouseEngaged,
  ]);

  const handleTerminalScroll = useCallback((e: React.UIEvent<HTMLDivElement>) => {
    const el = e.currentTarget;
    const distFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    setPinnedToBottom(distFromBottom <= 24);
  }, []);

  const handleTerminalWheel = useCallback((e: React.WheelEvent<HTMLDivElement>) => {
    if (e.deltaY < 0) {
      setPinnedToBottom(false);
    }
  }, []);

  const scrollToLatest = useCallback(() => {
    forceScrollBottomRef.current = true;
    setPinnedToBottom(true);
    const el = termViewportRef.current;
    if (el) {
      el.scrollTop = el.scrollHeight;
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
      />

      <div key={selectedSession.id} className="ws-terminal-wrap st-stage-in">
        <div className="ws-terminal">
          <div className="ws-terminal__bar">
            <div className="nx-row" style={{ gap: 12 }}>
              <Segmented
                value={inspectorTab}
                onChange={(next) => {
                  if (next === "jobs" && sessionAllJobs.length === 0 && bgJobs.length > 0) {
                    setJobsScope("global");
                  }
                  setInspectorTab(next as InspectorTab);
                }}
                options={[
                  {
                    value: "tools",
                    label: `工具调用 (${visibleToolCalls.length})`,
                  },
                  {
                    value: "jobs",
                    label: `后台进程 (${jobsScope === "global" ? bgJobs.length : sessionLaneJobs.length})`,
                    icon:
                      sessionRunningJobs.length > 0 ||
                      (jobsScope === "global" && globalRunningJobs.length > 0) ? (
                        <span className="ws-term-tab__live-dot" />
                      ) : undefined,
                  },
                  {
                    value: "logs",
                    label: `运行日志 (${structuredTerminalRows.length})`,
                  },
                ]}
              />

              {inspectorTab === "jobs" && (
                <div className="ws-lvl-pills vgo-fade-in">
                  <button
                    type="button"
                    className={`ws-lvl-pill ${jobsScope === "session" ? "is-active" : ""}`}
                    onClick={() => setJobsScope("session")}
                  >
                    当前会话 ({sessionLaneJobs.length})
                  </button>
                  <button
                    type="button"
                    className={`ws-lvl-pill ${jobsScope === "global" ? "is-active" : ""}`}
                    onClick={() => setJobsScope("global")}
                  >
                    全部节点 ({bgJobs.length})
                  </button>
                </div>
              )}

              {inspectorTab === "logs" && (
                <div className="ws-lvl-pills vgo-fade-in">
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
              {inspectorTab !== "jobs" && (mouseEngaged || !pinnedToBottom) && (
                <span className="ws-term-paused vgo-fade-in">
                  {mouseEngaged ? "鼠标悬停 · 已暂停滚动" : "已暂停自动跟随"}
                </span>
              )}
              <div className="ws-terminal__filter">
                <TextInput
                  size="sm"
                  value={logFilter}
                  onChange={(val) => setLogFilter(val)}
                  placeholder={
                    inspectorTab === "tools"
                      ? "筛选工具、路径或命令…"
                      : inspectorTab === "jobs"
                        ? "筛选命令、节点或 PID…"
                        : "筛选日志内容…"
                  }
                  prefix={<IconSearch size={14} />}
                />
              </div>
              <Button
                size="sm"
                variant="ghost"
                disabled={logBusy}
                title="刷新"
                onClick={onRefreshInspector}
              >
                <IconRefresh size={14} className={logBusy ? "is-spinning" : ""} />
              </Button>
            </div>
          </div>

          {selectedSession.subagents.length > 0 && (
            <div className="ws-agent-lanes" role="toolbar" aria-label="主控与子代理泳道筛选">
              <button
                type="button"
                className={`ws-lane-pill ${effectiveAgentFilter === "ALL" ? "is-active" : ""}`}
                onClick={() => setAgentFilter("ALL")}
              >
                <IconSubagent size={13} />
                <span>全部 ({selectedSession.subagents.length + 1})</span>
              </button>

              <button
                type="button"
                className={`ws-lane-pill ${effectiveAgentFilter === "MAIN" ? "is-active" : ""}`}
                onClick={() => setAgentFilter("MAIN")}
              >
                <span className="ws-lane-pill__dot is-main" />
                <span>主控</span>
              </button>

              {selectedSession.subagents.map((sa) => {
                const isLaneActive = effectiveAgentFilter === sa.sessionId;
                const { roleLabel, actionHint } = resolveSubagentDisplayInfo(
                  sa,
                  bgJobs,
                  toolCalls
                );
                const elapsed = formatLiveElapsed(computeSubagentElapsed(sa, nowTick), true);

                return (
                  <div
                    key={sa.sessionId}
                    className={`ws-lane-pill ws-lane-pill--sub hue-${sa.colorIndex} ${
                      isLaneActive ? "is-active" : ""
                    }`}
                  >
                    <button
                      type="button"
                      className="ws-lane-pill__btn"
                      title={
                        actionHint
                          ? `子代理 #${sa.index} (${sa.shortId})\n${actionHint}`
                          : `子代理 #${sa.index} (${sa.shortId})`
                      }
                      onClick={() =>
                        setAgentFilter((prev) => (prev === sa.sessionId ? "ALL" : sa.sessionId))
                      }
                    >
                      <span
                        className={`ws-subagent-dot hue-${sa.colorIndex} ${
                          sa.active ? "is-active" : ""
                        }`}
                      />
                      <span className="ws-lane-pill__name">
                        #{sa.index} {roleLabel}
                      </span>
                      <span className="ws-lane-pill__time">{elapsed}</span>
                    </button>
                    {sa.active && (
                      <button
                        type="button"
                        className="ws-lane-pill__kill"
                        disabled={busySid === sa.sessionId}
                        title={`中断子代理 #${sa.index} (${sa.shortId}) 的连接`}
                        onClick={(e) => {
                          void onTerminateSubagent(sa, e);
                        }}
                      >
                        <IconX size={12} />
                      </button>
                    )}
                  </div>
                );
              })}
            </div>
          )}

          <div
            className="ws-term-viewport-wrap"
            onMouseEnter={() => setMouseInTerminal(true)}
            onMouseLeave={() => setMouseInTerminal(false)}
            onPointerDown={() => setPointerDownInTerminal(true)}
          >
            <TabStage
              activeKey={inspectorTab}
              order={INSPECTOR_TAB_ORDER}
              className="ws-term-stage"
            >
              {inspectorTab === "tools" ? (
                <ToolCallsPanel
                  selectedSession={selectedSession}
                  visibleToolCalls={visibleToolCalls}
                  allToolCalls={toolCalls}
                  bgJobs={bgJobs}
                  effectiveAgentFilter={effectiveAgentFilter}
                  subagentLookup={subagentLookup}
                  copiedKey={copiedKey}
                  onCopyText={onCopyText}
                  viewportRef={termViewportRef}
                  onScroll={handleTerminalScroll}
                  onWheel={handleTerminalWheel}
                />
              ) : inspectorTab === "jobs" ? (
                <SessionJobsPanel
                  jobs={visibleInspectorJobs}
                  allJobs={bgJobs}
                  toolCalls={toolCalls}
                  emptyHint={
                    jobsScope === "session" && bgJobs.length > 0 ? (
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
                    ) : effectiveAgentFilter !== "ALL" && sessionAllJobs.length > 0 ? (
                      "该代理泳道暂无后台进程；可切回「全部」查看会话内其他进程。"
                    ) : (
                      "暂无后台进程；当 AI 启动长耗时任务或前台命令超过默认超时自动转入后台时，进程与实时输出流会展示在这里。"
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

            {inspectorTab !== "jobs" && !pinnedToBottom && (
              <button
                type="button"
                className="ws-jump-latest vgo-fade-in"
                onClick={scrollToLatest}
              >
                <IconChevronDown size={14} />
                <span>回到底部跟随</span>
              </button>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
