import React, { useEffect, useMemo, useState } from "react";
import type { TargetItem, ToolCallRecord } from "../../lib/api";
import {
  IconCheck,
  IconChevronDown,
  IconCopy,
  IconExternalLink,
} from "../../components/Icons";
import { ShellCode } from "../../components/ShellCode";
import {
  InlineToolSummary,
  JsonHighlightView,
  ToolResultView,
} from "../../components/ToolPayloadView";
import { Collapse } from "../../components/ui";
import type { AgentLaneFilter } from "../workspace/workspaceTypes";
import {
  formatDuration,
  shortSid,
  summarizeToolArgs,
  toolCategoryClass,
} from "../workspace/workspaceUtils";
import {
  extractShellCommand,
  formatDateTimeShort,
  isHistoricalWorkspace,
  prettyFormatJsonArgs,
  resolveWorkspaceLabel,
} from "./historyUtils";

export interface HistoryToolCallCardProps {
  call: ToolCallRecord;
  targetMap: Map<string, TargetItem>;
  copiedKey: string | null;
  onCopyText: (text: string, msg: string, inlineKey?: string) => void;
  onJumpToReplay: (orchestratorSid: string, lane: AgentLaneFilter) => void;
}

export const HistoryToolCallCard = React.memo(function HistoryToolCallCard({
  call: tc,
  targetMap,
  copiedKey,
  onCopyText,
  onJumpToReplay,
}: HistoryToolCallCardProps) {
  const [isOpen, setIsOpen] = useState(false);
  const [everOpened, setEverOpened] = useState(false);
  const [confirmReplay, setConfirmReplay] = useState(false);

  useEffect(() => {
    if (!isOpen) setConfirmReplay(false);
  }, [isOpen]);

  useEffect(() => {
    if (!confirmReplay) return;
    const t = window.setTimeout(() => setConfirmReplay(false), 3500);
    return () => window.clearTimeout(t);
  }, [confirmReplay]);

  const toggleOpen = () => {
    setEverOpened(true);
    setIsOpen((v) => !v);
  };

  const isErr = tc.status === "error" || Boolean(tc.isError);
  const isRunning = tc.status === "running";
  const durText = isRunning ? "运行中" : formatDuration(tc.durationMs);
  const shellInfo = useMemo(() => extractShellCommand(tc.tool, tc.args), [tc.tool, tc.args]);
  const formattedArgs = useMemo(
    () => (isOpen || everOpened ? prettyFormatJsonArgs(tc.args) : ""),
    [isOpen, everOpened, tc.args]
  );

  const attr = tc.attribution;
  const orchestratorSid = attr?.orchestratorSid || tc.sessionId;
  const isSubagent = Boolean(attr?.isSubagent);
  const laneTarget: AgentLaneFilter = isSubagent ? tc.sessionId : "MAIN";
  const orchTitle =
    attr?.orchestratorTitle?.trim() ||
    (attr?.webChatId ? `#${attr.webChatId.slice(0, 8)}` : `#${shortSid(orchestratorSid)}`);
  const roleName = attr?.agentRole?.trim() || shortSid(tc.sessionId);
  const sourceLabel = isSubagent ? `${orchTitle} · ${roleName}` : orchTitle;

  const wsLabel = resolveWorkspaceLabel(tc.targetId, targetMap);
  const wsHistorical = isHistoricalWorkspace(tc.targetId, targetMap);

  const inlineSummary = useMemo(() => {
    if (shellInfo) {
      return shellInfo.command.length > 220
        ? `${shellInfo.command.slice(0, 220)}…`
        : shellInfo.command;
    }
    return summarizeToolArgs(tc.tool, tc.args);
  }, [shellInfo, tc.tool, tc.args]);

  return (
    <div
      className={[
        "htc-row",
        isOpen ? "is-open" : "",
        isErr ? "is-error" : "",
        isRunning ? "is-running" : "",
      ]
        .filter(Boolean)
        .join(" ")}
    >
      <div
        role="button"
        tabIndex={0}
        aria-expanded={isOpen}
        className="htc-row__head"
        onClick={toggleOpen}
        onKeyDown={(e) => {
          if (e.target !== e.currentTarget) return;
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            toggleOpen();
          }
        }}
      >
        <div className="htc-row__main">
          <span
            className={`htc-dot ${isRunning ? "is-running" : isErr ? "is-error" : "is-ok"}`}
            aria-hidden="true"
          />

          <div className="htc-row__content">
            <div className="htc-row__line1">
              <span className={`htc-verb ${toolCategoryClass(tc.tool)} ${isErr ? "is-error" : ""}`.trim()}>
                {tc.tool}
              </span>
              <span className="htc-summary">
                {shellInfo ? (
                  <ShellCode code={inlineSummary} inline />
                ) : (
                  <InlineToolSummary summary={inlineSummary} />
                )}
              </span>
            </div>

            <div className="htc-row__line2">
              <span className={`htc-ws ${wsHistorical ? "is-historical" : ""}`.trim()}>
                {wsLabel}
              </span>
              <span className="htc-sep" aria-hidden="true">·</span>
              <span className="hlj-source-text" title={sourceLabel}>
                {sourceLabel}
              </span>
              {tc.upstreamId && (
                <>
                  <span className="htc-sep" aria-hidden="true">·</span>
                  <span className="htc-mono">{tc.upstreamId}</span>
                </>
              )}
            </div>
          </div>
        </div>

        <div className="htc-row__aside">
          {durText && <span className={`htc-dur ${isRunning ? "is-running" : ""}`}>{durText}</span>}
          <span className="htc-time">{formatDateTimeShort(tc.startedAt)}</span>
          <IconChevronDown
            size={14}
            className={`htc-chev ${isOpen ? "is-open" : ""}`.trim()}
            aria-hidden="true"
          />
        </div>
      </div>

      {everOpened && (
        <Collapse open={isOpen}>
          <div className="htc-drawer">
            <div className="htc-drawer__meta">
              <div className="htc-drawer__meta-left">
                <span>{formatDateTimeShort(tc.startedAt)}</span>
                {tc.durationMs !== undefined && <span>· {formatDuration(tc.durationMs)}</span>}
                {tc.seq !== undefined && <span>· #{tc.seq}</span>}
                <span>· sid={tc.sid}</span>
                {shellInfo?.cwd && <span>· cwd={shellInfo.cwd}</span>}
                {shellInfo?.timeoutMs !== undefined && (
                  <span>· timeout={shellInfo.timeoutMs}ms</span>
                )}
              </div>
              <button
                type="button"
                className={`hlj-replay-btn ${confirmReplay ? "is-confirming" : ""}`.trim()}
                title={
                  confirmReplay
                    ? "再次点击确认前往关联会话回放"
                    : `前往「${sourceLabel}」历史回放（需二次点击确认）`
                }
                onClick={() => {
                  if (!confirmReplay) {
                    setConfirmReplay(true);
                    return;
                  }
                  setConfirmReplay(false);
                  onJumpToReplay(orchestratorSid, laneTarget);
                }}
              >
                <span>{confirmReplay ? "确认前往回放？" : "查看会话回放"}</span>
                <IconExternalLink size={11} />
              </button>
            </div>

            {shellInfo && (
              <div className="htc-pane">
                <div className="htc-pane__head">
                  <span className="htc-pane__title">
                    完整命令{tc.argsTruncated ? " · 已截断" : ""}
                  </span>
                  <button
                    type="button"
                    className={`ws-tool-pane__copy ${
                      copiedKey === `htc-cmd-${tc.id}` ? "is-copied" : ""
                    }`.trim()}
                    onClick={() =>
                      onCopyText(shellInfo.command, "已复制执行命令", `htc-cmd-${tc.id}`)
                    }
                  >
                    {copiedKey === `htc-cmd-${tc.id}` ? (
                      <IconCheck size={12} />
                    ) : (
                      <IconCopy size={12} />
                    )}
                    <span>{copiedKey === `htc-cmd-${tc.id}` ? "已复制" : "复制"}</span>
                  </button>
                </div>
                <ShellCode frameless code={shellInfo.command} maxHeight={220} />
              </div>
            )}

            <div className="htc-split">
              <div className="htc-pane">
                <div className="htc-pane__head">
                  <span className="htc-pane__title">
                    脱敏参数{tc.argsTruncated ? " · 已截断" : ""}
                  </span>
                  <button
                    type="button"
                    className={`ws-tool-pane__copy ${
                      copiedKey === `htc-args-${tc.id}` ? "is-copied" : ""
                    }`.trim()}
                    onClick={() =>
                      onCopyText(formattedArgs || tc.args, "已复制调用参数", `htc-args-${tc.id}`)
                    }
                  >
                    {copiedKey === `htc-args-${tc.id}` ? (
                      <IconCheck size={12} />
                    ) : (
                      <IconCopy size={12} />
                    )}
                    <span>{copiedKey === `htc-args-${tc.id}` ? "已复制" : "复制"}</span>
                  </button>
                </div>
                <JsonHighlightView raw={tc.args} maxHeight={300} />
              </div>

              <div className={`htc-pane ${isErr ? "is-err" : ""}`.trim()}>
                <div className="htc-pane__head">
                  <span className="htc-pane__title">
                    {isRunning ? "等待返回" : isErr ? "错误输出" : "返回结果"}
                    {tc.resultTruncated ? " · 已截断" : ""}
                  </span>
                  {tc.resultPreview && (
                    <button
                      type="button"
                      className={`ws-tool-pane__copy ${
                        copiedKey === `htc-res-${tc.id}` ? "is-copied" : ""
                      }`.trim()}
                      onClick={() =>
                        onCopyText(tc.resultPreview ?? "", "已复制返回结果", `htc-res-${tc.id}`)
                      }
                    >
                      {copiedKey === `htc-res-${tc.id}` ? (
                        <IconCheck size={12} />
                      ) : (
                        <IconCopy size={12} />
                      )}
                      <span>{copiedKey === `htc-res-${tc.id}` ? "已复制" : "复制"}</span>
                    </button>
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
            </div>
          </div>
        </Collapse>
      )}
    </div>
  );
});
