import React, { useCallback, useEffect, useMemo, useState } from "react";
import { formatByteSize, formatLiveElapsed, type BackgroundJobItem } from "../../lib/api";
import {
  IconActivity,
  IconCheck,
  IconChevronDown,
  IconCopy,
  IconExternalLink,
  IconRefresh,
  IconSearch,
} from "../../components/Icons";
import { stripAnsi } from "../../components/AnsiText";
import { ShellCode } from "../../components/ShellCode";
import {
  Card,
  Collapse,
  EmptyState,
  PaginationBar,
  Segmented,
  TextInput,
  VirtualList,
  useToast,
} from "../../components/ui";
import { JobConsoleStream } from "../jobs/JobConsoleStream";
import type { JobStreamsController } from "../workspace/useJobStreams";
import type { AgentLaneFilter, LogicalSession } from "../workspace/workspaceTypes";
import {
  computeJobLiveElapsed,
  formatPath,
  shortSid,
} from "../workspace/workspaceUtils";
import { formatDateTimeShort } from "./historyUtils";

type JobFilterStatus = "all" | "running" | "exited" | "failed";

const LIFECYCLE_PAGE_SIZE = 30;

export interface HistoryLifecyclePanelProps {
  bgJobs: BackgroundJobItem[];
  sessions: LogicalSession[];
  jobController: JobStreamsController;
  nowTick: number;
  jobsFetchedAt: number;
  resolveSessionTitle: (s: LogicalSession) => string;
  onOpenReplay: (orchestratorSid: string, lane?: AgentLaneFilter) => void;
  onAfterLifecycleMutate: () => void;
}

interface OwnerMeta {
  orchestratorSid: string;
  title: string;
  lane: AgentLaneFilter;
  roleLabel?: string;
}

function summarizeFirstLine(cmd: string): { firstLine: string; lineCount: number } {
  const lines = cmd.split(/\r?\n/);
  const firstNonEmpty = lines.find((l) => l.trim().length > 0)?.trim() ?? cmd.trim();
  const clipped = firstNonEmpty.length > 180 ? `${firstNonEmpty.slice(0, 180)}…` : firstNonEmpty;
  return { firstLine: clipped || "(后台任务)", lineCount: lines.length };
}

function computeConsoleHeight(text: string): number {
  if (!text) return 92;
  const lineCount = text.split("\n").length;
  return Math.max(96, Math.min(300, lineCount * 22 + 34));
}

function getJobExitInfo(
  job: BackgroundJobItem,
  stream?: JobStreamsController["jobStreams"][string]
) {
  const effStatus = stream?.status === "exited" ? "exited" : job.status;
  const isRunning = effStatus === "running";
  const exitCode = stream?.exitCode !== undefined ? stream.exitCode : job.exitCode;
  const reason =
    stream?.terminatedReason !== undefined ? stream.terminatedReason : job.terminatedReason;
  const isErr =
    !isRunning &&
    (reason === "killed" ||
      reason === "server_restarted" ||
      (exitCode !== null && exitCode !== undefined && exitCode !== 0) ||
      Boolean(reason && exitCode === null));

  let exitLabel = "";
  if (!isRunning) {
    if (reason === "killed") exitLabel = "已终止";
    else if (reason === "server_restarted") exitLabel = "服务重启中断";
    else if (exitCode !== null && exitCode !== undefined) exitLabel = `exit ${exitCode}`;
    else if (reason) exitLabel = reason;
  }

  return { isRunning, isErr, exitCode, reason, exitLabel };
}

interface HistoryJobRowProps {
  job: BackgroundJobItem;
  isOpen: boolean;
  everOpened: boolean;
  stream?: JobStreamsController["jobStreams"][string];
  owner?: OwnerMeta;
  nowTick: number;
  jobsFetchedAt: number;
  copiedId: string | null;
  onToggle: (job: BackgroundJobItem) => void;
  onPull: (jobId: string, offset: number) => void;
  onCopy: (text: string, msg: string, key: string) => void;
  onOpenReplay: (orchestratorSid: string, lane?: AgentLaneFilter) => void;
}

const HistoryJobRow = React.memo(function HistoryJobRow({
  job,
  isOpen,
  everOpened,
  stream,
  owner,
  nowTick,
  jobsFetchedAt,
  copiedId,
  onToggle,
  onPull,
  onCopy,
  onOpenReplay,
}: HistoryJobRowProps) {
  const [cmdExpanded, setCmdExpanded] = useState(false);
  const [confirmReplay, setConfirmReplay] = useState(false);
  const { isRunning, isErr, exitLabel } = getJobExitInfo(job, stream);

  useEffect(() => {
    if (!isOpen) setConfirmReplay(false);
  }, [isOpen]);

  useEffect(() => {
    if (!confirmReplay) return;
    const t = window.setTimeout(() => setConfirmReplay(false), 3500);
    return () => window.clearTimeout(t);
  }, [confirmReplay]);
  const fullCommand = stream?.command || job.command || job.commandSummary || "(后台任务)";
  const { firstLine, lineCount } = useMemo(
    () => summarizeFirstLine(fullCommand),
    [fullCommand]
  );
  const liveMs = computeJobLiveElapsed(job, nowTick, jobsFetchedAt);
  const totalBytes = stream ? Math.max(stream.totalBytes, job.totalBytes) : job.totalBytes;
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
              {job.cwd && (
                <>
                  <span className="htc-sep" aria-hidden="true">·</span>
                  <span className="hlj-cwd" title={formatPath(job.cwd)}>
                    {formatPath(job.cwd)}
                  </span>
                </>
              )}
              {job.nodeId !== "local" && (
                <>
                  <span className="htc-sep" aria-hidden="true">·</span>
                  <span>{job.nodeLabel || job.nodeId}</span>
                </>
              )}
              {totalBytes > 0 && (
                <>
                  <span className="htc-sep" aria-hidden="true">·</span>
                  <span className="hlj-mono">{formatByteSize(totalBytes)}</span>
                </>
              )}
              {job.sessionId && (
                <>
                  <span className="htc-sep" aria-hidden="true">·</span>
                  <span
                    className="hlj-source-text"
                    title={
                      owner
                        ? `${owner.title}${owner.roleLabel ? ` · ${owner.roleLabel}` : ""}`
                        : `#${shortSid(job.sessionId)}`
                    }
                  >
                    {owner
                      ? `${owner.title}${owner.roleLabel ? ` · ${owner.roleLabel}` : ""}`
                      : `#${shortSid(job.sessionId)}`}
                  </span>
                </>
              )}
            </div>
          </div>
        </div>

        <div className="hlj-row__aside">
          <span className={`hlj-dur ${isRunning ? "is-running" : ""}`}>
            {formatLiveElapsed(liveMs, isRunning)}
          </span>
          {job.startedAtMs && (
            <span className="hlj-time">{formatDateTimeShort(job.startedAtMs)}</span>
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
            <div className={`hlj-cmd-strip ${cmdExpanded ? "is-expanded" : ""}`.trim()}>
              <button
                type="button"
                className="hlj-cmd-strip__toggle"
                aria-expanded={cmdExpanded}
                onClick={() => setCmdExpanded((v) => !v)}
              >
                <span className="hlj-cmd-strip__prompt" aria-hidden="true">$</span>
                <span className="hlj-cmd-strip__preview">{firstLine}</span>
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
                className={`ws-tool-pane__copy ${
                  copiedId === `cmd:${job.jobId}` ? "is-copied" : ""
                }`.trim()}
                onClick={() => onCopy(fullCommand, "已复制命令", `cmd:${job.jobId}`)}
              >
                {copiedId === `cmd:${job.jobId}` ? (
                  <IconCheck size={12} />
                ) : (
                  <IconCopy size={12} />
                )}
                <span>{copiedId === `cmd:${job.jobId}` ? "已复制" : "复制"}</span>
              </button>
            </div>

            {cmdExpanded && (
              <div className="hlj-cmd-full">
                {(job.cwd || job.pid) && (
                  <div className="hlj-cmd-full__meta">
                    {job.cwd && <span>cwd={formatPath(job.cwd)}</span>}
                    {job.pid ? <span>· PID {job.pid}</span> : null}
                  </div>
                )}
                <ShellCode frameless code={fullCommand} maxHeight={200} />
              </div>
            )}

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
                </div>
                <div className="hlj-pane-acts">
                  {job.sessionId && (
                    <button
                      type="button"
                      className={`hlj-replay-btn ${confirmReplay ? "is-confirming" : ""}`.trim()}
                      title={
                        confirmReplay
                          ? "再次点击确认前往关联会话回放"
                          : "前往关联会话历史回放（需二次点击确认）"
                      }
                      onClick={() => {
                        if (!confirmReplay) {
                          setConfirmReplay(true);
                          return;
                        }
                        setConfirmReplay(false);
                        if (owner) onOpenReplay(owner.orchestratorSid, owner.lane);
                        else onOpenReplay(job.sessionId!);
                      }}
                    >
                      <span>{confirmReplay ? "确认前往回放？" : "查看会话回放"}</span>
                      <IconExternalLink size={11} />
                    </button>
                  )}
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
                      className={`ws-tool-pane__copy ${
                        copiedId === `out:${job.jobId}` ? "is-copied" : ""
                      }`.trim()}
                      onClick={() =>
                        onCopy(stripAnsi(stream.text), "已复制输出", `out:${job.jobId}`)
                      }
                    >
                      {copiedId === `out:${job.jobId}` ? (
                        <IconCheck size={12} />
                      ) : (
                        <IconCopy size={12} />
                      )}
                      <span>{copiedId === `out:${job.jobId}` ? "已复制" : "复制"}</span>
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

export function HistoryLifecyclePanel({
  bgJobs,
  sessions,
  jobController,
  nowTick,
  jobsFetchedAt,
  resolveSessionTitle,
  onOpenReplay,
}: HistoryLifecyclePanelProps) {
  const toast = useToast();
  const [search, setSearch] = useState("");
  const [statusFilter, setStatusFilter] = useState<JobFilterStatus>("all");
  const [page, setPage] = useState(1);
  const [openedHistory, setOpenedHistory] = useState<Record<string, boolean>>({});
  const [copiedId, setCopiedId] = useState<string | null>(null);

  useEffect(() => {
    setPage(1);
  }, [search, statusFilter]);

  const { expandedJobs, jobStreams, pullJobOutput, toggleJobExpand } = jobController;

  const sessionOwnerMap = useMemo(() => {
    const map = new Map<string, OwnerMeta>();
    for (const s of sessions) {
      const title = resolveSessionTitle(s);
      for (const mSid of s.mainSids) {
        map.set(mSid, { orchestratorSid: s.primarySid, title, lane: "MAIN" });
        map.set(shortSid(mSid), { orchestratorSid: s.primarySid, title, lane: "MAIN" });
      }
      for (const sa of s.subagents) {
        for (const subSid of sa.sids) {
          const entry: OwnerMeta = {
            orchestratorSid: s.primarySid,
            title,
            lane: sa.primarySid,
            roleLabel: sa.agentRole || `子代理 #${sa.index}`,
          };
          map.set(subSid, entry);
          map.set(shortSid(subSid), entry);
        }
      }
    }
    return map;
  }, [sessions, resolveSessionTitle]);

  const counts = useMemo(() => {
    let running = 0;
    let exited = 0;
    let failed = 0;
    for (const j of bgJobs) {
      const info = getJobExitInfo(j, jobStreams[j.jobId]);
      if (info.isRunning) running++;
      else {
        exited++;
        if (info.isErr) failed++;
      }
    }
    return { all: bgJobs.length, running, exited, failed };
  }, [bgJobs, jobStreams]);

  const filteredJobs = useMemo(() => {
    const kw = search.trim().toLowerCase();
    return bgJobs.filter((j) => {
      const info = getJobExitInfo(j, jobStreams[j.jobId]);
      if (statusFilter === "running" && !info.isRunning) return false;
      if (statusFilter === "exited" && info.isRunning) return false;
      if (statusFilter === "failed" && !info.isErr) return false;

      if (!kw) return true;
      return (
        (j.command ?? j.commandSummary).toLowerCase().includes(kw) ||
        j.commandSummary.toLowerCase().includes(kw) ||
        j.jobId.toLowerCase().includes(kw) ||
        (j.cwd ?? "").toLowerCase().includes(kw) ||
        j.nodeId.toLowerCase().includes(kw)
      );
    });
  }, [bgJobs, jobStreams, search, statusFilter]);

  const totalPages = Math.max(1, Math.ceil(filteredJobs.length / LIFECYCLE_PAGE_SIZE));
  const safePage = Math.min(page, totalPages);
  const pagedJobs = useMemo(() => {
    const start = (safePage - 1) * LIFECYCLE_PAGE_SIZE;
    return filteredJobs.slice(start, start + LIFECYCLE_PAGE_SIZE);
  }, [filteredJobs, safePage]);

  const handleToggle = useCallback(
    (job: BackgroundJobItem) => {
      setOpenedHistory((prev) => (prev[job.jobId] ? prev : { ...prev, [job.jobId]: true }));
      toggleJobExpand(job);
    },
    [toggleJobExpand]
  );

  const handlePull = useCallback(
    (jobId: string, offset: number) => {
      void pullJobOutput(jobId, offset);
    },
    [pullJobOutput]
  );

  const handleCopy = useCallback(
    (text: string, msg: string, key: string) => {
      void navigator.clipboard.writeText(text).then(
        () => {
          setCopiedId(key);
          toast(msg, "success");
          window.setTimeout(() => {
            setCopiedId((cur) => (cur === key ? null : cur));
          }, 1500);
        },
        () => toast("复制失败", "error")
      );
    },
    [toast]
  );

  return (
    <div className="nx-stack">
      <div className="hist-toolbar">
        <div className="hist-filter-search">
          <TextInput
            size="sm"
            value={search}
            onChange={setSearch}
            placeholder="筛选命令、目录或任务 ID…"
            prefix={<IconSearch size={14} />}
          />
        </div>

        <Segmented
          size="sm"
          value={statusFilter}
          onChange={setStatusFilter}
          options={[
            { value: "all", label: counts.all > 0 ? `全部 ${counts.all}` : "全部" },
            { value: "running", label: counts.running > 0 ? `运行中 ${counts.running}` : "运行中" },
            { value: "exited", label: counts.exited > 0 ? `已结束 ${counts.exited}` : "已结束" },
            { value: "failed", label: counts.failed > 0 ? `异常 ${counts.failed}` : "异常" },
          ]}
        />
      </div>

      {filteredJobs.length === 0 ? (
        <Card noPad>
          <EmptyState
            icon={<IconActivity size={20} />}
            title={bgJobs.length === 0 ? "暂无历史任务" : "无匹配任务"}
          />
        </Card>
      ) : (
        <div className="st-group-card">
          <VirtualList
            items={pagedJobs}
            getKey={(job) => `${job.nodeId}:${job.jobId}:${job.startedAtMs ?? 0}`}
            estimateHeight={64}
            resetKey={`${safePage}:${statusFilter}:${search}`}
            renderItem={(job) => {
              const isOpen = Boolean(expandedJobs[job.jobId]);
              const everOpened = isOpen || Boolean(openedHistory[job.jobId]);
              const stream = jobStreams[job.jobId];
              const isRunning = (stream?.status === "exited" ? "exited" : job.status) === "running";
              const owner = job.sessionId
                ? sessionOwnerMap.get(job.sessionId) ??
                  sessionOwnerMap.get(shortSid(job.sessionId))
                : undefined;

              return (
                <HistoryJobRow
                  job={job}
                  isOpen={isOpen}
                  everOpened={everOpened}
                  stream={stream}
                  owner={owner}
                  nowTick={isRunning ? nowTick : 0}
                  jobsFetchedAt={isRunning ? jobsFetchedAt : 0}
                  copiedId={copiedId}
                  onToggle={handleToggle}
                  onPull={handlePull}
                  onCopy={handleCopy}
                  onOpenReplay={onOpenReplay}
                />
              );
            }}
          />

          <PaginationBar
            page={safePage}
            totalPages={totalPages}
            totalItems={filteredJobs.length}
            onPageChange={setPage}
          />
        </div>
      )}
    </div>
  );
}
