import { useMemo, useState } from "react";
import type { TargetItem } from "../../lib/api";
import { openExternalUrl } from "../../lib/tauriDesktop";
import {
  IconExternalLink,
  IconFolder,
  IconSearch,
  IconSessions,
  IconSubagent,
} from "../../components/Icons";
import {
  Button,
  Card,
  useToast,
  Collapse,
  EmptyState,
  Segmented,
  TextInput,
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

export interface HistoryAgentsPanelProps {
  sessions: LogicalSession[];
  loading: boolean;
  targetMap: Map<string, TargetItem>;
  nowTick: number;
  resolveSessionTitle: (s: LogicalSession) => string;
  onOpenReplay: (orchestratorSid: string, lane?: AgentLaneFilter) => void;
}

export function HistoryAgentsPanel({
  sessions,
  loading,
  targetMap,
  nowTick,
  resolveSessionTitle,
  onOpenReplay,
}: HistoryAgentsPanelProps) {
  const toast = useToast();
  const [search, setSearch] = useState("");
  const [viewMode, setViewMode] = useState<AgentsViewMode>("all");
  const [archiveFilter, setArchiveFilter] = useState<AgentsArchiveFilter>("all");
  const [manualOpenMap, setManualOpenMap] = useState<Record<string, boolean>>({});

  const allGenealogies = useMemo(
    () => buildOrchestratorGenealogies(sessions, resolveSessionTitle, nowTick),
    [sessions, resolveSessionTitle, nowTick]
  );

  const hiveCount = useMemo(
    () => allGenealogies.filter((g) => g.subagents.length > 0).length,
    [allGenealogies]
  );

  const allFlatSubagents = useMemo(
    () => flattenSubagentGenealogies(allGenealogies),
    [allGenealogies]
  );

  const kw = search.trim().toLowerCase();

  const filteredTrees = useMemo(() => {
    return allGenealogies.filter((g) => {
      if (viewMode === "hive" && g.subagents.length === 0) return false;
      if (archiveFilter === "archived" && !g.session.archived) return false;
      if (archiveFilter === "unarchived" && g.session.archived) return false;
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
  }, [allGenealogies, viewMode, archiveFilter, kw, targetMap]);

  const filteredFlat = useMemo(() => {
    if (viewMode !== "flat") return [];
    return allFlatSubagents.filter((entry) => {
      if (archiveFilter === "archived" && !entry.archived) return false;
      if (archiveFilter === "unarchived" && entry.archived) return false;
      if (!kw) return true;
      const wsLabel = resolveWorkspaceLabel(entry.targetId, targetMap).toLowerCase();
      return (
        entry.node.roleLabel.toLowerCase().includes(kw) ||
        entry.orchestratorTitle.toLowerCase().includes(kw) ||
        wsLabel.includes(kw) ||
        entry.node.shortId.toLowerCase().includes(kw)
      );
    });
  }, [allFlatSubagents, viewMode, archiveFilter, kw, targetMap]);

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
    return idx < 6;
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
            placeholder="搜索总代理标题或子代理角色名（命中子代理时自动展开谱系树并高亮）…"
            prefix={<IconSearch size={14} />}
          />
        </div>

        <Segmented
          size="sm"
          value={viewMode}
          onChange={setViewMode}
          options={[
            { value: "all", label: `全部总代理 (${allGenealogies.length})` },
            { value: "hive", label: `蜂巢多代理 (${hiveCount})` },
            { value: "flat", label: `全部子代理平铺 (${allFlatSubagents.length})` },
          ]}
        />

        <Segmented
          size="sm"
          value={archiveFilter}
          onChange={setArchiveFilter}
          options={[
            { value: "all", label: "全部" },
            { value: "archived", label: "已归档" },
            { value: "unarchived", label: "未归档" },
          ]}
        />
      </div>

      {loading && sessions.length === 0 ? (
        <Card>
          <div className="hist-loading-hint nx-muted">正在构建总代理与蜂巢子代理谱系…</div>
        </Card>
      ) : viewMode === "flat" ? (
        filteredFlat.length === 0 ? (
          <Card noPad>
            <EmptyState
              icon={<IconSubagent size={20} />}
              title={hasFilters ? "没有匹配的历史子代理记录" : "暂无历史子代理执行记录"}
              desc="当主控会话派发并行探索或串行执行子代理（调用 target_bind 标记 is_subagent 与 agent_role）后，所有子代理轨迹会按时间轴记录在此。"
            />
          </Card>
        ) : (
          <div className="st-group-card hist-flat-sub-list">
            {filteredFlat.map((entry) => {
              const { node } = entry;
              const wsLabel = resolveWorkspaceLabel(entry.targetId, targetMap);
              const stMeta = lifecycleBadgeMeta(entry.lifecycleStatus);
              return (
                <button
                  key={`${entry.orchestratorSid}:${node.primarySid}`}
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
            })}
          </div>
        )
      ) : filteredTrees.length === 0 ? (
        <Card noPad>
          <EmptyState
            icon={<IconSessions size={20} />}
            title={
              viewMode === "hive" && !hasFilters
                ? "暂无包含子代理的蜂巢多代理会话"
                : "未找到匹配的历史总代理谱系"
            }
            desc={
              viewMode === "hive" && !hasFilters
                ? "可切换至「全部总代理」查看单代理历史会话。"
                : "可调整搜索关键词或归档状态筛选。"
            }
          />
        </Card>
      ) : (
        <div className="st-group-card hist-genealogy-list">
          {filteredTrees.map((g, idx) => {
            const open = isTreeExpanded(g, idx);
            const stMeta = lifecycleBadgeMeta(g.session.lifecycleStatus);
            const wsLabel = resolveWorkspaceLabel(g.session.targetId, targetMap);
            const hasWebUrl = isExternalWebUrl(g.session.webUrl);

            return (
              <section
                key={g.primarySid}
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
                      <span className="job-fold-zone is-compact">
                        <span className="job-fold-sep" aria-hidden="true" />
                        <button
                          type="button"
                          aria-expanded={open}
                          className={`job-fold-btn is-compact ${open ? "is-open" : ""}`}
                          onClick={(e) => {
                            e.stopPropagation();
                            toggleTree(g.primarySid, open);
                          }}
                        >
                          <span>{open ? "收起" : `展开 ${g.subagents.length} 子代理`}</span>
                          <span className="job-fold-btn__caret" aria-hidden="true">
                            {open ? "▴" : "▾"}
                          </span>
                        </button>
                      </span>
                    )}
                  </div>
                </div>

                {g.subagents.length > 0 && (
                  <Collapse open={open}>
                    <div className="st-flush-band hist-sub-branches">
                      {g.subagents.map((node, sIdx) => {
                        const isLast = sIdx === g.subagents.length - 1;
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
                            title={`点击查看子代理 #${node.index} (${node.roleLabel}) 完整工具调用回放`}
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
                    </div>
                  </Collapse>
                )}
              </section>
            );
          })}
        </div>
      )}
    </div>
  );
}
