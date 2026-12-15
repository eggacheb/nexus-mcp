import { useMemo, useState } from "react";
import { formatRelativeTime } from "../../lib/api";
import type { NodeItem, TargetItem } from "../../lib/api";
import {
  IconCheck,
  IconFolder,
  IconFolderOpen,
  IconSearch,
} from "../../components/Icons";
import { Button, StatusIndicator, TextInput } from "../../components/ui";
import {
  DEFAULT_WORKSPACE_ID,
  type LogicalSession,
  type SettingsSubTab,
} from "./workspaceTypes";
import { formatPath, projectDisplayName } from "./workspaceUtils";

export interface NewChatTargetSectionProps {
  targets: TargetItem[];
  selectedProject: TargetItem | null;
  defaultRoot: string;
  remoteNodes: NodeItem[];
  nodeMap: Map<string, NodeItem>;
  logicalSessions: LogicalSession[];
  onSelectTarget: (targetId: string | null) => void;
  onOpenSettingsTab: (tab: SettingsSubTab) => void;
}

export function NewChatTargetSection({
  targets,
  selectedProject,
  defaultRoot,
  remoteNodes,
  nodeMap,
  logicalSessions,
  onSelectTarget,
  onOpenSettingsTab,
}: NewChatTargetSectionProps) {
  const [nodeFilter, setNodeFilter] = useState<string>("all");
  const [query, setQuery] = useState("");
  const [showAllTargets, setShowAllTargets] = useState(false);

  const workspaceStats = useMemo(() => {
    const map = new Map<string, { live: number; total: number; lastSeen: number }>();
    for (const s of logicalSessions) {
      const key = s.targetId ?? DEFAULT_WORKSPACE_ID;
      const prev = map.get(key) ?? { live: 0, total: 0, lastSeen: 0 };
      map.set(key, {
        live: prev.live + (s.active ? 1 : 0),
        total: prev.total + 1,
        lastSeen: Math.max(prev.lastSeen, s.lastSeen),
      });
    }
    return map;
  }, [logicalSessions]);

  const sortedTargets = useMemo(() => {
    const q = query.trim().toLowerCase();
    return [...targets]
      .filter((t) => {
        const tNode = t.nodeId || "local";
        if (nodeFilter !== "all" && tNode !== nodeFilter) return false;
        if (!q) return true;
        return (
          projectDisplayName(t).toLowerCase().includes(q) ||
          t.id.toLowerCase().includes(q) ||
          formatPath(t.path).toLowerCase().includes(q)
        );
      })
      .sort((a, b) => {
        const sa = workspaceStats.get(a.id);
        const sb = workspaceStats.get(b.id);
        const liveDiff = (sb?.live ?? 0) - (sa?.live ?? 0);
        if (liveDiff !== 0) return liveDiff;
        const seenDiff = (sb?.lastSeen ?? 0) - (sa?.lastSeen ?? 0);
        if (seenDiff !== 0) return seenDiff;
        return projectDisplayName(a).localeCompare(projectDisplayName(b), "zh-CN");
      });
  }, [targets, nodeFilter, query, workspaceStats]);

  const showDefaultCard = useMemo(() => {
    if (nodeFilter !== "all" && nodeFilter !== "local") return false;
    const q = query.trim().toLowerCase();
    if (!q) return true;
    return (
      "默认全局工作区本机主控local".includes(q) ||
      formatPath(defaultRoot).toLowerCase().includes(q)
    );
  }, [nodeFilter, query, defaultRoot]);

  const maxInitialProjects = showDefaultCard ? 5 : 6;
  const displayedTargets = useMemo(() => {
    if (showAllTargets || query.trim()) return sortedTargets;
    const top = sortedTargets.slice(0, maxInitialProjects);
    if (selectedProject && !top.some((t) => t.id === selectedProject.id)) {
      const found = sortedTargets.find((t) => t.id === selectedProject.id);
      if (found) {
        return [...top.slice(0, Math.max(0, maxInitialProjects - 1)), found];
      }
    }
    return top;
  }, [showAllTargets, query, sortedTargets, maxInitialProjects, selectedProject]);
  const hiddenCount = Math.max(0, sortedTargets.length - displayedTargets.length);
  const noMatches = !showDefaultCard && displayedTargets.length === 0;

  const selectedRemoteNode =
    selectedProject && selectedProject.nodeId && selectedProject.nodeId !== "local"
      ? nodeMap.get(selectedProject.nodeId) ?? null
      : null;
  const selectedNodeOffline = Boolean(
    selectedProject &&
      selectedProject.nodeId &&
      selectedProject.nodeId !== "local" &&
      (!selectedRemoteNode || !selectedRemoteNode.online)
  );
  const defaultStats = workspaceStats.get(DEFAULT_WORKSPACE_ID);

  return (
    <section className="nc-section">
      <div className="nc-section__head">
        <div className="nc-section__title-group">
          <span className="nc-step-badge">1</span>
          <h3 className="nc-section__title">选择目标工作区</h3>
          {remoteNodes.length > 0 && (
            <div className="nc-node-filters" role="tablist" aria-label="按设备节点筛选">
              <button
                type="button"
                className={`nc-filter-chip ${nodeFilter === "all" ? "is-active" : ""}`}
                onClick={() => setNodeFilter("all")}
              >
                全部 ({targets.length + 1})
              </button>
              <button
                type="button"
                className={`nc-filter-chip ${nodeFilter === "local" ? "is-active" : ""}`}
                onClick={() => setNodeFilter("local")}
              >
                <span className="nc-filter-dot is-online" />
                本机主控
              </button>
              {remoteNodes.map((n) => (
                <button
                  key={n.id}
                  type="button"
                  className={`nc-filter-chip ${nodeFilter === n.id ? "is-active" : ""}`}
                  onClick={() => setNodeFilter(n.id)}
                >
                  <span className={`nc-filter-dot ${n.online ? "is-online" : ""}`} />
                  {n.label || n.id}
                </button>
              ))}
            </div>
          )}
        </div>

        {targets.length > 3 && (
          <div style={{ width: 220 }}>
            <TextInput
              size="sm"
              value={query}
              onChange={setQuery}
              placeholder="筛选项目名称或路径…"
              prefix={<IconSearch size={14} />}
            />
          </div>
        )}
      </div>

      <div className="nc-target-grid" role="radiogroup" aria-label="可用工作区">
        {showDefaultCard && (
          <button
            type="button"
            role="radio"
            aria-checked={!selectedProject}
            className={`nc-target-card ${!selectedProject ? "is-selected" : ""}`.trim()}
            onClick={() => onSelectTarget(null)}
          >
            <div className="nc-target-card__top">
              <div className="nc-target-card__name-wrap">
                <span className="nc-target-card__icon">
                  <IconFolderOpen size={15} />
                </span>
                <span className="nc-target-card__name">默认全局工作区</span>
              </div>
              {!selectedProject && (
                <span className="nc-target-card__check">
                  <IconCheck size={12} />
                </span>
              )}
            </div>
            <div className="nc-target-card__path" title={formatPath(defaultRoot)}>
              {formatPath(defaultRoot) || "主控默认沙箱根目录"}
            </div>
            <div className="nc-target-card__foot">
              <span className="nc-node-tag">
                <span className="nc-filter-dot is-online" />
                本机主控 · local
              </span>
              <span>
                {defaultStats?.live
                  ? `${defaultStats.live} 个活跃会话`
                  : defaultStats?.lastSeen
                    ? formatRelativeTime(defaultStats.lastSeen)
                    : "随时可用"}
              </span>
            </div>
          </button>
        )}

        {displayedTargets.map((proj) => {
          const isSelected = selectedProject?.id === proj.id;
          const isRemote = Boolean(proj.nodeId && proj.nodeId !== "local");
          const rNode = isRemote ? nodeMap.get(proj.nodeId!) : null;
          const isOffline = isRemote && (!rNode || !rNode.online);
          const stats = workspaceStats.get(proj.id);

          return (
            <button
              key={proj.id}
              type="button"
              role="radio"
              aria-checked={isSelected}
              className={[
                "nc-target-card",
                isSelected ? "is-selected" : "",
                isOffline ? "is-offline" : "",
              ]
                .filter(Boolean)
                .join(" ")}
              onClick={() => onSelectTarget(proj.id)}
            >
              <div className="nc-target-card__top">
                <div className="nc-target-card__name-wrap">
                  <span className="nc-target-card__icon">
                    <IconFolder size={15} />
                  </span>
                  <span className="nc-target-card__name">{projectDisplayName(proj)}</span>
                </div>
                {isSelected && (
                  <span className="nc-target-card__check">
                    <IconCheck size={12} />
                  </span>
                )}
              </div>

              <div className="nc-target-card__path" title={formatPath(proj.path)}>
                {formatPath(proj.path)}
              </div>

              <div className="nc-target-card__foot">
                <span className={`nc-node-tag ${isOffline ? "is-offline" : ""}`.trim()}>
                  <span className={`nc-filter-dot ${isOffline ? "" : "is-online"}`} />
                  {isRemote
                    ? isOffline
                      ? `${rNode?.label || proj.nodeId} · 离线`
                      : `${rNode?.label || proj.nodeId}${typeof rNode?.rttMs === "number" ? ` · ${rNode.rttMs}ms` : ""}`
                    : "本机主控 · local"}
                </span>
                <span>
                  {stats?.live
                    ? `${stats.live} 个活跃`
                    : stats?.lastSeen
                      ? formatRelativeTime(stats.lastSeen)
                      : proj.id}
                </span>
              </div>
            </button>
          );
        })}
      </div>

      {noMatches && (
        <div className="nx-row-between st-banner">
          <span className="nx-muted">没有匹配当前筛选条件的工作区目标</span>
          <Button
            size="xs"
            onClick={() => {
              setQuery("");
              setNodeFilter("all");
            }}
          >
            重置筛选
          </Button>
        </div>
      )}

      {(hiddenCount > 0 || (showAllTargets && sortedTargets.length > maxInitialProjects)) && (
        <div className="nx-row-between">
          <span className="nx-muted">共 {targets.length} 个已登记项目</span>
          <button
            type="button"
            className="st-cell-link"
            onClick={() => setShowAllTargets((v) => !v)}
          >
            {showAllTargets ? "收起折叠列表" : `展开其余 ${hiddenCount} 个项目`}
          </button>
        </div>
      )}

      {selectedNodeOffline && selectedProject && (
        <div className="st-banner">
          <StatusIndicator
            tone="warning"
            label={`所选项目位于远端节点「${selectedRemoteNode?.label || selectedProject.nodeId}」，该节点当前离线，AI 绑定后将无法执行读写命令`}
          />
          <Button size="xs" onClick={() => onOpenSettingsTab("nodes")}>
            检查设备节点
          </Button>
        </div>
      )}
    </section>
  );
}
