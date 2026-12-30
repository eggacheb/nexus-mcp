import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { formatByteSize, formatLiveElapsed } from "../lib/api";
import type { BackgroundJobItem, ToolCallRecord } from "../lib/api";
import {
  IconActivity,
  IconRefresh,
  IconSearch,
  IconStop,
} from "../components/Icons";
import { stripAnsi } from "../components/AnsiText";
import {
  Badge,
  Button,
  Card,
  CopyButton,
  EmptyState,
  PageHead,
  Segmented,
  TextInput,
} from "../components/ui";
import { JobConsoleStream } from "../features/jobs/JobConsoleStream";
import {
  resolveSubagentDisplayInfo,
  type SubagentLookupMap,
} from "../features/workspace/sessionClustering";
import type { JobStreamsController } from "../features/workspace/useJobStreams";
import {
  computeJobLiveElapsed,
  formatPath,
  shortSid,
} from "../features/workspace/workspaceUtils";

export interface JobsPageProps {
  bgJobs: BackgroundJobItem[];
  globalRunningJobs: BackgroundJobItem[];
  toolCalls: ToolCallRecord[];
  subagentLookup: SubagentLookupMap;
  jobController: JobStreamsController;
  nowTick: number;
  jobsFetchedAt: number;
  onReloadAll: (silent?: boolean) => Promise<void>;
}

type JobsFilter = "all" | "running" | "exited";

function pad2(n: number): string {
  return n < 10 ? `0${n}` : String(n);
}

function formatLocalStart(ms?: number): string {
  if (!ms) return "";
  const d = new Date(ms);
  if (Number.isNaN(d.getTime())) return "";
  return `${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`;
}

function resolveJobMeta(
  job: BackgroundJobItem,
  stream?: JobStreamsController["jobStreams"][string]
) {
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

  let stateTone: "running" | "ok" | "warn" | "error" = "ok";
  let stateText = "已完成";
  if (isRunning) {
    stateTone = "running";
    stateText = "运行中";
  } else if (isKilled) {
    stateTone = "warn";
    stateText = "已终止";
  } else if (isRestarted) {
    stateTone = "warn";
    stateText = "服务重启中断";
  } else if (isErr) {
    stateTone = "error";
    stateText =
      effExitCode !== null && effExitCode !== undefined
        ? `退出码 ${effExitCode}`
        : effReason || "异常退出";
  }

  const fullCommand = stream?.command || job.command || job.commandSummary || "(后台进程)";
  const totalBytes = stream ? Math.max(stream.totalBytes, job.totalBytes) : job.totalBytes;

  return {
    isRunning,
    isErr,
    stateTone,
    stateText,
    fullCommand,
    totalBytes,
  };
}

export function JobsPage({
  bgJobs,
  globalRunningJobs,
  toolCalls,
  subagentLookup,
  jobController,
  nowTick,
  jobsFetchedAt,
  onReloadAll,
}: JobsPageProps) {
  const [filter, setFilter] = useState<JobsFilter>("all");
  const [search, setSearch] = useState("");
  const [refreshing, setRefreshing] = useState(false);
  const [cmdExpanded, setCmdExpanded] = useState(false);
  const [localSelectedId, setLocalSelectedId] = useState<string | null>(
    jobController.focusedJobId
  );

  const consoleInteractingRef = useRef<() => boolean>(() => false);
  const { focusedJobId, jobStreams, killingJobs, pullJobOutput, selectJob, handleKillJob } =
    jobController;
  const jobStreamsRef = useRef(jobStreams);
  jobStreamsRef.current = jobStreams;

  // Sync external focus jumps (e.g. clicking the sidebar running-jobs indicator)
  useEffect(() => {
    if (focusedJobId) {
      setLocalSelectedId(focusedJobId);
    }
  }, [focusedJobId]);

  const sortedJobs = useMemo(() => {
    const kw = search.trim().toLowerCase();
    const filtered = bgJobs.filter((j) => {
      const effStatus = jobStreams[j.jobId]?.status === "exited" ? "exited" : j.status;
      if (filter === "running" && effStatus !== "running") return false;
      if (filter === "exited" && effStatus === "running") return false;
      if (!kw) return true;
      return (
        (j.command ?? j.commandSummary).toLowerCase().includes(kw) ||
        j.commandSummary.toLowerCase().includes(kw) ||
        j.jobId.toLowerCase().includes(kw) ||
        j.nodeId.toLowerCase().includes(kw) ||
        (j.nodeLabel ?? "").toLowerCase().includes(kw) ||
        (j.targetLabel ?? "").toLowerCase().includes(kw) ||
        (j.cwd ?? "").toLowerCase().includes(kw) ||
        String(j.pid ?? "").includes(kw)
      );
    });

    return [...filtered].sort((a, b) => {
      const aRun = (jobStreams[a.jobId]?.status === "exited" ? "exited" : a.status) === "running";
      const bRun = (jobStreams[b.jobId]?.status === "exited" ? "exited" : b.status) === "running";
      if (aRun !== bRun) return aRun ? -1 : 1;
      return (b.startedAtMs ?? 0) - (a.startedAtMs ?? 0);
    });
  }, [bgJobs, jobStreams, filter, search]);

  const runningList = useMemo(
    () =>
      sortedJobs.filter(
        (j) => (jobStreams[j.jobId]?.status === "exited" ? "exited" : j.status) === "running"
      ),
    [sortedJobs, jobStreams]
  );

  const exitedList = useMemo(
    () =>
      sortedJobs.filter(
        (j) => (jobStreams[j.jobId]?.status === "exited" ? "exited" : j.status) !== "running"
      ),
    [sortedJobs, jobStreams]
  );

  const selectedJob = useMemo(() => {
    if (sortedJobs.length === 0) return null;
    if (localSelectedId) {
      const found = sortedJobs.find((j) => j.jobId === localSelectedId);
      if (found) return found;
    }
    return sortedJobs[0];
  }, [sortedJobs, localSelectedId]);

  const selectedJobId = selectedJob?.jobId ?? null;
  const selectedStream = selectedJobId ? jobStreams[selectedJobId] : undefined;
  const selectedMeta = selectedJob ? resolveJobMeta(selectedJob, selectedStream) : null;

  const handleChooseJob = useCallback(
    (jobId: string) => {
      setLocalSelectedId(jobId);
      selectJob(jobId);
      setCmdExpanded(false);
    },
    [selectJob]
  );

  // Pull output immediately on selection change
  useEffect(() => {
    if (!selectedJobId) return;
    const existing = jobStreamsRef.current[selectedJobId];
    void pullJobOutput(selectedJobId, existing ? existing.nextOffset : 0);
  }, [selectedJobId, pullJobOutput]);

  // Live incremental pull for the selected job, respecting mouse/selection pause
  const pullSelectedLatest = useCallback(() => {
    if (!selectedJobId) return;
    const st = jobStreamsRef.current[selectedJobId];
    if (st?.loading) return;
    void pullJobOutput(selectedJobId, st ? st.nextOffset : 0);
  }, [selectedJobId, pullJobOutput]);

  const selectedRunning = Boolean(selectedMeta?.isRunning);
  useEffect(() => {
    if (!selectedJobId) return;
    const timer = window.setInterval(() => {
      if (consoleInteractingRef.current()) return;
      const st = jobStreamsRef.current[selectedJobId];
      if (!st) {
        void pullJobOutput(selectedJobId, 0);
      } else if (!st.loading && (st.status === "running" || st.nextOffset < st.totalBytes)) {
        void pullJobOutput(selectedJobId, st.nextOffset);
      }
    }, 1200);
    return () => window.clearInterval(timer);
  }, [selectedJobId, selectedRunning, pullJobOutput]);

  const handleListKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLDivElement>) => {
      if (sortedJobs.length === 0) return;
      if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
      e.preventDefault();
      const idx = sortedJobs.findIndex((j) => j.jobId === selectedJobId);
      const nextIdx =
        e.key === "ArrowDown"
          ? idx < sortedJobs.length - 1
            ? idx + 1
            : 0
          : idx > 0
            ? idx - 1
            : sortedJobs.length - 1;
      const target = sortedJobs[nextIdx];
      if (target) handleChooseJob(target.jobId);
    },
    [sortedJobs, selectedJobId, handleChooseJob]
  );

  const renderJobRow = (job: BackgroundJobItem) => {
    const stream = jobStreams[job.jobId];
    const meta = resolveJobMeta(job, stream);
    const active = job.jobId === selectedJobId;
    const liveMs = computeJobLiveElapsed(job, nowTick, jobsFetchedAt);
    const timerLabel = formatLiveElapsed(liveMs, meta.isRunning);
    const killing = Boolean(killingJobs[job.jobId]);
    const subParts = [
      job.jobId,
      job.targetLabel || null,
      job.nodeId !== "local" ? job.nodeLabel || job.nodeId : null,
    ].filter(Boolean);

    return (
      <div
        key={`${job.nodeId}:${job.jobId}:${job.startedAtMs ?? 0}`}
        role="option"
        aria-selected={active}
        tabIndex={active ? 0 : -1}
        className={`jb-item ${active ? "is-selected" : ""} ${meta.isRunning ? "is-running" : ""}`.trim()}
        onClick={() => handleChooseJob(job.jobId)}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            handleChooseJob(job.jobId);
          }
        }}
      >
        <div className="jb-item__top">
          <span className={`jb-dot is-${meta.stateTone}`} aria-hidden="true" />
          <span className="jb-item__cmd" title={meta.fullCommand}>
            {meta.fullCommand}
          </span>
          <span className={`jb-item__time ${meta.isRunning ? "is-running" : ""}`.trim()}>
            {timerLabel}
          </span>
        </div>

        <div className="jb-item__sub">
          <span className="jb-item__meta">{subParts.join(" · ")}</span>
          {meta.isRunning ? (
            <button
              type="button"
              className="jb-item__stop"
              disabled={killing}
              title="终止进程"
              aria-label={`终止 ${job.jobId}`}
              onClick={(e) => {
                void handleKillJob(job, e);
              }}
            >
              <IconStop size={11} />
            </button>
          ) : meta.isErr ? (
            <span className={`jb-item__state is-${meta.stateTone}`}>{meta.stateText}</span>
          ) : null}
        </div>
      </div>
    );
  };

  const selectedSubMatch =
    selectedJob?.sessionId
      ? subagentLookup.get(selectedJob.sessionId) ??
        subagentLookup.get(shortSid(selectedJob.sessionId))
      : undefined;
  const selectedSubDisplay = selectedSubMatch
    ? resolveSubagentDisplayInfo(selectedSubMatch.sa, bgJobs, toolCalls)
    : null;
  const selectedLiveMs = selectedJob
    ? computeJobLiveElapsed(selectedJob, nowTick, jobsFetchedAt)
    : 0;
  const selectedTimer = selectedJob
    ? formatLiveElapsed(selectedLiveMs, Boolean(selectedMeta?.isRunning))
    : "";
  const selectedFacts = selectedJob && selectedMeta
    ? [
        selectedJob.pid ? `PID ${selectedJob.pid}` : null,
        selectedJob.nodeId !== "local"
          ? selectedJob.nodeLabel || selectedJob.nodeId
          : null,
        selectedJob.cwd ? formatPath(selectedJob.cwd) : null,
        selectedJob.startedAtMs ? formatLocalStart(selectedJob.startedAtMs) : null,
        selectedMeta.totalBytes > 0 ? formatByteSize(selectedMeta.totalBytes) : null,
      ].filter(Boolean)
    : [];

  const exitedCount = Math.max(0, bgJobs.length - globalRunningJobs.length);
  const showGroupLabels = filter === "all" && runningList.length > 0 && exitedList.length > 0;

  return (
    <div className="ws-workbench jb-workbench">
      <PageHead
        meta={
          bgJobs.length > 0 ? (
            <Segmented
              equalWidth
              size="sm"
              value={filter}
              onChange={(v) => setFilter(v as JobsFilter)}
              options={[
                { value: "all", label: `全部 ${bgJobs.length}` },
                { value: "running", label: `运行中 ${globalRunningJobs.length}` },
                { value: "exited", label: `已结束 ${exitedCount}` },
              ]}
            />
          ) : (
            <h2 className="st-page-head__title">后台进程</h2>
          )
        }
        actions={
          <>
            {bgJobs.length > 0 && (
              <div style={{ width: 204 }}>
                <TextInput
                  size="sm"
                  value={search}
                  onChange={setSearch}
                  placeholder="筛选命令、节点或 PID…"
                  prefix={<IconSearch size={14} />}
                />
              </div>
            )}
            <Button
              size="sm"
              variant="ghost"
              title="刷新"
              aria-label="刷新"
              disabled={refreshing}
              onClick={() => {
                setRefreshing(true);
                void onReloadAll(false).finally(() => setRefreshing(false));
              }}
            >
              <IconRefresh size={15} className={refreshing ? "is-spinning" : ""} />
            </Button>
          </>
        }
      />

      {bgJobs.length === 0 ? (
        <Card noPad>
          <EmptyState icon={<IconActivity size={20} />} title="暂无后台进程" />
        </Card>
      ) : sortedJobs.length === 0 ? (
        <Card noPad>
          <EmptyState
            icon={<IconActivity size={20} />}
            title="无匹配进程"
            action={
              <Button
                size="sm"
                variant="tonal"
                onClick={() => {
                  setFilter("all");
                  setSearch("");
                }}
              >
                清除筛选
              </Button>
            }
          />
        </Card>
      ) : (
        <div className="jb-split">
          <aside
            className="jb-rail"
            role="listbox"
            aria-label="后台进程列表"
            onKeyDown={handleListKeyDown}
          >
            {runningList.length > 0 && (
              <div className="jb-group">
                {showGroupLabels && (
                  <div className="jb-group__label">
                    <span>运行中</span>
                    <span>{runningList.length}</span>
                  </div>
                )}
                {runningList.map(renderJobRow)}
              </div>
            )}

            {exitedList.length > 0 && (
              <div className="jb-group">
                {showGroupLabels && (
                  <div className="jb-group__label">
                    <span>已结束</span>
                    <span>{exitedList.length}</span>
                  </div>
                )}
                {exitedList.map(renderJobRow)}
              </div>
            )}
          </aside>

          {selectedJob && selectedMeta && (
            <section className="jb-stage" aria-label="进程输出详情">
              <div className="jb-stage__head">
                <div className="jb-stage__identity">
                  <div className="jb-stage__title-row">
                    <span className={`jb-dot is-${selectedMeta.stateTone}`} aria-hidden="true" />
                    <span className="jb-stage__id">{selectedJob.jobId}</span>
                    <span className={`jb-stage__status is-${selectedMeta.stateTone}`}>
                      {selectedMeta.stateText} · {selectedTimer}
                    </span>
                    {selectedJob.origin === "promoted_bash" && (
                      <Badge>超时转后台</Badge>
                    )}
                    {selectedSubMatch && selectedSubDisplay && (
                      <Badge tone="brand">
                        #{selectedSubMatch.sa.index} {selectedSubDisplay.roleLabel}
                      </Badge>
                    )}
                  </div>
                  {selectedFacts.length > 0 && (
                    <div className="jb-stage__facts" title={selectedFacts.join(" · ")}>
                      {selectedFacts.join(" · ")}
                    </div>
                  )}
                </div>

                <div className="jb-stage__actions">
                  {selectedMeta.isRunning && (
                    <Button
                      size="sm"
                      variant="danger"
                      disabled={Boolean(killingJobs[selectedJob.jobId])}
                      onClick={() => void handleKillJob(selectedJob)}
                    >
                      <IconStop size={13} />
                      {killingJobs[selectedJob.jobId] ? "终止中…" : "终止"}
                    </Button>
                  )}
                  {selectedStream?.text && (
                    <CopyButton
                      size="sm"
                      variant="ghost"
                      text={stripAnsi(selectedStream.text)}
                      label="复制"
                    />
                  )}
                  <Button
                    size="sm"
                    variant="ghost"
                    title="拉取最新输出"
                    aria-label="拉取最新输出"
                    disabled={Boolean(selectedStream?.loading)}
                    onClick={pullSelectedLatest}
                  >
                    <IconRefresh
                      size={14}
                      className={selectedStream?.loading ? "is-spinning" : ""}
                    />
                  </Button>
                </div>
              </div>

              <div className={`jb-cmd-strip ${cmdExpanded ? "is-expanded" : ""}`.trim()}>
                <button
                  type="button"
                  className="jb-cmd-strip__toggle"
                  aria-expanded={cmdExpanded}
                  onClick={() => setCmdExpanded((v) => !v)}
                >
                  <span className="jb-cmd-strip__prompt" aria-hidden="true">$</span>
                  <code className="jb-cmd-strip__code">{selectedMeta.fullCommand}</code>
                </button>
                <CopyButton
                  size="xs"
                  variant="ghost"
                  text={selectedMeta.fullCommand}
                  label="复制命令"
                  copiedLabel="已复制"
                />
              </div>

              <JobConsoleStream
                jobId={selectedJob.jobId}
                text={selectedStream?.text ?? ""}
                loading={Boolean(selectedStream?.loading)}
                isRunning={selectedMeta.isRunning}
                spillCapped={Boolean(selectedStream?.spillCapped)}
                totalBytes={selectedStream?.totalBytes}
                nextOffset={selectedStream?.nextOffset}
                onUserInteractionRef={consoleInteractingRef}
                onPullLatest={pullSelectedLatest}
              />
            </section>
          )}
        </div>
      )}
    </div>
  );
}
