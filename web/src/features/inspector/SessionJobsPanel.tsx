import React from "react";
import { formatByteSize, formatLiveElapsed } from "../../lib/api";
import type { BackgroundJobItem, ToolCallRecord } from "../../lib/api";
import {
  IconCheck,
  IconChevronDown,
  IconCopy,
  IconRefresh,
  IconStop,
} from "../../components/Icons";
import { ShellCode } from "../../components/ShellCode";
import { Collapse } from "../../components/ui";
import {
  resolveSubagentDisplayInfo,
  type SubagentLookupMap,
} from "../workspace/sessionClustering";
import type { JobStreamsController } from "../workspace/useJobStreams";
import {
  computeJobLiveElapsed,
  formatHHMMSS,
  formatPath,
  shortSid,
} from "../workspace/workspaceUtils";

export interface SessionJobsPanelProps {
  jobs: BackgroundJobItem[];
  allJobs: BackgroundJobItem[];
  toolCalls: ToolCallRecord[];
  emptyHint: React.ReactNode;
  showProjectBadge: boolean;
  subagentLookup: SubagentLookupMap;
  jobController: JobStreamsController;
  nowTick: number;
  jobsFetchedAt: number;
  copiedKey: string | null;
  onCopyText: (text: string, msg: string, inlineKey?: string) => void;
}

function formatExitLabel(
  isKilled: boolean,
  isRestarted: boolean,
  exitCode?: number | null,
  reason?: string | null
): string {
  if (isKilled) return "已终止";
  if (isRestarted) return "服务重启中断";
  if (exitCode !== null && exitCode !== undefined) return `exit ${exitCode}`;
  return reason || "已退出";
}

export function SessionJobsPanel({
  jobs,
  allJobs,
  toolCalls,
  emptyHint,
  showProjectBadge,
  subagentLookup,
  jobController,
  nowTick,
  jobsFetchedAt,
  copiedKey,
  onCopyText,
}: SessionJobsPanelProps) {
  const {
    expandedJobs,
    jobStreams,
    killingJobs,
    jobPreRefs,
    pullJobOutput,
    toggleJobExpand,
    handleKillJob,
    setJobFollowBottom,
  } = jobController;

  if (jobs.length === 0) {
    return <div className="ws-term-empty">{emptyHint}</div>;
  }

  return (
    <div className="ws-tool-feed ws-jobs-feed">
      {jobs.map((job) => {
        const isOpen = !!expandedJobs[job.jobId];
        const stream = jobStreams[job.jobId];
        const fullCommand =
          stream?.command || job.command || job.commandSummary || "(后台命令)";
        const effStatus = stream?.status === "exited" ? "exited" : job.status;
        const isRunning = effStatus === "running";
        const effExitCode = stream?.exitCode !== undefined ? stream.exitCode : job.exitCode;
        const effReason =
          stream?.terminatedReason !== undefined
            ? stream.terminatedReason
            : job.terminatedReason;
        const isKilled = effReason === "killed";
        const isRestarted = effReason === "server_restarted";
        const isErr =
          !isRunning &&
          (isKilled ||
            isRestarted ||
            (effExitCode !== null && effExitCode !== undefined && effExitCode !== 0) ||
            Boolean(effReason && effExitCode === null));
        const liveMs = computeJobLiveElapsed(job, nowTick, jobsFetchedAt);
        const timerLabel = formatLiveElapsed(liveMs, isRunning);
        const subMatch = job.sessionId
          ? subagentLookup.get(job.sessionId) ?? subagentLookup.get(shortSid(job.sessionId))
          : undefined;
        const subDisplay = subMatch
          ? resolveSubagentDisplayInfo(subMatch.sa, allJobs, toolCalls)
          : null;
        const nodeTag = job.nodeId === "local" ? "local" : job.nodeLabel || job.nodeId;
        const totalBytes = stream
          ? Math.max(stream.totalBytes, job.totalBytes)
          : job.totalBytes;
        const killing = Boolean(killingJobs[job.jobId]);

        return (
          <div
            key={`${job.nodeId}:${job.jobId}:${job.startedAtMs ?? 0}`}
            className={[
              "ws-tool-card",
              "ws-job-card",
              isRunning ? "is-running" : "",
              isErr ? "is-error" : "",
              isOpen ? "is-open is-expanded" : "",
            ]
              .filter(Boolean)
              .join(" ")}
          >
            <div
              role="button"
              tabIndex={0}
              aria-expanded={isOpen}
              className="ws-tool-card__head ws-job-card__head"
              onClick={() => toggleJobExpand(job)}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  toggleJobExpand(job);
                }
              }}
            >
              <span
                className={`job-disclose-tri is-compact ${isOpen ? "is-open" : ""}`}
                aria-hidden="true"
              >
                ▸
              </span>

              <span
                className={`ws-tool-status ${
                  isRunning ? "is-running" : isErr ? "is-error" : "is-ok"
                }`}
              >
                {isRunning ? "●" : isErr ? "✕" : "✓"}
              </span>

              <span className="ws-job-id-chip">{job.jobId}</span>

              <span className="ws-tool-summary ws-job-cmd">
                <ShellCode code={fullCommand} inline />
              </span>

              <span className="ws-tool-meta ws-job-meta">
                {subMatch && subDisplay && (
                  <span
                    className={`ws-agent-tag hue-${subMatch.sa.colorIndex}`}
                    title={`由子代理 #${subMatch.sa.index} (${subMatch.sa.shortId}) 启动`}
                  >
                    子代理 #{subMatch.sa.index} · {subDisplay.roleLabel}
                  </span>
                )}

                {showProjectBadge && (job.targetLabel || job.targetId) && (
                  <span className="ws-job-badge">{job.targetLabel || job.targetId}</span>
                )}

                <span className="ws-job-badge is-origin">
                  {job.origin === "promoted_bash" ? "超时转后台" : "后台任务"}
                </span>

                <span className="ws-job-badge">
                  {nodeTag}
                  {job.pid ? ` · PID ${job.pid}` : ""}
                </span>

                {!isRunning && (
                  <span
                    className={`ws-job-exit ${
                      isKilled || isRestarted ? "is-warn" : isErr ? "is-err" : "is-ok"
                    }`}
                  >
                    {formatExitLabel(isKilled, isRestarted, effExitCode, effReason)}
                  </span>
                )}

                <span className={`ws-job-timer ${isRunning ? "is-running" : ""}`}>
                  {timerLabel}
                </span>

                {isRunning && (
                  <button
                    type="button"
                    className="ws-job-kill-btn"
                    disabled={killing}
                    title="终止该后台进程及其派生子进程树"
                    onClick={(e) => {
                      void handleKillJob(job, e);
                    }}
                  >
                    <IconStop size={12} />
                    <span>{killing ? "终止中…" : "终止"}</span>
                  </button>
                )}

                <span className="job-fold-zone is-compact">
                  <span className="job-fold-sep" aria-hidden="true" />
                  <button
                    type="button"
                    className={`job-fold-btn is-compact ${isOpen ? "is-open" : ""}`}
                    aria-expanded={isOpen}
                    title={isOpen ? "收起任务详情" : "展开查看完整命令与输出流"}
                    onClick={(e) => {
                      e.stopPropagation();
                      toggleJobExpand(job);
                    }}
                    onKeyDown={(e) => {
                      e.stopPropagation();
                    }}
                  >
                    <span>{isOpen ? "收起" : "展开"}</span>
                    <span className="job-fold-btn__caret" aria-hidden="true">
                      {isOpen ? "▴" : "▾"}
                    </span>
                  </button>
                </span>
              </span>
            </div>

            <Collapse open={isOpen}>
              <div className="ws-tool-card__body ws-job-drawer">
                <div className="job-drawer-rail">
                  <div className="job-cmd-panel">
                    <ShellCode
                      code={fullCommand}
                      label="执行的完整命令 (Command)"
                      meta={
                        job.cwd ? (
                          <span className="ws-tool-timeline">cwd={formatPath(job.cwd)}</span>
                        ) : undefined
                      }
                      copyable
                      maxHeight={210}
                      onCopy={(txt) => onCopyText(txt, "已复制完整命令")}
                    />
                  </div>

                  <div className="job-subpanel">
                    <div className="job-subpanel__head">
                      <div className="job-subpanel__title-wrap">
                        <span className="job-subpanel__title">
                          标准输出 / 错误流 (stdout &amp; stderr)
                        </span>
                        <span className="ws-tool-timeline job-subpanel__timeline">
                          {job.startedAtMs ? (
                            <span>启动 {formatHHMMSS(job.startedAtMs)}</span>
                          ) : null}
                          <span>· 输出 {formatByteSize(totalBytes)}</span>
                          {job.fromHistory && <span>· 历史库持久化</span>}
                          {stream?.spillCapped && (
                            <span className="ws-job-capped">· 已达 10 MB 落盘上限</span>
                          )}
                        </span>
                      </div>

                      <div className="ws-job-drawer__acts">
                        {stream && !stream.followBottom && (
                          <button
                            type="button"
                            className="ws-tool-pane__copy is-accent"
                            onClick={() => setJobFollowBottom(job.jobId, true, true)}
                          >
                            <IconChevronDown size={12} />
                            贴底跟随
                          </button>
                        )}
                        <button
                          type="button"
                          className="ws-tool-pane__copy"
                          disabled={Boolean(stream?.loading)}
                          onClick={() => {
                            void pullJobOutput(job.jobId, stream?.nextOffset ?? 0);
                          }}
                        >
                          <IconRefresh
                            size={12}
                            className={stream?.loading ? "is-spinning" : ""}
                          />
                          刷新
                        </button>
                        {stream?.text && (
                          <button
                            type="button"
                            className={`ws-tool-pane__copy ${copiedKey === `job-${job.jobId}` ? "is-copied" : ""}`.trim()}
                            onClick={() =>
                              onCopyText(stream.text, "已复制进程详情日志", `job-${job.jobId}`)
                            }
                          >
                            {copiedKey === `job-${job.jobId}` ? (
                              <IconCheck size={12} />
                            ) : (
                              <IconCopy size={12} />
                            )}
                            {copiedKey === `job-${job.jobId}` ? "已复制" : "复制日志"}
                          </button>
                        )}
                      </div>
                    </div>

                    <pre
                      ref={(el) => {
                        jobPreRefs.current[job.jobId] = el;
                      }}
                      className="ws-job-pre job-term-pre"
                      onScroll={(e) => {
                        const el = e.currentTarget;
                        const atBottom =
                          el.scrollHeight - el.scrollTop - el.clientHeight <= 24;
                        setJobFollowBottom(job.jobId, atBottom);
                      }}
                    >
                      {stream?.text
                        ? stream.text
                        : stream?.loading
                          ? "正在拉取实时输出…"
                          : isRunning
                            ? "（进程正在后台运行，暂未产生标准输出…）"
                            : "（该进程未产生文本输出）"}
                    </pre>
                  </div>
                </div>

                <button
                  type="button"
                  className="job-drawer-foot-fold"
                  onClick={() => toggleJobExpand(job)}
                >
                  <span aria-hidden="true">▴</span>
                  <span>收起任务详情</span>
                </button>
              </div>
            </Collapse>
          </div>
        );
      })}
    </div>
  );
}
