import { useMemo, useState } from "react";
import { formatByteSize, formatLiveElapsed } from "../lib/api";
import type { BackgroundJobItem, ToolCallRecord } from "../lib/api";
import {
  IconActivity,
  IconChevronDown,
  IconRefresh,
  IconSearch,
  IconStop,
} from "../components/Icons";
import { ShellCode } from "../components/ShellCode";
import {
  Badge,
  Button,
  CodeTag,
  Collapse,
  CopyButton,
  EmptyState,
  PageHead,
  Segmented,
  StatusIndicator,
  TableCard,
  TextInput,
  useToast,
} from "../components/ui";
import {
  resolveSubagentDisplayInfo,
  type SubagentLookupMap,
} from "../features/workspace/sessionClustering";
import type { JobStreamsController } from "../features/workspace/useJobStreams";
import {
  computeJobLiveElapsed,
  formatHHMMSS,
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

function formatTerminatedReason(reason?: string | null): string {
  if (!reason) return "异常退出";
  if (reason === "killed") return "已终止";
  if (reason === "server_restarted") return "服务重启中断";
  return reason;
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
  const toast = useToast();
  const [jobsStatusFilter, setJobsStatusFilter] = useState<"all" | "running">("all");
  const [jobsSearchQuery, setJobsSearchQuery] = useState("");
  const [jobsRefreshing, setJobsRefreshing] = useState(false);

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

  const visibleGlobalStageJobs = useMemo(() => {
    const base =
      jobsStatusFilter === "running"
        ? bgJobs.filter((j) => (jobStreams[j.jobId]?.status ?? j.status) === "running")
        : bgJobs;
    const kw = jobsSearchQuery.trim().toLowerCase();
    if (!kw) return base;
    return base.filter(
      (j) =>
        (j.command ?? j.commandSummary).toLowerCase().includes(kw) ||
        j.commandSummary.toLowerCase().includes(kw) ||
        j.jobId.toLowerCase().includes(kw) ||
        j.nodeId.toLowerCase().includes(kw) ||
        (j.nodeLabel ?? "").toLowerCase().includes(kw) ||
        (j.targetLabel ?? "").toLowerCase().includes(kw) ||
        (j.cwd ?? "").toLowerCase().includes(kw) ||
        String(j.pid ?? "").includes(kw)
    );
  }, [bgJobs, jobStreams, jobsStatusFilter, jobsSearchQuery]);

  return (
    <div className="st-page-container">
      <PageHead
        fused
        meta={
          <>
            <StatusIndicator
              tone={globalRunningJobs.length > 0 ? "success" : "neutral"}
              label={
                globalRunningJobs.length > 0
                  ? `${globalRunningJobs.length} 个后台进程运行中`
                  : "当前无运行中进程"
              }
            />
            {bgJobs.length > 0 && (
              <span className="nx-muted">
                共 <strong>{bgJobs.length}</strong> 条任务记录
              </span>
            )}
          </>
        }
        actions={
          <>
            {bgJobs.length > 0 && (
              <>
                <Segmented
                  size="sm"
                  value={jobsStatusFilter}
                  onChange={setJobsStatusFilter}
                  options={[
                    { value: "all", label: `全部 (${bgJobs.length})` },
                    { value: "running", label: `运行中 (${globalRunningJobs.length})` },
                  ]}
                />
                <TextInput
                  value={jobsSearchQuery}
                  onChange={setJobsSearchQuery}
                  placeholder="搜索完整命令、节点或 PID…"
                  prefix={<IconSearch size={15} />}
                />
              </>
            )}
            <Button
              disabled={jobsRefreshing}
              onClick={() => {
                setJobsRefreshing(true);
                void onReloadAll(false).finally(() => setJobsRefreshing(false));
              }}
            >
              <IconRefresh size={15} className={jobsRefreshing ? "is-spinning" : ""} />
              刷新
            </Button>
          </>
        }
      />

      <div key="jobs-stage" className="st-stage-body st-stage-in">
        <TableCard fusedTop>
          {bgJobs.length === 0 ? (
            <EmptyState
              icon={<IconActivity size={20} />}
              title="当前没有后台进程"
              desc="长耗时构建、测试或前台超过默认超时自动转入后台的任务会在此实时计时并持久化至 SQLite 历史库，点击进程行即可查看完整高亮命令与输出流。"
            />
          ) : visibleGlobalStageJobs.length === 0 ? (
            <div className="st-table-foot-hint">
              <span>没有匹配当前筛选条件的后台进程</span>
              <button
                type="button"
                className="st-cell-link"
                onClick={() => {
                  setJobsStatusFilter("all");
                  setJobsSearchQuery("");
                }}
              >
                清除筛选条件
              </button>
            </div>
          ) : (
            <div className="jobs-table-list">
              {visibleGlobalStageJobs.map((job) => {
                const isOpen = !!expandedJobs[job.jobId];
                const stream = jobStreams[job.jobId];
                const fullCommand =
                  stream?.command || job.command || job.commandSummary || "(后台任务)";
                const effStatus = stream?.status === "exited" ? "exited" : job.status;
                const isRunning = effStatus === "running";
                const effExitCode =
                  stream?.exitCode !== undefined ? stream.exitCode : job.exitCode;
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
                    (effExitCode !== null &&
                      effExitCode !== undefined &&
                      effExitCode !== 0) ||
                    Boolean(effReason && effExitCode === null));
                const liveMs = computeJobLiveElapsed(job, nowTick, jobsFetchedAt);
                const timerLabel = formatLiveElapsed(liveMs, isRunning);
                const subMatch = job.sessionId
                  ? subagentLookup.get(job.sessionId) ??
                    subagentLookup.get(shortSid(job.sessionId))
                  : undefined;
                const subDisplay = subMatch
                  ? resolveSubagentDisplayInfo(subMatch.sa, bgJobs, toolCalls)
                  : null;
                const nodeLabel =
                  job.nodeId === "local" ? "local" : job.nodeLabel || job.nodeId;
                const totalBytes = stream
                  ? Math.max(stream.totalBytes, job.totalBytes)
                  : job.totalBytes;
                const killing = Boolean(killingJobs[job.jobId]);
                const subFacts = [
                  job.pid ? `PID ${job.pid}` : null,
                  job.targetLabel || (job.cwd ? formatPath(job.cwd) : null),
                  job.startedAtMs ? `${formatHHMMSS(job.startedAtMs)} 启动` : null,
                  totalBytes > 0 ? `输出 ${formatByteSize(totalBytes)}` : null,
                  job.fromHistory ? "历史归档" : null,
                ].filter(Boolean);

                return (
                  <div
                    key={`${job.nodeId}:${job.jobId}:${job.startedAtMs ?? 0}`}
                    className={[
                      "jobs-row-item",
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
                      className="jobs-row-item__head"
                      onClick={() => toggleJobExpand(job)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" || e.key === " ") {
                          e.preventDefault();
                          toggleJobExpand(job);
                        }
                      }}
                    >
                      <div className="jobs-card__main">
                        <span
                          className={`job-disclose-tri ${isOpen ? "is-open" : ""}`}
                          aria-hidden="true"
                        >
                          ▸
                        </span>
                        <span
                          className={`oauth-state-dot ${
                            isRunning
                              ? "is-in_use"
                              : isKilled || isRestarted
                                ? "is-never_used"
                                : isErr
                                  ? "is-failed"
                                  : "is-done"
                          }`}
                        />
                        <div className="jobs-card__info">
                          <div className="jobs-card__title-line">
                            <CodeTag>{job.jobId}</CodeTag>
                            <ShellCode
                              code={fullCommand}
                              inline
                              className="jobs-card__cmd"
                            />
                            <CodeTag>{nodeLabel}</CodeTag>
                            {job.origin === "promoted_bash" && <Badge>超时转后台</Badge>}
                            {subMatch && subDisplay && (
                              <Badge tone="brand">
                                子代理 #{subMatch.sa.index} · {subDisplay.roleLabel}
                              </Badge>
                            )}
                          </div>
                          <div className="jobs-card__sub-line">{subFacts.join(" · ")}</div>
                        </div>
                      </div>

                      <div className="jobs-card__aside">
                        {!isRunning && (
                          <Badge
                            tone={
                              isKilled || isRestarted
                                ? "warning"
                                : isErr
                                  ? "danger"
                                  : "neutral"
                            }
                          >
                            {isKilled || isRestarted
                              ? formatTerminatedReason(effReason)
                              : isErr &&
                                  effExitCode !== null &&
                                  effExitCode !== undefined
                                ? `退出码 ${effExitCode}`
                                : isErr
                                  ? formatTerminatedReason(effReason)
                                  : "已完成"}
                          </Badge>
                        )}

                        <span className={`jobs-card__timer ${isRunning ? "is-running" : ""}`}>
                          {timerLabel}
                        </span>

                        {isRunning && (
                          <Button
                            size="xs"
                            variant="danger"
                            disabled={killing}
                            title="终止该后台进程及其派生子进程树"
                            onClick={(e) => {
                              void handleKillJob(job, e);
                            }}
                          >
                            <IconStop size={12} />
                            {killing ? "终止中…" : "终止"}
                          </Button>
                        )}

                        <span className="job-fold-zone">
                          <span className="job-fold-sep" aria-hidden="true" />
                          <button
                            type="button"
                            className={`job-fold-btn ${isOpen ? "is-open" : ""}`}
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
                      </div>
                    </div>

                    <Collapse open={isOpen}>
                      <div className="jobs-row-item__drawer">
                        <div className="job-drawer-rail">
                          <div className="job-cmd-panel">
                            <ShellCode
                              code={fullCommand}
                              label="执行的完整命令 (Command)"
                              meta={
                                job.cwd ? (
                                  <span className="nx-muted nx-mono">
                                    cwd={formatPath(job.cwd)}
                                  </span>
                                ) : undefined
                              }
                              copyable
                              maxHeight={220}
                              onCopy={(txt) => {
                                void navigator.clipboard.writeText(txt).then(
                                  () => toast("已复制完整命令", "success"),
                                  () => toast("复制失败", "error")
                                );
                              }}
                            />
                          </div>

                          <div className="job-subpanel">
                            <div className="job-subpanel__head">
                              <div className="job-subpanel__title-wrap">
                                <span className="job-subpanel__title">
                                  标准输出 / 错误流 (stdout &amp; stderr)
                                </span>
                                {totalBytes > 0 && (
                                  <span className="job-subpanel__meta">
                                    {formatByteSize(totalBytes)}
                                  </span>
                                )}
                                {stream?.spillCapped && (
                                  <Badge tone="warning">已达 10 MB 落盘上限</Badge>
                                )}
                              </div>

                              <div className="job-subpanel__acts">
                                {stream && !stream.followBottom && (
                                  <Button
                                    size="xs"
                                    variant="tonal"
                                    onClick={() => setJobFollowBottom(job.jobId, true, true)}
                                  >
                                    <IconChevronDown size={13} />
                                    贴底跟随
                                  </Button>
                                )}
                                <Button
                                  size="xs"
                                  variant="ghost"
                                  disabled={Boolean(stream?.loading)}
                                  onClick={() => {
                                    void pullJobOutput(job.jobId, stream?.nextOffset ?? 0);
                                  }}
                                >
                                  <IconRefresh
                                    size={13}
                                    className={stream?.loading ? "is-spinning" : ""}
                                  />
                                  刷新
                                </Button>
                                {stream?.text && (
                                  <CopyButton size="xs" text={stream.text} label="复制输出" />
                                )}
                              </div>
                            </div>

                            <pre
                              ref={(el) => {
                                jobPreRefs.current[job.jobId] = el;
                              }}
                              className="st-code-block job-term-pre"
                              style={{ maxHeight: 340 }}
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
                                    ? "进程正在后台运行，暂未产生标准输出…"
                                    : "该进程未产生文本输出"}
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
          )}
        </TableCard>
      </div>
    </div>
  );
}
