import { useMemo, useState } from "react";
import type { TargetItem, ToolCallRecord } from "../../lib/api";
import {
  IconCheck,
  IconCopy,
  IconExternalLink,
  IconFolder,
  IconSubagent,
} from "../../components/Icons";
import { ShellCode } from "../../components/ShellCode";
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

export function HistoryToolCallCard({
  call: tc,
  targetMap,
  copiedKey,
  onCopyText,
  onJumpToReplay,
}: HistoryToolCallCardProps) {
  const [isOpen, setIsOpen] = useState(false);
  const [everOpened, setEverOpened] = useState(false);

  const toggleOpen = () => {
    setEverOpened(true);
    setIsOpen((v) => !v);
  };

  const isErr = tc.status === "error" || Boolean(tc.isError);
  const isRunning = tc.status === "running";
  const durText = isRunning ? "执行中…" : formatDuration(tc.durationMs);
  const shellInfo = useMemo(() => extractShellCommand(tc.tool, tc.args), [tc.tool, tc.args]);
  const formattedArgs = useMemo(
    () => (isOpen ? prettyFormatJsonArgs(tc.args) : ""),
    [isOpen, tc.args]
  );

  const attr = tc.attribution;
  const orchestratorSid = attr?.orchestratorSid || tc.sessionId;
  const isSubagent = Boolean(attr?.isSubagent);
  const laneTarget: AgentLaneFilter = isSubagent ? tc.sessionId : "MAIN";
  const orchTitle =
    attr?.orchestratorTitle?.trim() ||
    (attr?.webChatId ? `对话 ${attr.webChatId.slice(0, 10)}` : `会话 #${shortSid(orchestratorSid)}`);
  const roleName = attr?.agentRole?.trim() || shortSid(tc.sessionId);
  const attributionLabel = isSubagent
    ? `${orchTitle} · 子代理: ${roleName}`
    : `${orchTitle} · 总代理`;

  const wsLabel = resolveWorkspaceLabel(tc.targetId, targetMap);
  const wsHistorical = isHistoricalWorkspace(tc.targetId, targetMap);

  return (
    <div
      className={[
        "ws-tool-card",
        "hist-tool-card",
        isOpen ? "is-open is-expanded" : "",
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
        className="hist-tool-card__head"
        onClick={toggleOpen}
        onKeyDown={(e) => {
          if (e.target !== e.currentTarget) return;
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            toggleOpen();
          }
        }}
      >
        <div className="hist-tool-card__top">
          <div className="hist-tool-card__left">
            <span
              className={`ws-tool-status ${
                isRunning ? "is-running" : isErr ? "is-error" : "is-ok"
              }`}
            >
              {isRunning ? "●" : isErr ? "✕" : "✓"}
            </span>
            <span className={`ws-tool-chip ${toolCategoryClass(tc.tool)}`}>{tc.tool}</span>

            <button
              type="button"
              className={`hist-attr-pill ${isSubagent ? "is-sub" : "is-main"}`}
              title={`点击跳转到「${orchTitle}」${isSubagent ? `子代理 (${roleName})` : "主代理"}历史回放`}
              onClick={(e) => {
                e.stopPropagation();
                onJumpToReplay(orchestratorSid, laneTarget);
              }}
            >
              {isSubagent && <IconSubagent size={12} />}
              <span className="hist-attr-pill__text">{attributionLabel}</span>
              <IconExternalLink size={11} />
            </button>

            <span
              className={`hist-ws-tag ${wsHistorical ? "is-historical" : ""}`.trim()}
              title={wsLabel}
            >
              <IconFolder size={12} />
              <span>{wsLabel}</span>
            </span>
          </div>

          <div className="hist-tool-card__right">
            {durText && <span className="ws-tool-ms">{durText}</span>}
            <span className="ws-tool-time">{formatDateTimeShort(tc.startedAt)}</span>
            <span className={`ws-tool-fold-pill ${isOpen ? "is-open" : ""}`.trim()}>
              {isOpen ? "收起 ▴" : "展开 ▾"}
            </span>
          </div>
        </div>

        <div className="hist-tool-card__preview">
          {shellInfo ? (
            !isOpen && (
              <div className="hist-shell-preview">
                <ShellCode
                  code={
                    shellInfo.command.length > 320
                      ? `${shellInfo.command.slice(0, 320)}…`
                      : shellInfo.command
                  }
                  maxHeight={64}
                />
              </div>
            )
          ) : (
            <div className="hist-file-summary">{summarizeToolArgs(tc.tool, tc.args)}</div>
          )}
        </div>
      </div>

      <Collapse open={isOpen}>
        {isOpen || everOpened ? (
          <div className="ws-tool-card__body">
            <div className="ws-tool-card__rail">
              <div className="ws-tool-timeline">
                <span>▶ 执行于 {formatDateTimeShort(tc.startedAt)}</span>
                {tc.durationMs !== undefined && <span>· 耗时 {formatDuration(tc.durationMs)}</span>}
                {tc.seq !== undefined && <span>· seq #{tc.seq}</span>}
                <span>· sid={tc.sid}</span>
                {tc.upstreamId && <span>· upstream={tc.upstreamId}</span>}
              </div>

              {shellInfo && (
                <div className="hist-shell-expanded">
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
                        {shellInfo.cwd && <span className="ws-tool-timeline">cwd={shellInfo.cwd}</span>}
                        {shellInfo.timeoutMs !== undefined && (
                          <span className="ws-tool-timeline">timeout={shellInfo.timeoutMs}ms</span>
                        )}
                      </>
                    }
                    copyable
                    maxHeight={260}
                    onCopy={(txt) => onCopyText(txt, "已复制执行命令", `htc-cmd-${tc.id}`)}
                  />
                </div>
              )}

              <div className="ws-tool-panes">
                <div className="ws-tool-pane">
                  <div className="ws-tool-pane__head">
                    <span className="ws-tool-pane__title">
                      脱敏参数 JSON (argsPreview)
                      {tc.argsTruncated ? " · 已截断" : ""}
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
                  <pre className="ws-tool-pane__pre">{formattedArgs || "{}"}</pre>
                </div>

                <div className={`ws-tool-pane ${isErr ? "is-err" : ""}`}>
                  <div className="ws-tool-pane__head">
                    <span className="ws-tool-pane__title">
                      {isRunning
                        ? "执行中…"
                        : isErr
                          ? "错误输出 (resultPreview)"
                          : "返回结果 (Zlib 解压还原)"}
                      {tc.resultTruncated ? " · 已截断" : ""}
                    </span>
                    {tc.resultPreview && (
                      <button
                        type="button"
                        className={`ws-tool-pane__copy ${
                          copiedKey === `htc-res-${tc.id}` ? "is-copied" : ""
                        }`.trim()}
                        onClick={() =>
                          onCopyText(tc.resultPreview ?? "", "已复制返回输出", `htc-res-${tc.id}`)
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
                onClick={() => setIsOpen(false)}
              >
                ▴ 收起详情
              </button>
            </div>
          </div>
        ) : null}
      </Collapse>
    </div>
  );
}
