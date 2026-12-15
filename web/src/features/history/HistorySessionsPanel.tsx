import { useMemo, useState } from "react";
import type { TargetItem } from "../../lib/api";
import {
  IconArchive,
  IconExternalLink,
  IconFolder,
  IconHistory,
  IconPin,
  IconRestore,
  IconSearch,
  IconSubagent,
  IconTrash,
} from "../../components/Icons";
import {
  Button,
  Card,
  EmptyState,
  Segmented,
  Select,
  TextInput,
} from "../../components/ui";
import {
  DEFAULT_WORKSPACE_ID,
  type AgentLaneFilter,
  type LogicalSession,
} from "../workspace/workspaceTypes";
import { isExternalWebUrl, shortSid } from "../workspace/workspaceUtils";
import {
  collectWorkspaceFilterOptions,
  formatDateTimeShort,
  groupByTimeBucket,
  isHistoricalWorkspace,
  lifecycleBadgeMeta,
  resolveWorkspaceLabel,
} from "./historyUtils";

export type HistorySessionFilterMode = "all" | "archived" | "active_dormant" | "pinned";

export interface HistorySessionsPanelProps {
  sessions: LogicalSession[];
  loading: boolean;
  targets: TargetItem[];
  targetMap: Map<string, TargetItem>;
  busySid: string | null;
  resolveSessionTitle: (s: LogicalSession) => string;
  isSessionPinned: (s: LogicalSession) => boolean;
  onTogglePin: (s: LogicalSession) => void;
  onOpenReplay: (primarySid: string, lane?: AgentLaneFilter) => void;
  onArchiveSession: (s: LogicalSession) => Promise<void>;
  onRestoreSession: (s: LogicalSession) => Promise<void>;
  onRequestPermanentDelete: (s: LogicalSession) => void;
}

export function HistorySessionsPanel({
  sessions,
  loading,
  targets,
  targetMap,
  busySid,
  resolveSessionTitle,
  isSessionPinned,
  onTogglePin,
  onOpenReplay,
  onArchiveSession,
  onRestoreSession,
  onRequestPermanentDelete,
}: HistorySessionsPanelProps) {
  const [search, setSearch] = useState("");
  const [stateFilter, setStateFilter] = useState<HistorySessionFilterMode>("all");
  const [targetFilter, setTargetFilter] = useState<string>("all");

  const workspaceOptions = useMemo(
    () => collectWorkspaceFilterOptions(sessions, targets, targetMap),
    [sessions, targets, targetMap]
  );

  const archivedCount = useMemo(
    () => sessions.filter((s) => s.archived).length,
    [sessions]
  );
  const pinnedCount = useMemo(
    () => sessions.filter((s) => isSessionPinned(s)).length,
    [sessions, isSessionPinned]
  );

  const filtered = useMemo(() => {
    const kw = search.trim().toLowerCase();
    return sessions.filter((s) => {
      if (stateFilter === "archived" && !s.archived) return false;
      if (stateFilter === "active_dormant" && s.archived) return false;
      if (stateFilter === "pinned" && !isSessionPinned(s)) return false;

      if (targetFilter !== "all") {
        const effTarget = s.targetId ?? DEFAULT_WORKSPACE_ID;
        if (effTarget !== targetFilter) return false;
      }

      if (!kw) return true;
      const title = resolveSessionTitle(s).toLowerCase();
      const wsLabel = resolveWorkspaceLabel(s.targetId, targetMap).toLowerCase();
      return (
        title.includes(kw) ||
        wsLabel.includes(kw) ||
        (s.targetId ?? "").toLowerCase().includes(kw) ||
        (s.webChatId ?? "").toLowerCase().includes(kw) ||
        s.allSids.some((sid) => sid.toLowerCase().includes(kw)) ||
        s.subagents.some((sa) => (sa.agentRole ?? "").toLowerCase().includes(kw))
      );
    });
  }, [sessions, search, stateFilter, targetFilter, isSessionPinned, resolveSessionTitle, targetMap]);

  const buckets = useMemo(
    () =>
      groupByTimeBucket(filtered, (s) =>
        s.archived ? s.archivedAt || s.lastSeen : s.lastSeen
      ),
    [filtered]
  );

  const hasFilters =
    Boolean(search.trim()) || stateFilter !== "all" || targetFilter !== "all";

  return (
    <div className="nx-stack">
      <Card className="hist-filter-card">
        <div className="hist-filter-row">
          <div className="hist-filter-search">
            <TextInput
              size="sm"
              value={search}
              onChange={setSearch}
              placeholder="搜索对话标题、子代理角色、Chat ID、工作区或 Session ID…"
              prefix={<IconSearch size={14} />}
            />
          </div>

          <Segmented
            size="sm"
            value={stateFilter}
            onChange={setStateFilter}
            options={[
              { value: "all", label: `全部 (${sessions.length})` },
              { value: "archived", label: `已归档 (${archivedCount})` },
              {
                value: "active_dormant",
                label: `活跃与休眠 (${Math.max(0, sessions.length - archivedCount)})`,
              },
              { value: "pinned", label: `已置顶 (${pinnedCount})` },
            ]}
          />

          <Select
            size="sm"
            minWidth={160}
            value={targetFilter}
            options={workspaceOptions}
            onChange={setTargetFilter}
          />
        </div>
      </Card>

      {loading && sessions.length === 0 ? (
        <Card>
          <div className="hist-loading-hint nx-muted">正在加载历史会话与归档记录…</div>
        </Card>
      ) : buckets.length === 0 ? (
        <Card noPad>
          <EmptyState
            icon={<IconHistory size={20} />}
            title={hasFilters ? "没有匹配当前筛选条件的历史会话" : "暂无历史会话或归档记录"}
            desc={
              hasFilters
                ? "可清除筛选条件查看全部归档与历史会话。"
                : "在左侧栏对任意会话执行「归档会话」或触发空闲自动归档后，会话与子代理完整轨迹将永久保存在此，随时可查看回放或一键恢复。"
            }
            action={
              hasFilters ? (
                <Button
                  size="sm"
                  onClick={() => {
                    setSearch("");
                    setStateFilter("all");
                    setTargetFilter("all");
                  }}
                >
                  清除筛选条件
                </Button>
              ) : undefined
            }
          />
        </Card>
      ) : (
        <div className="hist-bucket-stack">
          {buckets.map((bucket) => (
            <section key={bucket.key} className="hist-bucket">
              <div className="hist-bucket__head">
                <span className="hist-bucket__title">{bucket.label}</span>
                <span className="hist-bucket__count">{bucket.items.length}</span>
              </div>

              <div className="hist-card-list">
                {bucket.items.map((s) => {
                  const title = resolveSessionTitle(s);
                  const pinned = isSessionPinned(s);
                  const statusMeta = lifecycleBadgeMeta(s.lifecycleStatus);
                  const wsLabel = resolveWorkspaceLabel(s.targetId, targetMap);
                  const previewSubs = s.subagents.slice(0, 3);
                  const overflowSubCount = Math.max(0, s.subagents.length - 3);
                  const hasWebUrl = isExternalWebUrl(s.webUrl);
                  const isBusy = busySid === s.id;
                  const timeText = s.archived
                    ? `归档于 ${formatDateTimeShort(s.archivedAt || s.lastSeen)}`
                    : `活跃于 ${formatDateTimeShort(s.lastSeen)}`;

                  return (
                    <article
                      key={`${s.id}-${s.archived ? "arch" : "live"}`}
                      className={`hist-sess-card ${s.archived ? "is-archived" : ""}`.trim()}
                    >
                      <div className="hist-sess-card__main">
                        <div className="hist-sess-card__title-row">
                          <button
                            type="button"
                            className={`hist-pin-btn ${pinned ? "is-pinned" : ""}`.trim()}
                            title={pinned ? "取消置顶（取消豁免）" : "置顶会话（免于自动清理与自动归档）"}
                            onClick={() => onTogglePin(s)}
                          >
                            <IconPin size={13} />
                          </button>

                          <button
                            type="button"
                            className="hist-sess-card__title"
                            onClick={() => onOpenReplay(s.primarySid)}
                            title={`${title} (#${shortSid(s.primarySid)})`}
                          >
                            {title}
                          </button>

                          <span className={`hist-status-pill ${statusMeta.cls}`}>
                            {statusMeta.label}
                          </span>

                          <span
                            className={`hist-ws-tag ${
                              isHistoricalWorkspace(s.targetId, targetMap) ? "is-historical" : ""
                            }`.trim()}
                            title={wsLabel}
                          >
                            <IconFolder size={12} />
                            <span>{wsLabel}</span>
                          </span>
                        </div>

                        <div className="hist-sess-card__meta-row">
                          <span className="hist-metric-pill">
                            调用 <strong>{s.totalToolCalls}</strong> 次
                          </span>

                          {s.errorCount > 0 && (
                            <span className="hist-err-chip">报错 {s.errorCount}</span>
                          )}

                          {s.subagents.length > 0 && (
                            <div className="hist-role-pills">
                              <span className="hist-role-summary">
                                <IconSubagent size={12} />
                                {s.mainSids.length > 0
                                  ? `总代理 + ${s.subagents.length} 子代理`
                                  : `${s.subagents.length} 子代理组`}
                              </span>
                              {previewSubs.map((sa) => (
                                <button
                                  key={sa.primarySid}
                                  type="button"
                                  className={`hist-role-pill hue-${sa.colorIndex}`}
                                  title={`点击回放子代理 #${sa.index}: ${sa.agentRole || sa.shortId}`}
                                  onClick={() => onOpenReplay(s.primarySid, sa.primarySid)}
                                >
                                  <span className={`hist-lane-dot hue-${sa.colorIndex}`} />
                                  <span>{sa.agentRole || `子代理 #${sa.index}`}</span>
                                </button>
                              ))}
                              {overflowSubCount > 0 && (
                                <button
                                  type="button"
                                  className="hist-role-more"
                                  onClick={() => onOpenReplay(s.primarySid)}
                                >
                                  +{overflowSubCount}
                                </button>
                              )}
                            </div>
                          )}

                          {s.webChatId && (
                            <span className="hist-chat-id nx-mono">#{s.webChatId.slice(0, 12)}</span>
                          )}

                          <span className="hist-time-text">{timeText}</span>
                        </div>
                      </div>

                      <div className="hist-sess-card__actions">
                        {hasWebUrl && (
                          <Button
                            size="xs"
                            variant="ghost"
                            title="打开关联的网页对话"
                            onClick={() =>
                              window.open(s.webUrl!, "_blank", "noopener,noreferrer")
                            }
                          >
                            <span>网页对话</span>
                            <IconExternalLink size={12} />
                          </Button>
                        )}

                        <Button
                          size="xs"
                          variant="standard"
                          onClick={() => onOpenReplay(s.primarySid)}
                        >
                          查看回放
                        </Button>

                        {s.archived ? (
                          <Button
                            size="xs"
                            variant="tonal"
                            disabled={isBusy}
                            onClick={() => void onRestoreSession(s)}
                          >
                            <IconRestore size={13} />
                            <span>恢复</span>
                          </Button>
                        ) : (
                          !s.active && (
                            <Button
                              size="xs"
                              variant="ghost"
                              disabled={isBusy}
                              onClick={() => void onArchiveSession(s)}
                            >
                              <IconArchive size={13} />
                              <span>归档</span>
                            </Button>
                          )
                        )}

                        <Button
                          size="xs"
                          variant="ghost"
                          className="vgo-btn--hover-danger"
                          disabled={isBusy}
                          title="从 SQLite 历史库彻底删除此会话"
                          onClick={() => onRequestPermanentDelete(s)}
                        >
                          <IconTrash size={13} />
                          <span>彻底删除…</span>
                        </Button>
                      </div>
                    </article>
                  );
                })}
              </div>
            </section>
          ))}
        </div>
      )}
    </div>
  );
}
