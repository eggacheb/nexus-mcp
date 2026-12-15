import React, { useState } from "react";
import type { BackgroundJobItem, ToolCallRecord } from "../../lib/api";
import { IconCheck, IconChevronDown, IconCopy } from "../../components/Icons";
import { Collapse } from "../../components/ui";
import {
  resolveSubagentDisplayInfo,
  type SubagentLookupMap,
} from "../workspace/sessionClustering";
import type { AgentLaneFilter, LogicalSession } from "../workspace/workspaceTypes";
import {
  formatDuration,
  formatHHMMSS,
  summarizeToolArgs,
  toolCategoryClass,
} from "../workspace/workspaceUtils";

export interface ToolCallsPanelProps {
  selectedSession: LogicalSession;
  visibleToolCalls: ToolCallRecord[];
  allToolCalls: ToolCallRecord[];
  bgJobs: BackgroundJobItem[];
  effectiveAgentFilter: AgentLaneFilter;
  subagentLookup: SubagentLookupMap;
  copiedKey: string | null;
  onCopyText: (text: string, msg: string, inlineKey?: string) => void;
  viewportRef: React.RefObject<HTMLDivElement | null>;
  onScroll: React.UIEventHandler<HTMLDivElement>;
  onWheel: React.WheelEventHandler<HTMLDivElement>;
}

export function ToolCallsPanel({
  selectedSession,
  visibleToolCalls,
  allToolCalls,
  bgJobs,
  effectiveAgentFilter,
  subagentLookup,
  copiedKey,
  onCopyText,
  viewportRef,
  onScroll,
  onWheel,
}: ToolCallsPanelProps) {
  const [expandedCards, setExpandedCards] = useState<Record<string, boolean>>({});

  if (visibleToolCalls.length === 0) {
    return (
      <div className="ws-term-empty">
        {effectiveAgentFilter !== "ALL"
          ? "该代理泳道暂无匹配的工具调用记录；可切回「全部」查看完整协作时间线。"
          : "暂无工具调用记录；当 AI 调用读写、搜索或命令工具后，每条命令会以独立起止行展示在这里。"}
      </div>
    );
  }

  return (
    <div
      ref={viewportRef}
      className="ws-tool-feed"
      onScroll={onScroll}
      onWheel={onWheel}
    >
      {visibleToolCalls.map((tc) => {
        const isOpen = !!expandedCards[tc.id];
        const isErr = tc.status === "error" || tc.isError;
        const isRunning = tc.status === "running";
        const durText = isRunning ? "执行中…" : formatDuration(tc.durationMs);
        const msTone =
          tc.durationMs === undefined
            ? ""
            : tc.durationMs < 120
              ? "is-fast"
              : tc.durationMs < 1500
                ? "is-mid"
                : "is-slow";
        const tcSub =
          selectedSession.subagents.length > 0
            ? subagentLookup.get(tc.sessionId) ?? subagentLookup.get(tc.sid)
            : undefined;
        const tcSubRole = tcSub
          ? resolveSubagentDisplayInfo(tcSub.sa, bgJobs, allToolCalls).roleLabel
          : "";

        return (
          <div
            key={tc.id}
            className={[
              "ws-tool-card",
              isErr ? "is-error" : "",
              isRunning ? "is-running" : "",
            ]
              .filter(Boolean)
              .join(" ")}
          >
            <button
              type="button"
              className="ws-tool-card__head"
              onClick={() =>
                setExpandedCards((prev) => ({
                  ...prev,
                  [tc.id]: !prev[tc.id],
                }))
              }
            >
              <span
                className={`ws-tool-status ${
                  isRunning ? "is-running" : isErr ? "is-error" : "is-ok"
                }`}
              >
                {isRunning ? "●" : isErr ? "✕" : "✓"}
              </span>
              <span className="ws-tool-time">{formatHHMMSS(tc.startedAt)}</span>
              <span className={`ws-tool-chip ${toolCategoryClass(tc.tool)}`}>{tc.tool}</span>
              <span className="ws-tool-summary">{summarizeToolArgs(tc.tool, tc.args)}</span>
              <span className="ws-tool-meta">
                {selectedSession.subagents.length > 0 &&
                  (tcSub ? (
                    <span
                      className={`ws-agent-tag hue-${tcSub.sa.colorIndex}`}
                      title={`子代理 #${tcSub.sa.index} (${tcSub.sa.shortId})`}
                    >
                      #{tcSub.sa.index} {tcSubRole}
                    </span>
                  ) : (
                    <span className="ws-agent-tag is-main">主控</span>
                  ))}
                {durText && <span className={`ws-tool-ms ${msTone}`}>{durText}</span>}
                <span className={`ws-tool-chev ${isOpen ? "is-open" : ""}`}>
                  <IconChevronDown size={14} />
                </span>
              </span>
            </button>

            <Collapse open={isOpen}>
              <div className="ws-tool-card__body">
                <div className="ws-tool-timeline">
                  <span>▶ 开始 {formatHHMMSS(tc.startedAt)}</span>
                  {tc.endedAt && (
                    <span>
                      → {isErr ? "✕ 失败" : "✓ 完成"} {formatHHMMSS(tc.endedAt)}
                    </span>
                  )}
                  {tc.durationMs !== undefined && (
                    <span>· 耗时 {formatDuration(tc.durationMs)}</span>
                  )}
                  <span>· sid={tc.sid}</span>
                  {tc.upstreamId && <span>· upstream={tc.upstreamId}</span>}
                </div>

                <div className="ws-tool-panes">
                  <div className="ws-tool-pane">
                    <div className="ws-tool-pane__head">
                      <span>
                        原始参数 (Arguments)
                        {tc.argsTruncated ? " · 已截断至 4KB" : ""}
                      </span>
                      <button
                        type="button"
                        className={`ws-tool-pane__copy ${copiedKey === `tc-args-${tc.id}` ? "is-copied" : ""}`.trim()}
                        onClick={() =>
                          onCopyText(tc.args, "已复制调用参数", `tc-args-${tc.id}`)
                        }
                      >
                        {copiedKey === `tc-args-${tc.id}` ? (
                          <IconCheck size={12} />
                        ) : (
                          <IconCopy size={12} />
                        )}
                        {copiedKey === `tc-args-${tc.id}` ? "已复制" : "复制"}
                      </button>
                    </div>
                    <pre className="ws-tool-pane__pre">{tc.args || "{}"}</pre>
                  </div>

                  <div className={`ws-tool-pane ${isErr ? "is-err" : ""}`}>
                    <div className="ws-tool-pane__head">
                      <span>
                        {isRunning
                          ? "等待返回…"
                          : isErr
                            ? "错误返回 (Error)"
                            : "返回结果 (Result)"}
                        {tc.resultTruncated ? " · 已截断至 4KB" : ""}
                      </span>
                      {tc.resultPreview && (
                        <button
                          type="button"
                          className={`ws-tool-pane__copy ${copiedKey === `tc-res-${tc.id}` ? "is-copied" : ""}`.trim()}
                          onClick={() =>
                            onCopyText(
                              tc.resultPreview ?? "",
                              "已复制返回结果",
                              `tc-res-${tc.id}`
                            )
                          }
                        >
                          {copiedKey === `tc-res-${tc.id}` ? (
                            <IconCheck size={12} />
                          ) : (
                            <IconCopy size={12} />
                          )}
                          {copiedKey === `tc-res-${tc.id}` ? "已复制" : "复制"}
                        </button>
                      )}
                    </div>
                    <pre className="ws-tool-pane__pre">
                      {isRunning ? "命令正在执行中…" : tc.resultPreview || "(无文本输出)"}
                    </pre>
                  </div>
                </div>
              </div>
            </Collapse>
          </div>
        );
      })}
    </div>
  );
}
