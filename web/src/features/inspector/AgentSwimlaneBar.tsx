import React, { useMemo } from "react";
import { formatLiveElapsed } from "../../lib/api";
import type { BackgroundJobItem, ToolCallRecord } from "../../lib/api";
import { IconSubagent, IconX } from "../../components/Icons";
import { buildSubagentDisplayInfoMap } from "../workspace/sessionClustering";
import type {
  AgentLaneFilter,
  LogicalSession,
  SubagentMember,
} from "../workspace/workspaceTypes";
import {
  computeSubagentElapsed,
  isSubagentLiveRunning,
  shortSid,
} from "../workspace/workspaceUtils";

export interface AgentSwimlaneBarProps {
  selectedSession: LogicalSession;
  effectiveAgentFilter: AgentLaneFilter;
  onSelectLane: (next: AgentLaneFilter) => void;
  bgJobs: BackgroundJobItem[];
  toolCalls: ToolCallRecord[];
  nowTick: number;
  busySid: string | null;
  replayMode?: boolean;
  onTerminateSubagent?: (sa: SubagentMember, e?: React.MouseEvent) => Promise<void>;
}

export const AgentSwimlaneBar = React.memo(function AgentSwimlaneBar({
  selectedSession,
  effectiveAgentFilter,
  onSelectLane,
  bgJobs,
  toolCalls,
  nowTick,
  busySid,
  replayMode = false,
  onTerminateSubagent,
}: AgentSwimlaneBarProps) {
  const displayInfoMap = useMemo(
    () => buildSubagentDisplayInfoMap(selectedSession.subagents, bgJobs, toolCalls),
    [selectedSession.subagents, bgJobs, toolCalls]
  );

  const orderedSubagents = useMemo(() => {
    return selectedSession.subagents
      .map((sa) => {
        const info = displayInfoMap.get(sa.sessionId);
        const roleLabel = info?.roleLabel ?? sa.agentRole?.trim() ?? `子代理 #${sa.index}`;
        const actionHint = info?.actionHint ?? "";
        const hasRunningJob = info?.hasRunningJob ?? false;
        const isLive = isSubagentLiveRunning(sa, nowTick, hasRunningJob);
        return { sa, roleLabel, actionHint, hasRunningJob, isLive };
      })
      .sort((a, b) => {
        if (a.isLive !== b.isLive) return a.isLive ? -1 : 1;
        if (a.sa.active !== b.sa.active) return a.sa.active ? -1 : 1;
        if (b.sa.lastSeen !== a.sa.lastSeen) return b.sa.lastSeen - a.sa.lastSeen;
        if (b.sa.startedAt !== a.sa.startedAt) return b.sa.startedAt - a.sa.startedAt;
        return b.sa.index - a.sa.index;
      });
  }, [selectedSession.subagents, displayInfoMap, nowTick]);

  if (selectedSession.subagents.length === 0) return null;

  return (
    <div className="ws-agent-lanes" role="toolbar" aria-label="主控与子代理泳道筛选">
      <button
        type="button"
        className={`ws-lane-pill ${effectiveAgentFilter === "ALL" ? "is-active" : ""}`}
        onClick={() => onSelectLane("ALL")}
      >
        <IconSubagent size={13} />
        <span>
          全部 ({selectedSession.subagents.length + (selectedSession.mainSids.length > 0 ? 1 : 0)})
        </span>
      </button>

      {selectedSession.mainSids.length > 0 && (
        <button
          type="button"
          className={`ws-lane-pill ${effectiveAgentFilter === "MAIN" ? "is-active" : ""}`}
          onClick={() => onSelectLane(effectiveAgentFilter === "MAIN" ? "ALL" : "MAIN")}
        >
          <span className="ws-lane-pill__dot is-main" />
          <span>主控</span>
        </button>
      )}

      {orderedSubagents.map(({ sa, roleLabel, actionHint, isLive }) => {
        const isLaneActive =
          effectiveAgentFilter === sa.sessionId ||
          sa.sids.includes(effectiveAgentFilter) ||
          (effectiveAgentFilter !== "ALL" &&
            effectiveAgentFilter !== "MAIN" &&
            sa.sids.some((sid) => shortSid(sid) === shortSid(effectiveAgentFilter)));
        const elapsed = formatLiveElapsed(computeSubagentElapsed(sa, nowTick, isLive), true);
        const isSubBusy =
          busySid === sa.sessionId || (busySid !== null && sa.sids.includes(busySid));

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
              onClick={() => onSelectLane(isLaneActive ? "ALL" : sa.sessionId)}
            >
              <span
                className={`ws-subagent-dot hue-${sa.colorIndex} ${isLive ? "is-active" : ""}`}
              />
              <span className="ws-lane-pill__name">
                #{sa.index} {roleLabel}
              </span>
              {sa.sids.length > 1 && (
                <span className="ws-lane-pill__time" title={`聚合 ${sa.sids.length} 条子连接`}>
                  ×{sa.sids.length}
                </span>
              )}
              <span className="ws-lane-pill__time">{elapsed}</span>
            </button>
            {sa.active && !replayMode && onTerminateSubagent && (
              <button
                type="button"
                className="ws-lane-pill__kill"
                disabled={isSubBusy}
                title={`结束子代理 #${sa.index} (${sa.shortId}) 的连接（保留历史轨迹）`}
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
  );
});
