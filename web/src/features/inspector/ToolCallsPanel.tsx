import React, { useCallback, useEffect, useMemo, useState } from "react";
import type { BackgroundJobItem, ToolCallRecord } from "../../lib/api";
import { IconCheck, IconChevronDown, IconCopy } from "../../components/Icons";
import { ShellCode } from "../../components/ShellCode";
import {
  InlineToolSummary,
  JsonHighlightView,
  ToolResultView,
} from "../../components/ToolPayloadView";
import { Collapse, VirtualList } from "../../components/ui";
import {
  buildSubagentDisplayInfoMap,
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

interface ToolCallRowProps {
  tc: ToolCallRecord;
  isOpen: boolean;
  everOpened: boolean;
  hasSubagents: boolean;
  subIndex?: number;
  subShortId?: string;
  subColorIndex?: number;
  subRole?: string;
  copiedField: "args" | "res" | null;
  onToggle: (id: string) => void;
  onCopyText: (text: string, msg: string, inlineKey?: string) => void;
}

const ToolCallRow = React.memo(function ToolCallRow({
  tc,
  isOpen,
  everOpened,
  hasSubagents,
  subIndex,
  subShortId,
  subColorIndex,
  subRole,
  copiedField,
  onToggle,
  onCopyText,
}: ToolCallRowProps) {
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

  const shellInfo = useMemo(
    () => extractShellCall(tc.tool, tc.args),
    [tc.tool, tc.args]
  );

  const inlineSummary = useMemo(() => {
    if (shellInfo) {
      return shellInfo.command.length > 240
        ? `${shellInfo.command.slice(0, 240)}…`
        : shellInfo.command;
    }
    return summarizeToolArgs(tc.tool, tc.args);
  }, [shellInfo, tc.tool, tc.args]);

  const resultBlock = everOpened ? (
    <div className={`st-flush-block ${isErr ? "is-err" : ""}`.trim()}>
      <div className="st-flush-head">
        <div className="st-flush-head__left">
          <span className="st-flush-title">
            {isRunning ? "等待返回…" : isErr ? "错误返回" : "返回结果"}
            {tc.resultTruncated ? " · 已截断至 16KB" : ""}
          </span>
        </div>
        {tc.resultPreview && (
          <div className="st-flush-head__acts">
            <button
              type="button"
              className={`ws-tool-pane__copy ${copiedField === "res" ? "is-copied" : ""}`.trim()}
              onClick={() =>
                onCopyText(tc.resultPreview ?? "", "已复制返回结果", `tc-res-${tc.id}`)
              }
            >
              {copiedField === "res" ? <IconCheck size={12} /> : <IconCopy size={12} />}
              {copiedField === "res" ? "已复制" : "复制"}
            </button>
          </div>
        )}
      </div>
      <ToolResultView
        tool={tc.tool}
        text={tc.resultPreview}
        isError={isErr}
        isRunning={isRunning}
        maxHeight={300}
      />
    </div>
  ) : null;

  return (
    <div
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
        onClick={() => onToggle(tc.id)}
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
          {shellInfo ? (
            <ShellCode code={inlineSummary} inline />
          ) : (
            <InlineToolSummary summary={inlineSummary} />
          )}
        </span>
        <span className="ws-tool-meta">
          {hasSubagents &&
            (subIndex !== undefined ? (
              <span
                className={`ws-agent-tag hue-${subColorIndex ?? 0}`}
                title={`子代理 #${subIndex} (${subShortId ?? ""})`}
              >
                #{subIndex} {subRole ?? ""}
              </span>
            ) : (
              <span className="ws-agent-tag is-main">主控</span>
            ))}
          {durText && <span className={`ws-tool-ms ${msTone}`}>{durText}</span>}
          <span className={`ws-tool-chev ${isOpen ? "is-open" : ""}`.trim()} aria-hidden="true">
            <IconChevronDown size={14} />
          </span>
        </span>
      </button>

      {everOpened && (
        <Collapse open={isOpen}>
          <div className="st-flush-band">
            <div className="st-flush-meta">
              <span>▶ 开始 {formatHHMMSS(tc.startedAt)}</span>
              {tc.endedAt && (
                <span>
                  → {isErr ? "✕ 失败" : "✓ 完成"} {formatHHMMSS(tc.endedAt)}
                </span>
              )}
              {tc.durationMs !== undefined && <span>· 耗时 {formatDuration(tc.durationMs)}</span>}
              <span>· sid={tc.sid}</span>
              {tc.upstreamId && <span>· upstream={tc.upstreamId}</span>}
            </div>

            {shellInfo ? (
              <>
                <div className="st-flush-block">
                  <ShellCode
                    frameless
                    code={shellInfo.command}
                    label={
                      <>
                        <span>完整命令</span>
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
                        {shellInfo.targetId && (
                          <span className="ws-tool-timeline">target={shellInfo.targetId}</span>
                        )}
                      </>
                    }
                    copyable
                    maxHeight={240}
                    onCopy={(txt) => onCopyText(txt, "已复制执行命令", `tc-args-${tc.id}`)}
                  />
                </div>
                {resultBlock}
              </>
            ) : (
              <div className="st-flush-split">
                <div className="st-flush-block">
                  <div className="st-flush-head">
                    <div className="st-flush-head__left">
                      <span className="st-flush-title">
                        调用参数{tc.argsTruncated ? " · 已截断至 16KB" : ""}
                      </span>
                    </div>
                    <div className="st-flush-head__acts">
                      <button
                        type="button"
                        className={`ws-tool-pane__copy ${copiedField === "args" ? "is-copied" : ""}`.trim()}
                        onClick={() =>
                          onCopyText(tc.args, "已复制调用参数", `tc-args-${tc.id}`)
                        }
                      >
                        {copiedField === "args" ? (
                          <IconCheck size={12} />
                        ) : (
                          <IconCopy size={12} />
                        )}
                        {copiedField === "args" ? "已复制" : "复制"}
                      </button>
                    </div>
                  </div>
                  <JsonHighlightView raw={tc.args} maxHeight={300} />
                </div>
                {resultBlock}
              </div>
            )}
          </div>
        </Collapse>
      )}
    </div>
  );
});

const getToolCallKey = (tc: ToolCallRecord) => tc.id;

export const ToolCallsPanel = React.memo(function ToolCallsPanel({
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

  useEffect(() => {
    setExpandedCards({});
  }, [selectedSession.id]);

  const hasSubagents = selectedSession.subagents.length > 0;

  const subInfoMap = useMemo(
    () =>
      hasSubagents
        ? buildSubagentDisplayInfoMap(selectedSession.subagents, bgJobs, allToolCalls)
        : null,
    [hasSubagents, selectedSession.subagents, bgJobs, allToolCalls]
  );

  const handleToggleCard = useCallback((id: string) => {
    setExpandedCards((prev) => ({
      ...prev,
      [id]: !prev[id],
    }));
  }, []);

  const renderToolCall = useCallback(
    (tc: ToolCallRecord) => {
      const isOpen = !!expandedCards[tc.id];
      const everOpened = isOpen || Object.prototype.hasOwnProperty.call(expandedCards, tc.id);
      const tcSub = hasSubagents
        ? subagentLookup.get(tc.sessionId) ?? subagentLookup.get(tc.sid)
        : undefined;
      const subRole = tcSub
        ? (subInfoMap?.get(tcSub.sa.sessionId)?.roleLabel ??
          tcSub.sa.agentRole?.trim() ??
          `子代理 #${tcSub.sa.index}`)
        : undefined;
      const copiedField =
        copiedKey === `tc-args-${tc.id}`
          ? "args"
          : copiedKey === `tc-res-${tc.id}`
            ? "res"
            : null;

      return (
        <ToolCallRow
          tc={tc}
          isOpen={isOpen}
          everOpened={everOpened}
          hasSubagents={hasSubagents}
          subIndex={tcSub?.sa.index}
          subShortId={tcSub?.sa.shortId}
          subColorIndex={tcSub?.sa.colorIndex}
          subRole={subRole}
          copiedField={copiedField}
          onToggle={handleToggleCard}
          onCopyText={onCopyText}
        />
      );
    },
    [expandedCards, hasSubagents, subagentLookup, subInfoMap, copiedKey, handleToggleCard, onCopyText]
  );

  if (visibleToolCalls.length === 0) {
    let emptyHint = "暂无工具调用记录";
    if (loading) {
      emptyHint = "加载中…";
    } else if (hasKeywordFilter) {
      emptyHint = "无匹配记录";
    } else if (effectiveAgentFilter !== "ALL") {
      emptyHint = "该泳道暂无调用记录";
    }
    return <div className="ws-term-empty">{emptyHint}</div>;
  }

  return (
    <VirtualList
      fillHeight
      className="ws-tool-feed"
      items={visibleToolCalls}
      getKey={getToolCallKey}
      renderItem={renderToolCall}
      estimateHeight={43}
      overscan={8}
      viewportRef={viewportRef}
      onScroll={onScroll}
      onWheel={onWheel}
    />
  );
});
