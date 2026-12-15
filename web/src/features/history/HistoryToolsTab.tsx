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

const CATEGORY_OPTIONS: Array<{ value: ToolCategoryFilter; label: string }> = [
  { value: "all", label: "全部工具" },
  { value: "shell", label: "Shell 命令" },
  { value: "write", label: "文件修改" },
  { value: "read", label: "检索读取" },
  { value: "upstream", label: "上游 MCP" },
];

const STATUS_OPTIONS: Array<{ value: ToolStatusFilter; label: string }> = [
  { value: "all", label: "全部" },
  { value: "error", label: "仅看报错" },
  { value: "ok", label: "成功" },
];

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

  const hasActiveFilters =
    Boolean(search.trim()) || category !== "all" || status !== "all" || targetFilter !== "all";

  return (
    <div className="nx-stack">
      <Card className="hist-filter-card">
        <div className="hist-filter-row">
          <div className="hist-filter-search">
            <TextInput
              size="sm"
              value={search}
              onChange={setSearch}
              placeholder="搜索历史 bash 命令、文件路径、工具名、报错输出或子代理角色…"
              prefix={<IconSearch size={14} />}
            />
          </div>

          <Segmented
            size="sm"
            value={category}
            options={CATEGORY_OPTIONS}
            onChange={setCategory}
          />

          <Segmented
            size="sm"
            value={status}
            options={STATUS_OPTIONS}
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
      </Card>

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
          <div className="hist-loading-hint nx-muted">正在检索 SQLite 历史工具调用库…</div>
        </Card>
      ) : calls.length === 0 ? (
        <Card noPad>
          <EmptyState
            icon={<IconTerminal size={20} />}
            title={hasActiveFilters ? "未检索到匹配的历史工具调用" : "暂无历史工具调用记录"}
            desc={
              hasActiveFilters
                ? "可尝试放宽工具类别、状态或关键词筛选条件。"
                : "所有总代理与子代理执行的命令、文件读写和上游工具调用都会按需 Zlib 压缩保存在 history.db 中。"
            }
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
                  重置筛选条件
                </Button>
              ) : undefined
            }
          />
        </Card>
      ) : (
        <div className="hist-tools-list">
          {calls.map((tc) => (
            <HistoryToolCallCard
              key={tc.id}
              call={tc}
              targetMap={targetMap}
              copiedKey={copiedKey}
              onCopyText={onCopyText}
              onJumpToReplay={onJumpToReplay}
            />
          ))}

          {hasMore && (
            <div className="hist-load-more">
              <Button
                size="sm"
                variant="standard"
                disabled={loadingMore}
                onClick={() => void loadMore()}
              >
                {loadingMore ? "加载中…" : "加载更多历史工具调用"}
              </Button>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
