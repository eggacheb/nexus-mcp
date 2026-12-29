import { useMemo } from "react";
import type { TargetItem } from "../../lib/api";
import { IconRefresh, IconSearch, IconTerminal } from "../../components/Icons";
import {
  Button,
  Card,
  EmptyState,
  Segmented,
  Select,
  TextInput,
  VirtualList,
} from "../../components/ui";
import type { AgentLaneFilter, LogicalSession } from "../workspace/workspaceTypes";
import { HistoryToolCallCard } from "./HistoryToolCallCard";
import { collectWorkspaceFilterOptions } from "./historyUtils";
import {
  useHistoryToolsQuery,
  type ToolCategoryFilter,
  type ToolStatusFilter,
} from "./useHistoryToolsQuery";

export interface HistoryToolsTabProps {
  sessions: LogicalSession[];
  targets: TargetItem[];
  targetMap: Map<string, TargetItem>;
  copiedKey: string | null;
  onCopyText: (text: string, msg: string, inlineKey?: string) => void;
  onJumpToReplay: (orchestratorSid: string, lane: AgentLaneFilter) => void;
}

function formatTabLabel(
  base: string,
  count: number | undefined,
  suffixPlus = false
): string {
  if (count === undefined || count <= 0) return base;
  return `${base} ${count}${suffixPlus ? "+" : ""}`;
}

export function HistoryToolsTab({
  sessions,
  targets,
  targetMap,
  copiedKey,
  onCopyText,
  onJumpToReplay,
}: HistoryToolsTabProps) {
  const {
    search,
    setSearch,
    category,
    setCategory,
    status,
    setStatus,
    targetFilter,
    setTargetFilter,
    calls,
    counts,
    hasMore,
    loading,
    loadingMore,
    error,
    reload,
    loadMore,
  } = useHistoryToolsQuery();

  const workspaceOptions = useMemo(
    () => collectWorkspaceFilterOptions(sessions, targets, targetMap),
    [sessions, targets, targetMap]
  );

  const partialSuffix = !counts.serverExact && counts.hasMore;
  const unfilteredGlobal =
    targetFilter === "all" && !search.trim() && status === "all" && category === "all";

  const categoryOptions = useMemo<Array<{ value: ToolCategoryFilter; label: string }>>(
    () => [
      {
        value: "all",
        label: formatTabLabel(
          "全部",
          counts.all,
          partialSuffix && !unfilteredGlobal
        ),
      },
      {
        value: "shell",
        label: formatTabLabel("Shell", counts.shell, partialSuffix && category === "shell"),
      },
      {
        value: "write",
        label: formatTabLabel("写入", counts.write, partialSuffix && category === "write"),
      },
      {
        value: "read",
        label: formatTabLabel("读取", counts.read, partialSuffix && category === "read"),
      },
      {
        value: "upstream",
        label: formatTabLabel("上游", counts.upstream, partialSuffix && category === "upstream"),
      },
    ],
    [counts, partialSuffix, unfilteredGlobal, category]
  );

  const statusOptions = useMemo<Array<{ value: ToolStatusFilter; label: string }>>(
    () => [
      {
        value: "all",
        label: formatTabLabel(
          "全部",
          counts.statusAll,
          partialSuffix && !unfilteredGlobal
        ),
      },
      {
        value: "error",
        label: formatTabLabel("报错", counts.error, partialSuffix && status === "error"),
      },
      {
        value: "ok",
        label: formatTabLabel("成功", counts.ok, partialSuffix && status === "ok"),
      },
    ],
    [counts, partialSuffix, unfilteredGlobal, status]
  );

  const hasActiveFilters =
    Boolean(search.trim()) || category !== "all" || status !== "all" || targetFilter !== "all";

  return (
    <div className="nx-stack">
      <div className="hist-toolbar">
        <div className="hist-filter-search">
          <TextInput
            size="sm"
            value={search}
            onChange={setSearch}
            placeholder="筛选命令、路径、工具或报错…"
            prefix={<IconSearch size={14} />}
          />
        </div>

        <Segmented
          size="sm"
          value={category}
          options={categoryOptions}
          onChange={setCategory}
        />

        <Segmented
          size="sm"
          value={status}
          options={statusOptions}
          onChange={setStatus}
        />

        <Select
          size="sm"
          minWidth={158}
          value={targetFilter}
          options={workspaceOptions}
          onChange={setTargetFilter}
        />

        <Button
          size="sm"
          variant="ghost"
          disabled={loading}
          onClick={() => void reload()}
          title="刷新检索结果"
        >
          <IconRefresh size={14} className={loading ? "is-spinning" : ""} />
        </Button>
      </div>

      {error ? (
        <Card>
          <div className="nx-row-between">
            <span className="nx-muted">加载历史工具调用失败：{error}</span>
            <Button size="sm" onClick={() => void reload()}>
              重试
            </Button>
          </div>
        </Card>
      ) : loading && calls.length === 0 ? (
        <Card>
          <div className="hist-loading-hint nx-muted">正在加载…</div>
        </Card>
      ) : calls.length === 0 ? (
        <Card noPad>
          <EmptyState
            icon={<IconTerminal size={20} />}
            title={hasActiveFilters ? "无匹配调用记录" : "暂无工具调用记录"}
            action={
              hasActiveFilters ? (
                <Button
                  size="sm"
                  onClick={() => {
                    setSearch("");
                    setCategory("all");
                    setStatus("all");
                    setTargetFilter("all");
                  }}
                >
                  重置筛选
                </Button>
              ) : undefined
            }
          />
        </Card>
      ) : (
        <div className="st-group-card hist-tools-list">
          <VirtualList
            items={calls}
            getKey={(tc) => tc.id}
            estimateHeight={64}
            resetKey={`${category}:${status}:${targetFilter}:${search}`}
            onReachEnd={hasMore && !loadingMore ? () => void loadMore() : undefined}
            renderItem={(tc) => (
              <HistoryToolCallCard
                call={tc}
                targetMap={targetMap}
                copiedKey={copiedKey}
                onCopyText={onCopyText}
                onJumpToReplay={onJumpToReplay}
              />
            )}
            footer={
              hasMore ? (
                <div className="st-group-foot">
                  <Button
                    size="xs"
                    variant="standard"
                    disabled={loadingMore}
                    onClick={() => void loadMore()}
                  >
                    {loadingMore ? "加载中…" : `加载更多（已加载 ${calls.length} 条）`}
                  </Button>
                </div>
              ) : calls.length > 0 ? (
                <div className="nx-pager">
                  <span>共 {calls.length} 条调用</span>
                </div>
              ) : null
            }
          />
        </div>
      )}
    </div>
  );
}
