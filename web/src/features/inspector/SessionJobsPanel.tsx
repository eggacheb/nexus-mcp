import React, { useCallback, useMemo, useState } from "react";
import { formatByteSize, formatLiveElapsed } from "../../lib/api";
import type { BackgroundJobItem, ToolCallRecord } from "../../lib/api";
import {
  IconCheck,
  IconChevronDown,
  IconCopy,
  IconRefresh,
  IconStop,
} from "../../components/Icons";
import { stripAnsi } from "../../components/AnsiText";
import { ShellCode } from "../../components/ShellCode";
import { Collapse, VirtualList } from "../../components/ui";
import { JobConsoleStream } from "../jobs/JobConsoleStream";
import {
  buildSubagentDisplayInfoMap,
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

function summarizeFirstLine(cmd: string): { firstLine: string; lineCount: number } {
  const lines = cmd.split(/\r?\n/);
  const firstNonEmpty = lines.find((l) => l.trim().length > 0)?.trim() ?? cmd.trim();
  const clipped = firstNonEmpty.length > 180 ? `${firstNonEmpty.slice(0, 180)}…` : firstNonEmpty;
  return { firstLine: clipped || "(后台命令)", lineCount: lines.length };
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

function computeConsoleHeight(text: string): number {
  if (!text) return 92;
  const lineCount = text.split("\n").length;
  return Math.max(96, Math.min(300, lineCount * 22 + 34));
}

interface SessionJobRowProps {
  job: BackgroundJobItem;
  isOpen: boolean;
  everOpened: boolean;
  stream?: JobStreamsController["jobStreams"][string];
  killing: boolean;
  showProjectBadge: boolean;
  subIndex?: number;
  subShortId?: string;
  subRole?: string;
  nowTick: number;
  jobsFetchedAt: number;
  copiedCmd: boolean;
  copiedOut: boolean;
  onToggle: (job: BackgroundJobItem) => void;
  onKill: (job: BackgroundJobItem, e: React.MouseEvent) => void;
  onPull: (jobId: string, offset: number) => void;
  onCopyText: (text: string, msg: string, inlineKey?: string) => void;
}

const SessionJobRow = React.memo(function SessionJobRow({
  job,
  isOpen,
  everOpened,
  stream,
  killing,
  showProjectBadge,
  subIndex,
  subShortId,
  subRole,
  nowTick,
  jobsFetchedAt,
  copiedCmd,
  copiedOut,
  onToggle,
  onKill,
  onPull,
  onCopyText,
}: SessionJobRowProps) {
  const [cmdExpanded, setCmdExpanded] = useState(false);

  const fullCommand =
    stream?.command || job.command || job.commandSummary || "(后台命令)";
  const { firstLine, lineCount } = useMemo(
    () => summarizeFirstLine(fullCommand),
    [fullCommand]
  );

  const effStatus = stream?.status === "exited" ? "exited" : job.status;
  const isRunning = effStatus === "running";
  const effExitCode = stream?.exitCode !== undefined ? stream.exitCode : job.exitCode;
  const effReason =
    stream?.terminatedReason !== undefined ? stream.terminatedReason : job.terminatedReason;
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
  const totalBytes = stream ? Math.max(stream.totalBytes, job.totalBytes) : job.totalBytes;
  const exitLabel = !isRunning
    ? formatExitLabel(isKilled, isRestarted, effExitCode, effReason)
    : "";
  const consoleHeight = useMemo(
    () => computeConsoleHeight(stream?.text ?? ""),
    [stream?.text]
  );

  return (
    <div
      className={[
        "hlj-row",
        isOpen ? "is-open" : "",
        isRunning ? "is-running" : "",
        isErr ? "is-error" : "",
      ]
        .filter(Boolean)
        .join(" ")}
    >
      <div
        role="button"
        tabIndex={0}
        aria-expanded={isOpen}
        className="hlj-row__head"
        onClick={() => onToggle(job)}
        onKeyDown={(e) => {
          if (e.target !== e.currentTarget) return;
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            onToggle(job);
          }
        }}
      >
        <div className="hlj-row__main">
          <span
            className={`hlj-dot ${isRunning ? "is-running" : isErr ? "is-error" : "is-ok"}`}
            aria-hidden="true"
          />

          <div className="hlj-row__body">
            <div className="hlj-row__line1">
              <span className="hlj-cmd">
                <ShellCode code={firstLine} inline />
              </span>
              {lineCount > 1 && <span className="hlj-lines-tag">{lineCount} 行</span>}
              {isErr && exitLabel && <span className="hlj-exit-tag is-err">{exitLabel}</span>}
            </div>

            <div className="hlj-row__line2">
              <span className="hlj-id">{job.jobId}</span>
              {subIndex !== undefined && (
                <>
                  <span className="htc-sep" aria-hidden="true">·</span>
                  <span title={`子代理 #${subIndex} (${subShortId ?? ""})`}>
                    #{subIndex} {subRole ?? ""}
                  </span>
                </>
              )}
              {showProjectBadge && (job.targetLabel || job.targetId) && (
                <>
                  <span className="htc-sep" aria-hidden="true">·</span>
                  <span>{job.targetLabel || job.targetId}</span>
                </>
              )}
              {job.nodeId !== "local" && (
                <>
                  <span className="htc-sep" aria-hidden="true">·</span>
                  <span>{job.nodeLabel || job.nodeId}</span>
                </>
              )}
              {isRunning && job.pid ? (
                <>
                  <span className="htc-sep" aria-hidden="true">·</span>
                  <span className="hlj-mono">PID {job.pid}</span>
                </>
              ) : null}
              {totalBytes > 0 && (
                <>
                  <span className="htc-sep" aria-hidden="true">·</span>
                  <span className="hlj-mono">{formatByteSize(totalBytes)}</span>
                </>
              )}
              {job.origin === "promoted_bash" && (
                <>
                  <span className="htc-sep" aria-hidden="true">·</span>
                  <span>超时转后台</span>
                </>
              )}
            </div>
          </div>
        </div>

        <div className="hlj-row__aside">
          <span className={`hlj-dur ${isRunning ? "is-running" : ""}`}>{timerLabel}</span>
          {job.startedAtMs ? (
            <span className="hlj-time">{formatHHMMSS(job.startedAtMs)}</span>
          ) : null}
          {isRunning && (
            <button
              type="button"
              className="hlj-kill-btn"
              disabled={killing}
              title="终止该后台进程及其子进程树"
              onClick={(e) => onKill(job, e)}
            >
              <IconStop size={11} />
              <span>{killing ? "终止中…" : "终止"}</span>
            </button>
          )}
          <IconChevronDown
            size={14}
            className={`htc-chev ${isOpen ? "is-open" : ""}`.trim()}
            aria-hidden="true"
          />
        </div>
      </div>

      {everOpened && (
        <Collapse open={isOpen}>
          <div className="hlj-drawer">
            {/* Compact 1-Line Collapsible Command Strip */}
            <div className={`hlj-cmd-strip ${cmdExpanded ? "is-expanded" : ""}`.trim()}>
              <button
                type="button"
                className="hlj-cmd-strip__toggle"
                aria-expanded={cmdExpanded}
                onClick={() => setCmdExpanded((v) => !v)}
              >
                <span className="hlj-cmd-strip__prompt" aria-hidden="true">$</span>
                <span className="hlj-cmd-strip__preview">
                  {firstLine}
                </span>
                <span className="hlj-cmd-strip__hint">
                  {lineCount > 1 ? `${lineCount} 行` : job.cwd ? formatPath(job.cwd) : "命令"}
                  <IconChevronDown
                    size={12}
                    className={`htc-chev ${cmdExpanded ? "is-open" : ""}`.trim()}
                  />
                </span>
              </button>
              <button
                type="button"
                className={`ws-tool-pane__copy ${copiedCmd ? "is-copied" : ""}`.trim()}
                onClick={() => onCopyText(fullCommand, "已复制命令", `job-cmd-${job.jobId}`)}
              >
                {copiedCmd ? <IconCheck size={12} /> : <IconCopy size={12} />}
                <span>{copiedCmd ? "已复制" : "复制"}</span>
              </button>
            </div>

            {cmdExpanded && (
              <div className="hlj-cmd-full">
                {job.cwd && (
                  <div className="hlj-cmd-full__meta">
                    <span>cwd={formatPath(job.cwd)}</span>
                    {job.pid ? <span>· PID {job.pid}</span> : null}
                  </div>
                )}
                <ShellCode frameless code={fullCommand} maxHeight={220} />
              </div>
            )}

            {/* Output-First Virtualized ANSI Console */}
            <div className="hlj-console-section">
              <div className="htc-pane__head">
                <div className="hlj-pane-meta">
                  <span className="htc-pane__title">标准输出</span>
                  {exitLabel && (
                    <span className={`hlj-exit-tag ${isErr ? "is-err" : "is-ok"}`}>
                      {exitLabel}
                    </span>
                  )}
                  {totalBytes > 0 && (
                    <span className="hlj-pane-sub">{formatByteSize(totalBytes)}</span>
                  )}
                  {job.startedAtMs ? (
                    <span className="hlj-pane-sub">{formatHHMMSS(job.startedAtMs)}</span>
                  ) : null}
                </div>
                <div className="hlj-pane-acts">
                  <button
                    type="button"
                    className="ws-tool-pane__copy"
                    disabled={Boolean(stream?.loading)}
                    onClick={() => onPull(job.jobId, stream?.nextOffset ?? 0)}
                  >
                    <IconRefresh
                      size={12}
                      className={stream?.loading ? "is-spinning" : ""}
                    />
                    <span>刷新</span>
                  </button>
                  {stream?.text && (
                    <button
                      type="button"
                      className={`ws-tool-pane__copy ${copiedOut ? "is-copied" : ""}`.trim()}
                      onClick={() =>
                        onCopyText(stripAnsi(stream.text), "已复制输出", `job-out-${job.jobId}`)
                      }
                    >
                      {copiedOut ? <IconCheck size={12} /> : <IconCopy size={12} />}
                      <span>{copiedOut ? "已复制" : "复制"}</span>
                    </button>
                  )}
                </div>
              </div>

              <div className="hlj-console-box" style={{ height: consoleHeight }}>
                <JobConsoleStream
                  jobId={job.jobId}
                  text={stream?.text ?? ""}
                  loading={Boolean(stream?.loading)}
                  isRunning={isRunning}
                  spillCapped={Boolean(stream?.spillCapped)}
                  totalBytes={stream?.totalBytes}
                  nextOffset={stream?.nextOffset}
                  onPullLatest={() => onPull(job.jobId, stream?.nextOffset ?? 0)}
                />
              </div>
            </div>
          </div>
        </Collapse>
      )}
    </div>
  );
});

const getJobRowKey = (job: BackgroundJobItem) =>
  `${job.nodeId}:${job.jobId}:${job.startedAtMs ?? 0}`;

export const SessionJobsPanel = React.memo(function SessionJobsPanel({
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
    pullJobOutput,
    toggleJobExpand,
    handleKillJob,
  } = jobController;

  const [openedHistory, setOpenedHistory] = useState<Record<string, boolean>>({});

  // Single O(N) pass for all referenced subagents (eliminates 64 * O(N log N) per-tick scan)
  const subInfoMap = useMemo(() => {
    const uniqueSubs = new Map<string, NonNullable<ReturnType<SubagentLookupMap["get"]>>["sa"]>();
    for (const job of jobs) {
      if (!job.sessionId) continue;
      const m = subagentLookup.get(job.sessionId) ?? subagentLookup.get(shortSid(job.sessionId));
      if (m && !uniqueSubs.has(m.sa.sessionId)) {
        uniqueSubs.set(m.sa.sessionId, m.sa);
      }
    }
    if (uniqueSubs.size === 0) return null;
    return buildSubagentDisplayInfoMap(Array.from(uniqueSubs.values()), allJobs, toolCalls);
  }, [jobs, subagentLookup, allJobs, toolCalls]);

  const handleToggle = useCallback(
    (job: BackgroundJobItem) => {
      setOpenedHistory((prev) => (prev[job.jobId] ? prev : { ...prev, [job.jobId]: true }));
      toggleJobExpand(job);
    },
    [toggleJobExpand]
  );

  const handleKill = useCallback(
    (job: BackgroundJobItem, e: React.MouseEvent) => {
      void handleKillJob(job, e);
    },
    [handleKillJob]
  );

  const handlePull = useCallback(
    (jobId: string, offset: number) => {
      void pullJobOutput(jobId, offset);
    },
    [pullJobOutput]
  );

  const renderJobRow = useCallback(
    (job: BackgroundJobItem) => {
      const isOpen = Boolean(expandedJobs[job.jobId]);
      const everOpened = isOpen || Boolean(openedHistory[job.jobId]);
      const stream = jobStreams[job.jobId];
      const effStatus = stream?.status === "exited" ? "exited" : job.status;
      const isRunning = effStatus === "running";
      const subMatch = job.sessionId
        ? subagentLookup.get(job.sessionId) ?? subagentLookup.get(shortSid(job.sessionId))
        : undefined;
      const subRole = subMatch
        ? (subInfoMap?.get(subMatch.sa.sessionId)?.roleLabel ??
          subMatch.sa.agentRole?.trim() ??
          `子代理 #${subMatch.sa.index}`)
        : undefined;

      return (
        <SessionJobRow
          job={job}
          isOpen={isOpen}
          everOpened={everOpened}
          stream={stream}
          killing={Boolean(killingJobs[job.jobId])}
          showProjectBadge={showProjectBadge}
          subIndex={subMatch?.sa.index}
          subShortId={subMatch?.sa.shortId}
          subRole={subRole}
          nowTick={isRunning ? nowTick : 0}
          jobsFetchedAt={isRunning ? jobsFetchedAt : 0}
          copiedCmd={copiedKey === `job-cmd-${job.jobId}`}
          copiedOut={copiedKey === `job-out-${job.jobId}`}
          onToggle={handleToggle}
          onKill={handleKill}
          onPull={handlePull}
          onCopyText={onCopyText}
        />
      );
    },
    [
      expandedJobs,
      openedHistory,
      jobStreams,
      killingJobs,
      showProjectBadge,
      subagentLookup,
      subInfoMap,
      nowTick,
      jobsFetchedAt,
      copiedKey,
      handleToggle,
      handleKill,
      handlePull,
      onCopyText,
    ]
  );

  if (jobs.length === 0) {
    return <div className="ws-term-empty">{emptyHint}</div>;
  }

  return (
    <VirtualList
      fillHeight
      className="ws-jobs-vlist"
      items={jobs}
      getKey={getJobRowKey}
      renderItem={renderJobRow}
      estimateHeight={62}
      overscan={6}
    />
  );
});
