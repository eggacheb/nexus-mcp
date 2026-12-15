import { useMemo, useState } from "react";
import { formatByteSize, formatLiveElapsed, type BackgroundJobItem } from "../../lib/api";
import {
  IconActivity,
  IconChevronDown,
  IconExternalLink,
  IconRefresh,
  IconSearch,
} from "../../components/Icons";
import { ShellCode } from "../../components/ShellCode";
import {
  Badge,
  Button,
  CodeTag,
  Collapse,
  CopyButton,
  EmptyState,
  Segmented,
  TableCard,
  TextInput,
  useToast,
} from "../../components/ui";
import { HistoryRetentionSection } from "../settings/HistoryRetentionSection";
import type { JobStreamsController } from "../workspace/useJobStreams";
import type { AgentLaneFilter, LogicalSession } from "../workspace/workspaceTypes";
import {
  computeJobLiveElapsed,
  formatPath,
  shortSid,
} from "../workspace/workspaceUtils";
import { formatDateTimeShort } from "./historyUtils";

type JobFilterStatus = "all" | "running" | "exited" | "failed";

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

export function HistoryLifecyclePanel({
  bgJobs,
  sessions,
  jobController,
  nowTick,
  jobsFetchedAt,
  resolveSessionTitle,
  onOpenReplay,
  onAfterLifecycleMutate,
}: HistoryLifecyclePanelProps) {
  const toast = useToast();
  const [search, setSearch] = useState("");
  const [statusFilter, setStatusFilter] = useState<JobFilterStatus>("all");

  const {
    expandedJobs,
    jobStreams,
    jobPreRefs,
    pullJobOutput,
    toggleJobExpand,
    setJobFollowBottom,
  } = jobController;

  const sessionOwnerMap = useMemo(() => {
    const map = new Map<
      string,
      { orchestratorSid: string; title: string; lane: AgentLaneFilter; roleLabel?: string }
    >();
    for (const s of sessions) {
      const title = resolveSessionTitle(s);
      for (const mSid of s.mainSids) {
        map.set(mSid, { orchestratorSid: s.primarySid, title, lane: "MAIN" });
        map.set(shortSid(mSid), { orchestratorSid: s.primarySid, title, lane: "MAIN" });
      }
      for (const sa of s.subagents) {
        for (const subSid of sa.sids) {
          const entry = {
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

  const isJobError = (j: BackgroundJobItem): boolean => {
    const stream = jobStreams[j.jobId];
    const effStatus = stream?.status === "exited" ? "exited" : j.status;
    if (effStatus === "running") return false;
    const code = stream?.exitCode !== undefined ? stream.exitCode : j.exitCode;
    const reason =
      stream?.terminatedReason !== undefined ? stream.terminatedReason : j.terminatedReason;
    return (
      reason === "killed" ||
      reason === "server_restarted" ||
      (code !== null && code !== undefined && code !== 0) ||
      Boolean(reason && code === null)
    );
  };

  const filteredJobs = useMemo(() => {
    const kw = search.trim().toLowerCase();
    return bgJobs.filter((j) => {
      const stream = jobStreams[j.jobId];
      const effStatus = stream?.status === "exited" ? "exited" : j.status;
      if (statusFilter === "running" && effStatus !== "running") return false;
      if (statusFilter === "exited" && effStatus === "running") return false;
      if (statusFilter === "failed" && !isJobError(j)) return false;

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

  return (
    <div className="nx-stack">
      <HistoryRetentionSection onAfterHistoryMutate={onAfterLifecycleMutate} />

      <TableCard
        barLeft={
          <>
            <strong>历史后台任务记录</strong>
            <span className="nx-muted">共 {bgJobs.length} 条持久化与活跃进程记录</span>
          </>
        }
        barRight={
          <div className="nx-row" style={{ gap: 8 }}>
            <Segmented
              size="sm"
              value={statusFilter}
              onChange={setStatusFilter}
              options={[
                { value: "all", label: "全部" },
                { value: "running", label: "运行中" },
                { value: "exited", label: "已结束" },
                { value: "failed", label: "异常/中断" },
              ]}
            />
            <TextInput
              size="sm"
              value={search}
              onChange={setSearch}
              placeholder="搜索任务命令或目录…"
              prefix={<IconSearch size={14} />}
            />
          </div>
        }
      >
        {filteredJobs.length === 0 ? (
          <EmptyState
            icon={<IconActivity size={20} />}
            title={bgJobs.length === 0 ? "暂无历史后台任务" : "没有匹配筛选条件的后台任务"}
            desc="通过 job_start 启动或前台超时转后台的构建与测试任务会自动持久化到 SQLite 历史库。"
          />
        ) : (
          <div className="jobs-table-list">
            {filteredJobs.map((job) => {
              const isOpen = Boolean(expandedJobs[job.jobId]);
              const stream = jobStreams[job.jobId];
              const fullCommand =
                stream?.command || job.command || job.commandSummary || "(后台任务)";
              const effStatus = stream?.status === "exited" ? "exited" : job.status;
              const isRunning = effStatus === "running";
              const isErr = isJobError(job);
              const effCode = stream?.exitCode !== undefined ? stream.exitCode : job.exitCode;
              const liveMs = computeJobLiveElapsed(job, nowTick, jobsFetchedAt);
              const totalBytes = stream
                ? Math.max(stream.totalBytes, job.totalBytes)
                : job.totalBytes;
              const owner = job.sessionId
                ? sessionOwnerMap.get(job.sessionId) ??
                  sessionOwnerMap.get(shortSid(job.sessionId))
                : undefined;

              return (
                <div
                  key={`${job.nodeId}:${job.jobId}:${job.startedAtMs ?? 0}`}
                  className={`jobs-row-item ${isRunning ? "is-running" : ""} ${
                    isOpen ? "is-open" : ""
                  }`.trim()}
                >
                  <div
                    role="button"
                    tabIndex={0}
                    aria-expanded={isOpen}
                    className="jobs-row-item__head"
                    onClick={() => toggleJobExpand(job)}
                    onKeyDown={(e) => {
                      if (e.target !== e.currentTarget) return;
                      if (e.key === "Enter" || e.key === " ") {
                        e.preventDefault();
                        toggleJobExpand(job);
                      }
                    }}
                  >
                    <div className="jobs-card__main">
                      <span
                        className={`oauth-state-dot ${
                          isRunning ? "is-in_use" : isErr ? "is-failed" : "is-done"
                        }`}
                      />
                      <div className="jobs-card__info">
                        <div className="jobs-card__title-line">
                          <CodeTag>{job.jobId}</CodeTag>
                          <ShellCode code={fullCommand} inline className="jobs-card__cmd" />
                          <CodeTag>{job.nodeLabel || job.nodeId}</CodeTag>
                          {job.sessionId && (
                            <button
                              type="button"
                              className="hist-attr-pill is-sub"
                              title="跳转到关联会话历史回放"
                              onClick={(e) => {
                                e.stopPropagation();
                                if (owner) {
                                  onOpenReplay(owner.orchestratorSid, owner.lane);
                                } else {
                                  onOpenReplay(job.sessionId!);
                                }
                              }}
                            >
                              <span className="hist-attr-pill__text">
                                {owner
                                  ? `${owner.title}${owner.roleLabel ? ` · ${owner.roleLabel}` : ""}`
                                  : `会话 #${shortSid(job.sessionId)}`}
                              </span>
                              <IconExternalLink size={11} />
                            </button>
                          )}
                        </div>
                        <div className="jobs-card__sub-line">
                          {[
                            job.cwd ? formatPath(job.cwd) : null,
                            job.startedAtMs ? formatDateTimeShort(job.startedAtMs) : null,
                            totalBytes > 0 ? `输出 ${formatByteSize(totalBytes)}` : null,
                            job.fromHistory ? "历史持久化" : null,
                          ]
                            .filter(Boolean)
                            .join(" · ")}
                        </div>
                      </div>
                    </div>

                    <div className="jobs-card__aside">
                      {!isRunning && (
                        <Badge tone={isErr ? "danger" : "neutral"}>
                          {isErr
                            ? effCode !== null && effCode !== undefined
                              ? `退出码 ${effCode}`
                              : "已中断"
                            : "已完成"}
                        </Badge>
                      )}
                      <span className={`jobs-card__timer ${isRunning ? "is-running" : ""}`}>
                        {formatLiveElapsed(liveMs, isRunning)}
                      </span>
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
                            maxHeight={200}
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
                                onClick={() => void pullJobOutput(job.jobId, stream?.nextOffset ?? 0)}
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
                            style={{ maxHeight: 320 }}
                            onScroll={(e) => {
                              const el = e.currentTarget;
                              setJobFollowBottom(
                                job.jobId,
                                el.scrollHeight - el.scrollTop - el.clientHeight <= 24
                              );
                            }}
                          >
                            {stream?.text
                              ? stream.text
                              : stream?.loading
                                ? "正在加载任务输出…"
                                : "该后台任务未产生文本输出"}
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
  );
}
