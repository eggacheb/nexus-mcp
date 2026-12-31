import { useEffect, useMemo, useState } from "react";
import type { TargetItem } from "../../lib/api";
import { openExternalUrl } from "../../lib/tauriDesktop";
import {
  IconArchive,
  IconExternalLink,
  IconHistory,
  IconPin,
  IconRestore,
  IconSearch,
  IconTrash,
} from "../../components/Icons";
import {
  Button,
  Card,
  EmptyState,
  PaginationBar,
  Segmented,
  Select,
  TextInput,
  VirtualList,
  useToast,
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
  resolveWorkspaceLabel,
} from "./historyUtils";

export type HistorySessionFilterMode = "all" | "archived" | "active_dormant" | "pinned";

const SESSIONS_PAGE_SIZE = 40;

type FlatSessionRow =
  | { kind: "header"; key: string; label: string; count: number }
  | { kind: "session"; key: string; session: LogicalSession };

export interface HistorySessionsPanelProps {
  sessions: LogicalSession[];
  loading: boolean;
  hasMoreServer?: boolean;
  loadingMoreServer?: boolean;
  onLoadMoreServer?: () => void;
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
  hasMoreServer = false,
  loadingMoreServer = false,
  onLoadMoreServer,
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
  const toast = useToast();
  const [search, setSearch] = useState("");
  const [stateFilter, setStateFilter] = useState<HistorySessionFilterMode>("archived");
  const [targetFilter, setTargetFilter] = useState<string>("all");
  const [page, setPage] = useState(1);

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

  useEffect(() => {
    setPage(1);
  }, [search, stateFilter, targetFilter]);

  const totalPages = Math.max(1, Math.ceil(filtered.length / SESSIONS_PAGE_SIZE));
  const safePage = Math.min(page, totalPages);

  const pageSlice = useMemo(() => {
    const start = (safePage - 1) * SESSIONS_PAGE_SIZE;
    return filtered.slice(start, start + SESSIONS_PAGE_SIZE);
  }, [filtered, safePage]);

  const flatRows = useMemo<FlatSessionRow[]>(() => {
    const buckets = groupByTimeBucket(pageSlice, (s) =>
      s.archived ? s.archivedAt || s.lastSeen : s.lastSeen
    );
    const out: FlatSessionRow[] = [];
    for (const bucket of buckets) {
      out.push({
        kind: "header",
        key: `hdr:${bucket.key}`,
        label: bucket.label,
        count: bucket.items.length,
      });
      for (const s of bucket.items) {
        out.push({
          kind: "session",
          key: `sess:${s.id}:${s.archived ? "arch" : "live"}`,
          session: s,
        });
      }
    }
    return out;
  }, [pageSlice]);

  const hasFilters =
    Boolean(search.trim()) || stateFilter !== "archived" || targetFilter !== "all";

  return (
    <div className="nx-stack">
      <div className="hist-toolbar">
        <div className="hist-filter-search">
          <TextInput
            size="sm"
            value={search}
            onChange={setSearch}
            placeholder="筛选会话、角色或工作区…"
            prefix={<IconSearch size={14} />}
          />
        </div>

        <Segmented
          size="sm"
          value={stateFilter}
          onChange={setStateFilter}
          options={[
            {
              value: "archived",
              label: archivedCount > 0 ? `已归档 ${archivedCount}` : "已归档",
            },
            { value: "all", label: sessions.length > 0 ? `全部 ${sessions.length}` : "全部" },
            ...(pinnedCount > 0 || stateFilter === "pinned"
              ? [{ value: "pinned" as const, label: `已置顶 ${pinnedCount}` }]
              : []),
          ]}
        />

        {workspaceOptions.length > 2 && (
          <Select
            size="sm"
            minWidth={152}
            value={targetFilter}
            options={workspaceOptions}
            onChange={setTargetFilter}
          />
        )}
      </div>

      {loading && sessions.length === 0 ? (
        <Card>
          <div className="hist-loading-hint nx-muted">正在加载历史会话…</div>
        </Card>
      ) : flatRows.length === 0 ? (
        <Card noPad>
          <EmptyState
            icon={<IconHistory size={20} />}
            title={hasFilters ? "无匹配会话" : "暂无历史会话"}
            action={
              hasFilters ? (
                <Button
                  size="sm"
                  onClick={() => {
                    setSearch("");
                    setStateFilter("archived");
                    setTargetFilter("all");
                  }}
                >
                  清除筛选
                </Button>
              ) : undefined
            }
          />
        </Card>
      ) : (
        <div className="st-group-card hist-group-card">
          <VirtualList
            items={flatRows}
            getKey={(row) => row.key}
            estimateHeight={74}
            resetKey={`${safePage}:${stateFilter}:${targetFilter}:${search}`}
            renderItem={(row) => {
              if (row.kind === "header") {
                return (
                  <div className="hist-vlist-bucket">
                    <span>{row.label}</span>
                    <span className="hist-vlist-bucket__count">{row.count}</span>
                  </div>
                );
              }
              const s = row.session;
              const title = resolveSessionTitle(s);
              const pinned = isSessionPinned(s);
              const wsLabel = resolveWorkspaceLabel(s.targetId, targetMap);
              const isHistWs = isHistoricalWorkspace(s.targetId, targetMap);
              const hasWebUrl = isExternalWebUrl(s.webUrl);
              const isBusy = busySid === s.id;
              const timeText = s.archived
                ? `${formatDateTimeShort(s.archivedAt || s.lastSeen)} 归档`
                : formatDateTimeShort(s.lastSeen);

              return (
                <article
                  className={`hist-sess-card ${s.archived ? "is-archived" : ""} ${
                    pinned ? "is-pinned" : ""
                  }`.trim()}
                >
                  <div className="hist-sess-card__main">
                    <div className="hist-sess-card__title-row">
                      <button
                        type="button"
                        className={`hist-pin-btn ${pinned ? "is-pinned" : ""}`.trim()}
                        title={pinned ? "取消置顶" : "置顶会话（免于自动归档与自动清理）"}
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

                      {s.active ? (
                        <span className="hist-status-pill is-active">运行中</span>
                      ) : s.archived ? (
                        <span className="hist-status-pill is-archived">已归档</span>
                      ) : null}
                    </div>

                    <div className="hist-sess-card__sub-row">
                      <span className={isHistWs ? "hist-sub-item is-muted" : "hist-sub-item"}>
                        {wsLabel}
                      </span>

                      <span className="hist-sub-dot">·</span>
                      <span className="hist-sub-item">{s.totalToolCalls} 次调用</span>

                      {s.subagents.length > 0 && (
                        <>
                          <span className="hist-sub-dot">·</span>
                          <button
                            type="button"
                            className="hist-sub-link"
                            onClick={() => onOpenReplay(s.primarySid)}
                            title={s.subagents
                              .map((sa) => sa.agentRole || `子代理 #${sa.index}`)
                              .join("、")}
                          >
                            {s.subagents.length} 个子代理
                          </button>
                        </>
                      )}

                      {s.errorCount > 0 && (
                        <>
                          <span className="hist-sub-dot">·</span>
                          <span className="hist-sub-err">{s.errorCount} 报错</span>
                        </>
                      )}

                      <span className="hist-sub-dot">·</span>
                      <span className="hist-sub-time">{timeText}</span>
                    </div>
                  </div>

                  <div className="hist-sess-card__actions">
                    {hasWebUrl && (
                      <button
                        type="button"
                        className="hist-icon-action"
                        title="打开关联网页会话"
                        onClick={() => {
                          void openExternalUrl(s.webUrl!).then((ok) => {
                            if (!ok) toast("无法打开外部网页链接，请检查链接或系统默认浏览器", "error");
                          });
                        }}
                      >
                        <IconExternalLink size={14} />
                      </button>
                    )}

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
                      variant="standard"
                      onClick={() => onOpenReplay(s.primarySid)}
                    >
                      回放
                    </Button>

                    <button
                      type="button"
                      className="hist-icon-action is-danger"
                      disabled={isBusy}
                      title="彻底删除此历史记录"
                      onClick={() => onRequestPermanentDelete(s)}
                    >
                      <IconTrash size={14} />
                    </button>
                  </div>
                </article>
              );
            }}
          />

          <PaginationBar
            page={safePage}
            totalPages={totalPages}
            totalItems={filtered.length}
            onPageChange={setPage}
            extra={
              hasMoreServer && onLoadMoreServer ? (
                <Button
                  size="xs"
                  variant="standard"
                  disabled={loadingMoreServer}
                  onClick={onLoadMoreServer}
                >
                  {loadingMoreServer ? "加载中…" : "加载更早"}
                </Button>
              ) : undefined
            }
          />
        </div>
      )}
    </div>
  );
}
