import { useEffect, useMemo, useState } from "react";
import type { TargetItem } from "../../lib/api";
import { openExternalUrl } from "../../lib/tauriDesktop";
import {
  IconChevronDown,
  IconExternalLink,
  IconFolder,
  IconSearch,
  IconSessions,
  IconSubagent,
} from "../../components/Icons";
import {
  Button,
  Card,
  Collapse,
  EmptyState,
  PaginationBar,
  Segmented,
  TextInput,
  VirtualList,
  useToast,
} from "../../components/ui";
import type { AgentLaneFilter, LogicalSession } from "../workspace/workspaceTypes";
import { isExternalWebUrl } from "../workspace/workspaceUtils";
import {
  buildOrchestratorGenealogies,
  flattenSubagentGenealogies,
  type OrchestratorGenealogy,
} from "./agentGenealogy";
import {
  formatDateTimeShort,
  formatSpanDuration,
  isHistoricalWorkspace,
  lifecycleBadgeMeta,
  resolveWorkspaceLabel,
} from "./historyUtils";

type AgentsViewMode = "all" | "hive" | "flat";
type AgentsArchiveFilter = "all" | "archived" | "unarchived";

const AGENTS_PAGE_SIZE = 30;
const MAX_VISIBLE_BRANCHES = 5;

export interface HistoryAgentsPanelProps {
  sessions: LogicalSession[];
  loading: boolean;
  hasMoreServer?: boolean;
  loadingMoreServer?: boolean;
  onLoadMoreServer?: () => void;
  targetMap: Map<string, TargetItem>;
  resolveSessionTitle: (s: LogicalSession) => string;
  onOpenReplay: (orchestratorSid: string, lane?: AgentLaneFilter) => void;
}

export function HistoryAgentsPanel({
  sessions,
  loading,
  hasMoreServer = false,
  loadingMoreServer = false,
  onLoadMoreServer,
  targetMap,
  resolveSessionTitle,
  onOpenReplay,
}: HistoryAgentsPanelProps) {
  const toast = useToast();
  const [search, setSearch] = useState("");
  const [viewMode, setViewMode] = useState<AgentsViewMode>("all");
  const [archiveFilter, setArchiveFilter] = useState<AgentsArchiveFilter>("archived");
  const [manualOpenMap, setManualOpenMap] = useState<Record<string, boolean>>({});
  const [expandedAllBranches, setExpandedAllBranches] = useState<Record<string, boolean>>({});
  const [page, setPage] = useState(1);

  // Snapshot timestamp only when sessions refresh (eliminates 1s full-tree recompute thrash)
  const snapshotNow = useMemo(() => Date.now(), [sessions]);

  const allGenealogies = useMemo(
    () => buildOrchestratorGenealogies(sessions, resolveSessionTitle, snapshotNow),
    [sessions, resolveSessionTitle, snapshotNow]
  );

  const scopedGenealogies = useMemo(() => {
    if (archiveFilter === "archived") {
      return allGenealogies.filter((g) => g.session.archived);
    }
    if (archiveFilter === "unarchived") {
      return allGenealogies.filter((g) => !g.session.archived);
    }
    return allGenealogies;
  }, [allGenealogies, archiveFilter]);

  const hiveCount = useMemo(
    () => scopedGenealogies.filter((g) => g.subagents.length > 0).length,
    [scopedGenealogies]
  );

  const scopedFlatSubagents = useMemo(
    () => flattenSubagentGenealogies(scopedGenealogies),
    [scopedGenealogies]
  );

  const kw = search.trim().toLowerCase();

  const filteredTrees = useMemo(() => {
    return scopedGenealogies.filter((g) => {
      if (viewMode === "hive" && g.subagents.length === 0) return false;
      if (!kw) return true;
      const wsLabel = resolveWorkspaceLabel(g.session.targetId, targetMap).toLowerCase();
      const orchHit =
        g.title.toLowerCase().includes(kw) ||
        wsLabel.includes(kw) ||
        g.primarySid.toLowerCase().includes(kw) ||
        (g.session.webChatId ?? "").toLowerCase().includes(kw);
      const subHit = g.subagents.some(
        (n) =>
          n.roleLabel.toLowerCase().includes(kw) ||
          n.primarySid.toLowerCase().includes(kw) ||
          n.shortId.toLowerCase().includes(kw)
      );
      return orchHit || subHit;
    });
  }, [scopedGenealogies, viewMode, kw, targetMap]);

  const filteredFlat = useMemo(() => {
    if (viewMode !== "flat") return [];
    return scopedFlatSubagents.filter((entry) => {
      if (!kw) return true;
      const wsLabel = resolveWorkspaceLabel(entry.targetId, targetMap).toLowerCase();
      return (
        entry.node.roleLabel.toLowerCase().includes(kw) ||
        entry.orchestratorTitle.toLowerCase().includes(kw) ||
        wsLabel.includes(kw) ||
        entry.node.shortId.toLowerCase().includes(kw)
      );
    });
  }, [scopedFlatSubagents, viewMode, kw, targetMap]);

  useEffect(() => {
    setPage(1);
  }, [search, viewMode, archiveFilter]);

  const activeTotal = viewMode === "flat" ? filteredFlat.length : filteredTrees.length;
  const totalPages = Math.max(1, Math.ceil(activeTotal / AGENTS_PAGE_SIZE));
  const safePage = Math.min(page, totalPages);

  const pagedFlat = useMemo(() => {
    if (viewMode !== "flat") return [];
    const start = (safePage - 1) * AGENTS_PAGE_SIZE;
    return filteredFlat.slice(start, start + AGENTS_PAGE_SIZE);
  }, [viewMode, filteredFlat, safePage]);

  const pagedTrees = useMemo(() => {
    if (viewMode === "flat") return [];
    const start = (safePage - 1) * AGENTS_PAGE_SIZE;
    return filteredTrees.slice(start, start + AGENTS_PAGE_SIZE);
  }, [viewMode, filteredTrees, safePage]);

  const isTreeExpanded = (g: OrchestratorGenealogy, idx: number): boolean => {
    if (g.subagents.length === 0) return false;
    if (
      kw &&
      g.subagents.some(
        (n) =>
          n.roleLabel.toLowerCase().includes(kw) ||
          n.shortId.toLowerCase().includes(kw)
      )
    ) {
      return true;
    }
    if (g.primarySid in manualOpenMap) return manualOpenMap[g.primarySid];
    return idx < 4;
  };

  const toggleTree = (sid: string, currentOpen: boolean) => {
    setManualOpenMap((prev) => ({ ...prev, [sid]: !currentOpen }));
  };

  const hasFilters = Boolean(kw) || archiveFilter !== "all";

  return (
    <div className="nx-stack">
      <div className="hist-toolbar">
        <div className="hist-filter-search">
          <TextInput
            size="sm"
            value={search}
            onChange={setSearch}
            placeholder="筛选总代理或子代理…"
            prefix={<IconSearch size={14} />}
          />
        </div>

        <Segmented
          size="sm"
          value={viewMode}
          onChange={setViewMode}
          options={[
            {
              value: "all",
              label:
                scopedGenealogies.length > 0
                  ? `总代理 ${scopedGenealogies.length}`
                  : "总代理",
            },
            {
              value: "hive",
              label: hiveCount > 0 ? `多代理 ${hiveCount}` : "多代理",
            },
            {
              value: "flat",
              label:
                scopedFlatSubagents.length > 0
                  ? `子代理 ${scopedFlatSubagents.length}`
                  : "子代理",
            },
          ]}
        />

        <Segmented
          size="sm"
          value={archiveFilter}
          onChange={setArchiveFilter}
          options={[
            { value: "archived", label: "已归档" },
            { value: "all", label: "全部" },
          ]}
        />
      </div>

      {loading && sessions.length === 0 ? (
        <Card>
          <div className="hist-loading-hint nx-muted">正在加载…</div>
        </Card>
      ) : viewMode === "flat" ? (
        filteredFlat.length === 0 ? (
          <Card noPad>
            <EmptyState
              icon={<IconSubagent size={20} />}
              title={hasFilters ? "无匹配子代理" : "暂无子代理记录"}
            />
          </Card>
        ) : (
          <div className="st-group-card hist-flat-sub-list">
            <VirtualList
              items={pagedFlat}
              getKey={(entry) => `${entry.orchestratorSid}:${entry.node.primarySid}`}
              estimateHeight={54}
              resetKey={`flat:${safePage}:${archiveFilter}:${search}`}
              renderItem={(entry) => {
                const { node } = entry;
                const wsLabel = resolveWorkspaceLabel(entry.targetId, targetMap);
                const stMeta = lifecycleBadgeMeta(entry.lifecycleStatus);
                return (
                  <button
                    type="button"
                    className="hist-flat-sub-row"
                    onClick={() => onOpenReplay(entry.orchestratorSid, node.primarySid)}
                  >
                    <div className="hist-flat-sub-row__left">
                      <span className={`hist-lane-dot hue-${node.colorIndex}`} />
                      <span className="hist-flat-sub-row__role">{node.roleLabel}</span>
                      {node.connectionCount > 1 && (
                        <span className="hist-pool-chip">×{node.connectionCount} 连接</span>
                      )}
                      <span className="hist-orch-badge" title={entry.orchestratorTitle}>
                        总代理: {entry.orchestratorTitle}
                      </span>
                      <span
                        className={`hist-ws-tag${
                          isHistoricalWorkspace(entry.targetId, targetMap) ? " is-historical" : ""
                        }`}
                      >
                        <IconFolder size={12} />
                        <span>{wsLabel}</span>
                      </span>
                      <span className={`hist-status-pill ${stMeta.cls}`}>{stMeta.label}</span>
                    </div>

                    <div className="hist-flat-sub-row__right">
                      <span className="hist-metric-pill">
                        调用 <strong>{node.toolCallCount}</strong> 次
                      </span>
                      {node.errorCount > 0 && (
                        <span className="hist-err-chip">{node.errorCount} 错</span>
                      )}
                      <span className="hist-span-text">{formatSpanDuration(node.durationMs)}</span>
                      <span className="hist-time-text">{formatDateTimeShort(node.startedAt)}</span>
                      <span className="hist-replay-link">
                        回放 <IconExternalLink size={11} />
                      </span>
                    </div>
                  </button>
                );
              }}
            />

            <PaginationBar
              page={safePage}
              totalPages={totalPages}
              totalItems={filteredFlat.length}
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
        )
      ) : filteredTrees.length === 0 ? (
        <Card noPad>
          <EmptyState
            icon={<IconSessions size={20} />}
            title={
              viewMode === "hive" && !hasFilters
                ? "暂无多代理会话"
                : "无匹配总代理"
            }
          />
        </Card>
      ) : (
        <div className="st-group-card hist-genealogy-list">
          <VirtualList
            items={pagedTrees}
            getKey={(g) => g.primarySid}
            estimateHeight={72}
            resetKey={`tree:${safePage}:${viewMode}:${archiveFilter}:${search}`}
            renderItem={(g, idx) => {
              const open = isTreeExpanded(g, idx);
              const stMeta = lifecycleBadgeMeta(g.session.lifecycleStatus);
              const wsLabel = resolveWorkspaceLabel(g.session.targetId, targetMap);
              const hasWebUrl = isExternalWebUrl(g.session.webUrl);

              return (
                <section
                  className={`hist-tree-card ${open ? "is-open" : ""}`.trim()}
                >
                  <div className="hist-tree-card__head">
                    <div
                      role="button"
                      tabIndex={0}
                      className="hist-tree-card__info"
                      onClick={() => {
                        if (g.subagents.length > 0) toggleTree(g.primarySid, open);
                        else onOpenReplay(g.primarySid);
                      }}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" || e.key === " ") {
                          e.preventDefault();
                          if (g.subagents.length > 0) toggleTree(g.primarySid, open);
                          else onOpenReplay(g.primarySid);
                        }
                      }}
                    >
                      <span className="hist-tree-icon">
                        {g.subagents.length > 0 ? (
                          <IconSubagent size={15} />
                        ) : (
                          <IconSessions size={15} />
                        )}
                      </span>

                      <strong className="hist-tree-card__title" title={g.title}>
                        {g.title}
                      </strong>

                      <span className={`hist-status-pill ${stMeta.cls}`}>{stMeta.label}</span>

                      {g.subagents.length > 0 && (
                        <span
                          className={`hist-mode-pill ${
                            g.concurrencyMode === "hive_parallel" ? "is-parallel" : "is-serial"
                          }`}
                        >
                          {g.concurrencyMode === "hive_parallel" ? "蜂巢并行" : "串行委派"}
                        </span>
                      )}

                      <span
                        className={`hist-ws-tag${
                          isHistoricalWorkspace(g.session.targetId, targetMap) ? " is-historical" : ""
                        }`}
                      >
                        <IconFolder size={12} />
                        <span>{wsLabel}</span>
                      </span>

                      <span className="hist-metric-pill">
                        总调用 <strong>{g.totalToolCalls}</strong> 次
                      </span>

                      {g.subagents.length > 0 && open && (
                        <span className="hist-metric-pill">
                          子代理 <strong>{g.subagents.length}</strong> 个
                        </span>
                      )}

                      {g.totalErrors > 0 && (
                        <span className="hist-err-chip">报错 {g.totalErrors}</span>
                      )}

                      <span className="hist-span-text">
                        跨度 {formatSpanDuration(g.spanMs)} · {formatDateTimeShort(g.treeEndMs)}
                      </span>
                    </div>

                    <div className="hist-tree-card__actions">
                      {hasWebUrl && (
                        <Button
                          size="xs"
                          variant="ghost"
                          onClick={() => {
                            void openExternalUrl(g.session.webUrl!).then((ok) => {
                              if (!ok) toast("无法打开外部网页链接，请检查链接或系统默认浏览器", "error");
                            });
                          }}
                        >
                          <span>网页会话</span>
                          <IconExternalLink size={12} />
                        </Button>
                      )}
                      {!g.isOrphanGroup && (
                        <Button size="xs" variant="ghost" onClick={() => onOpenReplay(g.primarySid, "MAIN")}>
                          主代理轨迹
                        </Button>
                      )}
                      <Button size="xs" variant="standard" onClick={() => onOpenReplay(g.primarySid, "ALL")}>
                        完整回放
                      </Button>
                      {g.subagents.length > 0 && (
                        <button
                          type="button"
                          aria-expanded={open}
                          title={open ? "收起子代理" : `展开 ${g.subagents.length} 个子代理`}
                          className={`ws-tool-fold-pill ${open ? "is-open" : ""}`.trim()}
                          style={{ border: 0, background: "transparent", cursor: "pointer" }}
                          onClick={(e) => {
                            e.stopPropagation();
                            toggleTree(g.primarySid, open);
                          }}
                        >
                          <IconChevronDown
                            size={14}
                            className={`ws-tool-fold-chev ${open ? "is-open" : ""}`.trim()}
                          />
                        </button>
                      )}
                    </div>
                  </div>

                  {g.subagents.length > 0 && (
                    <Collapse open={open}>
                      <div className="st-flush-band hist-sub-branches">
                        {(() => {
                          const showAllBranches = Boolean(kw) || Boolean(expandedAllBranches[g.primarySid]);
                          const visibleBranches = showAllBranches
                            ? g.subagents
                            : g.subagents.slice(0, MAX_VISIBLE_BRANCHES);
                          const hiddenBranches = g.subagents.length - visibleBranches.length;

                          return (
                            <>
                              {visibleBranches.map((node, sIdx) => {
                                const isLast = sIdx === visibleBranches.length - 1 && hiddenBranches === 0;
                                const isSearchHit =
                                  Boolean(kw) &&
                                  (node.roleLabel.toLowerCase().includes(kw) ||
                                    node.shortId.toLowerCase().includes(kw));

                                return (
                                  <button
                                    key={node.primarySid}
                                    type="button"
                                    className={`hist-branch-row ${isLast ? "is-last" : ""} ${
                                      isSearchHit ? "is-search-hit" : ""
                                    }`.trim()}
                                    title={`查看子代理 #${node.index} (${node.roleLabel}) 工具调用回放`}
                                    onClick={() => onOpenReplay(g.primarySid, node.primarySid)}
                                  >
                                    <span className="hist-branch-guide" aria-hidden="true" />
                                    <span className={`hist-lane-dot hue-${node.colorIndex}`} />
                                    <span className="hist-branch-idx">#{node.index}</span>
                                    <span className="hist-branch-role">{node.roleLabel}</span>
                                    {node.connectionCount > 1 && (
                                      <span className="hist-pool-chip">×{node.connectionCount} 连接</span>
                                    )}

                                    <div
                                      className="hist-wave-track"
                                      title={`相对时间窗口：起点 ${node.offsetPct.toFixed(0)}%，跨度 ${formatSpanDuration(node.durationMs)}`}
                                    >
                                      <span
                                        className={`hist-wave-fill hue-${node.colorIndex}`}
                                        style={{
                                          left: `${node.offsetPct}%`,
                                          width: `${node.widthPct}%`,
                                        }}
                                      />
                                    </div>

                                    <div className="hist-branch-metrics">
                                      <span className="hist-branch-calls">
                                        {node.toolCallCount} 次调用
                                      </span>
                                      {node.errorCount > 0 && (
                                        <span className="hist-err-chip">{node.errorCount} 错</span>
                                      )}
                                      <span className="hist-branch-dur">
                                        {formatSpanDuration(node.durationMs)}
                                      </span>
                                    </div>
                                  </button>
                                );
                              })}
                              {hiddenBranches > 0 && (
                                <button
                                  type="button"
                                  className="hist-branch-row is-last"
                                  onClick={() =>
                                    setExpandedAllBranches((prev) => ({
                                      ...prev,
                                      [g.primarySid]: true,
                                    }))
                                  }
                                >
                                  <span className="hist-branch-guide" aria-hidden="true" />
                                  <span className="nx-muted">展开显示 ({hiddenBranches})</span>
                                </button>
                              )}
                              {showAllBranches && !kw && g.subagents.length > MAX_VISIBLE_BRANCHES && (
                                <button
                                  type="button"
                                  className="hist-branch-row is-last"
                                  onClick={() =>
                                    setExpandedAllBranches((prev) => ({
                                      ...prev,
                                      [g.primarySid]: false,
                                    }))
                                  }
                                >
                                  <span className="hist-branch-guide" aria-hidden="true" />
                                  <span className="nx-muted">收起</span>
                                </button>
                              )}
                            </>
                          );
                        })()}
                      </div>
                    </Collapse>
                  )}
                </section>
              );
            }}
          />

          <PaginationBar
            page={safePage}
            totalPages={totalPages}
            totalItems={filteredTrees.length}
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
