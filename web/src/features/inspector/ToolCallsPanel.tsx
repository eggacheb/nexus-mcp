import React, { useMemo, useState } from "react";
import type { BackgroundJobItem, ToolCallRecord } from "../../lib/api";
import { IconCheck, IconCopy } from "../../components/Icons";
import { ShellCode } from "../../components/ShellCode";
import { Collapse } from "../../components/ui";
import {
  resolveSubagentDisplayInfo,
  type SubagentLookupMap,
} from "../workspace/sessionClustering";
import type { AgentLaneFilter, LogicalSession } from "../workspace/workspaceTypes";
import {
  formatDuration,
  formatHHMMSS,
  formatPath,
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
  loading?: boolean;
  hasKeywordFilter?: boolean;
}

interface ExtractedShellCall {
  command: string;
  cwd?: string;
  timeoutMs?: number;
  targetId?: string;
}

function extractShellCall(tool: string, argsJson?: string | null): ExtractedShellCall | null {
  if (tool !== "bash" && tool !== "job_start") return null;
  const raw = typeof argsJson === "string" ? argsJson : "";
  try {
    const parsed: unknown = JSON.parse(raw);
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
      const obj = parsed as Record<string, unknown>;
      if (typeof obj.command === "string") {
        return {
          command: obj.command,
          cwd: typeof obj.cwd === "string" && obj.cwd ? formatPath(obj.cwd) : undefined,
          timeoutMs: typeof obj.timeout_ms === "number" ? obj.timeout_ms : undefined,
          targetId: typeof obj.target_id === "string" && obj.target_id ? obj.target_id : undefined,
        };
      }
    }
  } catch {
    // 若超大参数在 16 KiB 处截断导致 JSON 末尾未闭合，用 JSON 字符串转义回退提取完整可见段
    const m = /"command"\s*:\s*"((?:\\.|[^"\\])*)/.exec(raw);
    if (m) {
      let decoded = m[1];
      try {
        decoded = JSON.parse(`"${m[1]}"`) as string;
      } catch {
        decoded = m[1].replace(/\\n/g, "\n").replace(/\\t/g, "\t").replace(/\\"/g, '"');
      }
      return { command: decoded };
    }
  }
  return null;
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
  loading = false,
  hasKeywordFilter = false,
}: ToolCallsPanelProps) {
  const [expandedCards, setExpandedCards] = useState<Record<string, boolean>>({});
  const subRoleMap = useMemo(() => {
    const m = new Map<string, string>();
    for (const sa of selectedSession.subagents) {
      const role = resolveSubagentDisplayInfo(sa, bgJobs, allToolCalls).roleLabel;
      m.set(sa.sessionId, role);
      m.set(sa.shortId, role);
    }
    return m;
  }, [selectedSession.subagents, bgJobs, allToolCalls]);

  if (visibleToolCalls.length === 0) {
    let emptyHint =
      "暂无工具调用记录；当 AI 调用读写、搜索或命令工具后，每条调用会持久化在历史库并展示在这里。";
    if (loading) {
      emptyHint = "正在加载工具调用记录…";
    } else if (hasKeywordFilter) {
      emptyHint = "未找到匹配当前筛选关键词的工具调用记录；可清空筛选框查看全部。";
    } else if (effectiveAgentFilter !== "ALL") {
      emptyHint = "该代理泳道暂无匹配的工具调用记录；可切回「全部」查看完整协作时间线。";
    }
    return <div className="ws-term-empty">{emptyHint}</div>;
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
        const everOpened = isOpen || Object.prototype.hasOwnProperty.call(expandedCards, tc.id);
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
          ? (subRoleMap.get(tcSub.sa.sessionId) ??
            resolveSubagentDisplayInfo(tcSub.sa, bgJobs, allToolCalls).roleLabel)
          : "";
        const shellInfo = extractShellCall(tc.tool, tc.args);
        const inlineShellSummary =
          shellInfo && shellInfo.command.length > 240
            ? `${shellInfo.command.slice(0, 240)}…`
            : shellInfo?.command;

        const toggleCard = () =>
          setExpandedCards((prev) => ({
            ...prev,
            [tc.id]: !prev[tc.id],
          }));
        const collapseCard = () =>
          setExpandedCards((prev) => ({
            ...prev,
            [tc.id]: false,
          }));

        return (
          <div
            key={tc.id}
            className={[
              "ws-tool-card",
              isOpen ? "is-open is-expanded" : "",
              isErr ? "is-error" : "",
              isRunning ? "is-running" : "",
            ]
              .filter(Boolean)
              .join(" ")}
          >
            <button
              type="button"
              className="ws-tool-card__head"
              aria-expanded={isOpen}
              onClick={toggleCard}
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
              <span className="ws-tool-summary">
                {inlineShellSummary !== undefined ? (
                  <ShellCode code={inlineShellSummary} inline />
                ) : (
                  summarizeToolArgs(tc.tool, tc.args)
                )}
              </span>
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
                <span className={`ws-tool-fold-pill ${isOpen ? "is-open" : ""}`.trim()}>
                  {isOpen ? "收起 ▴" : "展开 ▾"}
                </span>
              </span>
            </button>

            <Collapse open={isOpen}>
              {everOpened ? (
                <div className="ws-tool-card__body">
                  <div className="ws-tool-card__rail">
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

                    <div
                      className={`ws-tool-panes ${shellInfo ? "ws-tool-panes--stacked" : ""}`.trim()}
                    >
                      {shellInfo ? (
                        <ShellCode
                          code={shellInfo.command}
                          label={
                            <>
                              <span>完整执行命令 (Command)</span>
                              {tc.argsTruncated && <span> · 已截断至 16KB</span>}
                            </>
                          }
                          meta={
                            <>
                              {shellInfo.cwd && (
                                <span className="ws-tool-timeline">cwd={shellInfo.cwd}</span>
                              )}
                              {shellInfo.timeoutMs !== undefined && (
                                <span className="ws-tool-timeline">
                                  timeout={shellInfo.timeoutMs}ms
                                </span>
                              )}
                            </>
                          }
                          copyable
                          maxHeight={260}
                          onCopy={(txt) => onCopyText(txt, "已复制执行命令", `tc-args-${tc.id}`)}
                        />
                      ) : (
                        <div className="ws-tool-pane">
                          <div className="ws-tool-pane__head">
                            <span className="ws-tool-pane__title">
                              原始参数 (Arguments)
                              {tc.argsTruncated ? " · 已截断至 16KB" : ""}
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
                      )}

                      <div className={`ws-tool-pane ${isErr ? "is-err" : ""}`}>
                        <div className="ws-tool-pane__head">
                          <span className="ws-tool-pane__title">
                            {isRunning
                              ? "等待返回…"
                              : isErr
                                ? "错误返回 (Error)"
                                : "返回结果 (Result)"}
                            {tc.resultTruncated ? " · 已截断至 16KB" : ""}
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

                  <div className="ws-tool-card__foot">
                    <button
                      type="button"
                      className="ws-tool-collapse-bar"
                      onClick={collapseCard}
                    >
                      ▴ 收起调用详情
                    </button>
                  </div>
                </div>
              ) : null}
            </Collapse>
          </div>
        );
      })}
    </div>
  );
}
