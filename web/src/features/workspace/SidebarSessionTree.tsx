import React, { useState } from "react";
import { formatLiveElapsed } from "../../lib/api";
import type { BackgroundJobItem, NodeItem, TargetItem, ToolCallRecord } from "../../lib/api";
import {
  IconArchive, IconChevronDown, IconCompose, IconFolder, IconFolderOpen,
  IconMessage, IconMoreHorizontal, IconPin, IconPlus, IconSubagent,
} from "../../components/Icons";
import { Collapse } from "../../components/ui";
import { resolveSubagentDisplayInfo } from "./sessionClustering";
import {
  DEFAULT_WORKSPACE_ID, MAX_VISIBLE_CHILDREN, type AgentLaneFilter, type ContextMenuState,
  type InspectorTab, type JobsScopeMode, type LogicalSession, type MainView, type Selection,
} from "./workspaceTypes";
import { computeSubagentElapsed, formatPath, projectDisplayName, shortSid } from "./workspaceUtils";

export interface SidebarSessionTreeProps {
  loading: boolean;
  mainView: MainView;
  setMainView: (view: MainView) => void;
  inspectorTab: InspectorTab;
  setInspectorTab: (tab: InspectorTab) => void;
  setJobsScope: (scope: JobsScopeMode) => void;
  effectiveAgentFilter: AgentLaneFilter;
  setAgentFilter: (filter: AgentLaneFilter) => void;
  selection: Selection;
  setSelection: (sel: Selection) => void;
  selectedSession: LogicalSession | null;
  pinnedList: LogicalSession[];
  sessionsByFolder: Map<string, LogicalSession[]>;
  showDefaultFolder: boolean;
  visibleProjects: TargetItem[];
  nodeMap: Map<string, NodeItem>;
  defaultRoot: string;
  activeLogicalCount: number;
  focusActive: boolean;
  bgJobs: BackgroundJobItem[];
  toolCalls: ToolCallRecord[];
  nowTick: number;
  ctxMenu: ContextMenuState;
  resolveSessionTitle: (s: LogicalSession) => string;
  isSessionPinned: (s: LogicalSession) => boolean;
  openNewChatView: (proj: TargetItem | typeof DEFAULT_WORKSPACE_ID | null) => void;
  openCreateProject: () => void;
  openContextMenu: (e: React.MouseEvent, menu: NonNullable<ContextMenuState>) => void;
  openAnchorMenu: (
    e: React.MouseEvent<HTMLButtonElement>,
    menu: NonNullable<ContextMenuState>
  ) => void;
  busySid: string | null;
  onArchiveSession: (s: LogicalSession) => Promise<void>;
  pruning?: boolean;
}

export function SidebarSessionTree({
  loading,
  mainView,
  setMainView,
  inspectorTab,
  setInspectorTab,
  setJobsScope,
  effectiveAgentFilter,
  setAgentFilter,
  selection,
  setSelection,
  selectedSession,
  pinnedList,
  sessionsByFolder,
  showDefaultFolder,
  visibleProjects,
  nodeMap,
  defaultRoot,
  activeLogicalCount,
  focusActive,
  bgJobs,
  toolCalls,
  nowTick,
  ctxMenu,
  resolveSessionTitle,
  isSessionPinned,
  openNewChatView,
  openCreateProject,
  openContextMenu,
  openAnchorMenu,
  busySid,
  onArchiveSession,
  pruning = false,
}: SidebarSessionTreeProps) {
  const [collapsedFolders, setCollapsedFolders] = useState<Record<string, boolean>>({});
  const [expandedAllFolders, setExpandedAllFolders] = useState<Record<string, boolean>>({});
  const [collapsedSubTrees, setCollapsedSubTrees] = useState<Record<string, boolean>>({});

  if (loading) {
    return <div className="ws-pane__empty nx-muted">加载中…</div>;
  }

  const renderSessionRow = (s: LogicalSession, mode: "standalone" | "child") => {
    const isSelected = mainView === "workspace" && selectedSession?.id === s.id;
    const isMainLaneSelected =
      isSelected && (effectiveAgentFilter === "ALL" || effectiveAgentFilter === "MAIN");
    const clusterCollapseKey = `${s.targetId ?? DEFAULT_WORKSPACE_ID}#${s.indexInWorkspace}`;
    const menuKey = `sess-${mode}-${s.id}`;
    const isMenuOpen = ctxMenu?.menuKey === menuKey;
    const pinned = isSessionPinned(s);
    const title = resolveSessionTitle(s);
    const subCount = s.subagents.length;
    const activeSubCount = s.subagents.filter((sa) => sa.active).length;
    const explicitCollapsed =
      collapsedSubTrees[s.id] ??
      s.sids.map((sid) => collapsedSubTrees[sid]).find((v): v is boolean => v !== undefined) ??
      collapsedSubTrees[clusterCollapseKey];
    const subTreeOpen =
      subCount > 0 &&
      (explicitCollapsed !== undefined ? !explicitCollapsed : isSelected || activeSubCount > 0);

    const toggleSubTree = () => {
      const nextCollapsed = subTreeOpen;
      setCollapsedSubTrees((prev) => {
        const next = { ...prev, [s.id]: nextCollapsed, [clusterCollapseKey]: nextCollapsed };
        for (const sid of s.sids) {
          next[sid] = nextCollapsed;
        }
        return next;
      });
    };

    const selectMainSession = () => {
      setMainView("workspace");
      setSelection({ kind: "session", id: s.id });
      setAgentFilter("ALL");
    };

    return (
      <div key={menuKey} className="ws-sess-group">
        <div
          role="button"
          tabIndex={0}
          className={[
            "ws-row",
            mode === "child" ? "ws-row--child" : "",
            subCount > 0 ? "has-sub-pill" : "",
            s.active ? "is-live" : "is-dormant",
            isMainLaneSelected ? "is-selected" : "",
            isSelected && !isMainLaneSelected ? "is-parent-active" : "",
            isMenuOpen ? "is-menu-open" : "",
          ]
            .filter(Boolean)
            .join(" ")}
          onClick={selectMainSession}
          onKeyDown={(e) => {
            if (e.target !== e.currentTarget) return;
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              selectMainSession();
            }
          }}
          onContextMenu={(e) =>
            openContextMenu(e, { x: 0, y: 0, menuKey, kind: "session", session: s })
          }
        >
          {mode === "standalone" && <IconMessage size={17} className="ws-row__icon" />}
          {s.active && (
            <span
              className={`ws-sess-live-dot ${mode === "standalone" ? "is-inline" : ""}`}
              title="活跃会话"
              aria-hidden="true"
            />
          )}
          <span className="ws-row__text" title={title}>
            {title}
          </span>
          {pinned && (
            <span className="ws-sess-pin-mark" title="已置顶" aria-hidden="true">
              <IconPin size={12} />
            </span>
          )}
          <div className="ws-row__actions">
            <button
              type="button"
              className="ws-row__act"
              disabled={pruning || busySid === s.id}
              title="归档到历史归档中心"
              onClick={(e) => {
                e.preventDefault();
                e.stopPropagation();
                void onArchiveSession(s);
              }}
            >
              <IconArchive size={14} />
            </button>
            <button
              type="button"
              className="ws-row__act"
              title="更多操作"
              onClick={(e) =>
                openAnchorMenu(e, { x: 0, y: 0, menuKey, kind: "session", session: s })
              }
            >
              <IconMoreHorizontal size={15} />
            </button>
          </div>
          {subCount > 0 && (
            <button
              type="button"
              aria-expanded={subTreeOpen}
              className={[
                "ws-sub-pill",
                activeSubCount > 0 ? "is-active" : "",
                subTreeOpen ? "is-open" : "",
              ]
                .filter(Boolean)
                .join(" ")}
              title={
                activeSubCount > 0
                  ? `${activeSubCount} 个子代理正在并行运行（共 ${subCount} 个，点击${subTreeOpen ? "收起" : "展开"}）`
                  : `共 ${subCount} 个子代理记录（点击${subTreeOpen ? "收起" : "展开"}）`
              }
              onClick={(e) => {
                e.preventDefault();
                e.stopPropagation();
                toggleSubTree();
              }}
            >
              <IconSubagent size={12} />
              <span>{activeSubCount > 0 ? `${activeSubCount}/${subCount}` : subCount}</span>
              <IconChevronDown size={10} className="ws-sub-pill__chev" />
            </button>
          )}
        </div>

        {subCount > 0 && (
          <Collapse open={subTreeOpen} unmountOnExit={false}>
            <div className={`ws-subagent-tree ${mode === "child" ? "is-nested" : ""}`}>
              {s.subagents.map((sa) => {
                const isSubSelected =
                  isSelected &&
                  (effectiveAgentFilter === sa.sessionId ||
                    sa.sids.includes(effectiveAgentFilter) ||
                    (effectiveAgentFilter !== "ALL" &&
                      effectiveAgentFilter !== "MAIN" &&
                      sa.sids.some((sid) => shortSid(sid) === shortSid(effectiveAgentFilter))));
                const { roleLabel, actionHint, hasRunningJob } = resolveSubagentDisplayInfo(
                  sa,
                  bgJobs,
                  toolCalls
                );
                const elapsed = formatLiveElapsed(computeSubagentElapsed(sa, nowTick), true);

                return (
                  <button
                    key={sa.sessionId}
                    type="button"
                    className={`ws-subagent-row ${isSubSelected ? "is-selected" : ""}`}
                    title={
                      actionHint
                        ? `子代理 #${sa.index} (${sa.shortId}) · ${roleLabel}\n${actionHint}`
                        : `子代理 #${sa.index} (${sa.shortId}) · ${roleLabel}`
                    }
                    onClick={() => {
                      setMainView("workspace");
                      setSelection({ kind: "session", id: s.id });
                      setAgentFilter(sa.sessionId);
                      if (hasRunningJob) {
                        setJobsScope("session");
                        setInspectorTab("jobs");
                      } else if (inspectorTab === "jobs" && !hasRunningJob) {
                        setInspectorTab("tools");
                      }
                    }}
                  >
                    <span
                      className={`ws-subagent-dot hue-${sa.colorIndex} ${sa.active ? "is-active" : ""}`}
                    />
                    <span className="ws-subagent-row__name">{roleLabel}</span>
                    <span className="ws-subagent-row__time">{elapsed}</span>
                  </button>
                );
              })}
            </div>
          </Collapse>
        )}
      </div>
    );
  };

  const renderFolderBlock = (opts: {
    folderId: string;
    name: string;
    pathHint: string;
    project: TargetItem | null;
  }) => {
    const { folderId, name, pathHint, project } = opts;
    const childSessions = sessionsByFolder.get(folderId) ?? [];
    const collapsed = !!collapsedFolders[folderId];
    const menuKey = `folder-${folderId}`;
    const isMenuOpen = ctxMenu?.menuKey === menuKey;
    const isFolderSelected =
      mainView === "workspace" && selection?.kind === "workspace" && selection.id === folderId;
    const isComposeTargetingFolder =
      mainView === "workspace" &&
      selection?.kind === "compose" &&
      selection.targetId === folderId;
    const hasChildSelected =
      mainView === "workspace" &&
      selection?.kind === "session" &&
      childSessions.some((c) => c.id === selection.id);

    const isOpen =
      !collapsed && (childSessions.length > 0 || isFolderSelected || isComposeTargetingFolder);
    const showAll = !!expandedAllFolders[folderId];
    const displayedChildren = showAll
      ? childSessions
      : childSessions.slice(0, MAX_VISIBLE_CHILDREN);
    const hiddenCount = childSessions.length - displayedChildren.length;

    const menuPayload: NonNullable<ContextMenuState> = project
      ? { x: 0, y: 0, menuKey, kind: "project", project }
      : { x: 0, y: 0, menuKey, kind: "default_workspace" };

    const handleFolderActivate = () => {
      if (isFolderSelected || hasChildSelected) {
        setCollapsedFolders((prev) => ({ ...prev, [folderId]: !prev[folderId] }));
        if (!isFolderSelected) {
          setMainView("workspace");
          setSelection({ kind: "workspace", id: folderId });
        }
      } else {
        setMainView("workspace");
        setSelection({ kind: "workspace", id: folderId });
        if (collapsed) {
          setCollapsedFolders((prev) => ({ ...prev, [folderId]: false }));
        }
      }
    };

    return (
      <div key={folderId} className="ws-folder-block">
        <div
          role="button"
          tabIndex={0}
          className={[
            "ws-row",
            "ws-row--folder",
            isFolderSelected || isComposeTargetingFolder ? "is-selected" : "",
            isMenuOpen ? "is-menu-open" : "",
          ]
            .filter(Boolean)
            .join(" ")}
          onClick={handleFolderActivate}
          onKeyDown={(e) => {
            if (e.target !== e.currentTarget) return;
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              handleFolderActivate();
            }
          }}
          onContextMenu={(e) => openContextMenu(e, menuPayload)}
        >
          {isOpen ? (
            <IconFolderOpen size={17} className="ws-row__icon" />
          ) : (
            <IconFolder size={17} className="ws-row__icon" />
          )}
          <span className="ws-row__text" title={pathHint ? `${name} · ${pathHint}` : name}>
            {name}
          </span>
          {project && project.nodeId && project.nodeId !== "local" && (
            <span
              className={`ws-node-pill ${nodeMap.get(project.nodeId)?.online ? "is-online" : ""}`}
              title={`远端设备节点：${nodeMap.get(project.nodeId)?.label || project.nodeId}`}
            >
              {nodeMap.get(project.nodeId)?.label || project.nodeId}
            </span>
          )}
          <div className="ws-row__actions">
            <button
              type="button"
              className="ws-row__act"
              title="更多操作"
              onClick={(e) => openAnchorMenu(e, menuPayload)}
            >
              <IconMoreHorizontal size={15} />
            </button>
            <button
              type="button"
              className="ws-row__act"
              title={`在「${name}」新建会话`}
              onClick={(e) => {
                e.stopPropagation();
                openNewChatView(project ?? DEFAULT_WORKSPACE_ID);
              }}
            >
              <IconCompose size={15} />
            </button>
          </div>
        </div>

        <div className={`ws-folder-collapse ${isOpen ? "is-open" : ""}`}>
          <div className="ws-folder-children">
            {childSessions.length === 0 ? (
              <button
                type="button"
                className="ws-empty-hint"
                onClick={() => openNewChatView(project ?? DEFAULT_WORKSPACE_ID)}
              >
                暂无会话 · 点击新建
              </button>
            ) : (
              <>
                {displayedChildren.map((s) => renderSessionRow(s, "child"))}
                {hiddenCount > 0 && (
                  <button
                    type="button"
                    className="ws-row ws-row--child ws-row--more"
                    onClick={() =>
                      setExpandedAllFolders((prev) => ({ ...prev, [folderId]: true }))
                    }
                  >
                    <span className="ws-row__more-text">展开显示</span>
                  </button>
                )}
                {showAll && childSessions.length > MAX_VISIBLE_CHILDREN && (
                  <button
                    type="button"
                    className="ws-row ws-row--child ws-row--more"
                    onClick={() =>
                      setExpandedAllFolders((prev) => ({ ...prev, [folderId]: false }))
                    }
                  >
                    <span className="ws-row__more-text">收起</span>
                  </button>
                )}
              </>
            )}
          </div>
        </div>
      </div>
    );
  };

  return (
    <div className="ws-tree">
      {pinnedList.length > 0 && (
        <div className="ws-section">
          <div className="ws-section__head">
            <span className="ws-section__label">置顶会话</span>
          </div>
          {pinnedList.map((s) => renderSessionRow(s, "standalone"))}
        </div>
      )}

      <div className="ws-section">
        <div className="ws-section__head">
          <span className="ws-section__label">
            {focusActive ? `活跃项目会话 (${activeLogicalCount})` : "工作区与会话"}
          </span>
          <button
            type="button"
            className="ws-section__add"
            title="新建工作项目"
            onClick={openCreateProject}
          >
            <IconPlus size={14} />
          </button>
        </div>

        {showDefaultFolder &&
          renderFolderBlock({
            folderId: DEFAULT_WORKSPACE_ID,
            name: "默认工作区",
            pathHint: formatPath(defaultRoot),
            project: null,
          })}

        {visibleProjects.map((proj) =>
          renderFolderBlock({
            folderId: proj.id,
            name: projectDisplayName(proj),
            pathHint: formatPath(proj.path),
            project: proj,
          })
        )}

        {!showDefaultFolder && visibleProjects.length === 0 && (
          <div className="ws-pane__empty nx-muted">
            {focusActive ? "当前没有活跃中的 AI 会话" : "未找到匹配的工作区"}
          </div>
        )}
      </div>
    </div>
  );
}
