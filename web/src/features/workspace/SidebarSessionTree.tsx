import React, { useState } from "react";
import { formatLiveElapsed } from "../../lib/api";
import type { BackgroundJobItem, NodeItem, TargetItem, ToolCallRecord } from "../../lib/api";
import {
  IconArchive, IconCompose, IconFilter, IconFolder, IconFolderOpen,
  IconHistory, IconMessage, IconMoreHorizontal, IconPin, IconPlus, IconSearch, IconSubagent,
} from "../../components/Icons";
import { Collapse, TextInput } from "../../components/ui";
import { buildSubagentDisplayInfoMap } from "./sessionClustering";
import {
  DEFAULT_WORKSPACE_ID, MAX_VISIBLE_CHILDREN, type AgentLaneFilter, type ContextMenuState,
  type InspectorTab, type JobsScopeMode, type LogicalSession, type MainView, type Selection,
} from "./workspaceTypes";
import {
  computeSubagentElapsed,
  formatPath,
  isSubagentLiveRunning,
  projectDisplayName,
  shortSid,
  subagentHasRunningJob,
} from "./workspaceUtils";

function TreeChevron({ size = 11, className }: { size?: number; className?: string }) {
  return (
    <svg width={size} height={size} viewBox="0 0 16 16" fill="none" className={className} aria-hidden="true">
      <path
        d="M6 3.75L10.25 8L6 12.25"
        stroke="currentColor"
        strokeWidth="1.4"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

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
  onToggleFocusActive: () => void;
  showSearch: boolean;
  onToggleSearch: () => void;
  search: string;
  setSearch: (val: string) => void;
  bgJobs: BackgroundJobItem[];
  toolCalls: ToolCallRecord[];
  nowTick: number;
  ctxMenu: ContextMenuState;
  resolveSessionTitle: (s: LogicalSession) => string;
  isSessionPinned: (s: LogicalSession) => boolean;
  openNewChatView: (proj: TargetItem | typeof DEFAULT_WORKSPACE_ID | null) => void;
  openCreateProject: () => void;
  openContextMenu: (e: React.MouseEvent, menu: NonNullable<ContextMenuState>) => void;
  openAnchorMenu: (e: React.MouseEvent<HTMLButtonElement>, menu: NonNullable<ContextMenuState>) => void;
  remoteAdminMode?: boolean;
  busySid: string | null;
  onArchiveSession: (s: LogicalSession) => Promise<void>;
  archivedSessionsCount?: number;
  onOpenHistory?: () => void;
  pruning?: boolean;
}

export function SidebarSessionTree({
  loading, mainView, setMainView, inspectorTab, setInspectorTab, setJobsScope,
  effectiveAgentFilter, setAgentFilter, selection, setSelection, selectedSession,
  pinnedList, sessionsByFolder, showDefaultFolder, visibleProjects, nodeMap,
  defaultRoot, activeLogicalCount, focusActive, onToggleFocusActive,
  showSearch, onToggleSearch, search, setSearch, bgJobs, toolCalls, nowTick, ctxMenu,
  resolveSessionTitle, isSessionPinned, openNewChatView, openCreateProject,
  openContextMenu, openAnchorMenu, remoteAdminMode = false, busySid, onArchiveSession,
  archivedSessionsCount = 0, onOpenHistory, pruning = false,
}: SidebarSessionTreeProps) {
  const [collapsedFolders, setCollapsedFolders] = useState<Record<string, boolean>>({});
  const [expandedAllFolders, setExpandedAllFolders] = useState<Record<string, boolean>>({});
  const [collapsedSubTrees, setCollapsedSubTrees] = useState<Record<string, boolean>>({});
  const [expandedAllSubTrees, setExpandedAllSubTrees] = useState<Record<string, boolean>>({});
  const [expandedAllPinned, setExpandedAllPinned] = useState(false);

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
    const activeSubCount = s.subagents.filter((sa) =>
      isSubagentLiveRunning(sa, nowTick, subagentHasRunningJob(sa, bgJobs))
    ).length;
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
      <div
        key={menuKey}
        className={[
          "ws-sess-group",
          isSelected ? "has-selection" : "",
          subTreeOpen ? "is-subtree-open" : "",
        ]
          .filter(Boolean)
          .join(" ")}
      >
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
          <span
            className={`ws-sess-lead ${mode === "standalone" ? "is-standalone" : ""}`}
            title={s.active ? "活跃会话" : undefined}
          >
            <IconMessage size={mode === "child" ? 15 : 16} className="ws-row__icon" />
            {s.active && <span className="ws-sess-live-pip" aria-hidden="true" />}
          </span>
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
              <IconSubagent size={11} />
              <span>{activeSubCount > 0 ? `${activeSubCount}/${subCount}` : subCount}</span>
              <TreeChevron size={10} className="ws-sub-pill__chev" />
            </button>
          )}
        </div>

        {subCount > 0 && (
          <Collapse open={subTreeOpen}>
            <div className={`ws-subagent-tree ${mode === "child" ? "is-nested" : ""}`}>
              {(() => {
                const subInfoMap = buildSubagentDisplayInfoMap(s.subagents, bgJobs, toolCalls);
                const orderedSubagents = s.subagents
                  .map((sa) => {
                    const info = subInfoMap.get(sa.sessionId);
                    const hasRunningJob = info?.hasRunningJob ?? subagentHasRunningJob(sa, bgJobs);
                    const isLive = isSubagentLiveRunning(sa, nowTick, hasRunningJob);
                    return {
                      sa,
                      roleLabel: info?.roleLabel ?? sa.agentRole?.trim() ?? `子代理 #${sa.index}`,
                      actionHint: info?.actionHint ?? "",
                      hasRunningJob,
                      isLive,
                    };
                  })
                  .sort((a, b) => {
                    if (a.isLive !== b.isLive) return a.isLive ? -1 : 1;
                    if (a.sa.active !== b.sa.active) return a.sa.active ? -1 : 1;
                    if (b.sa.lastSeen !== a.sa.lastSeen) return b.sa.lastSeen - a.sa.lastSeen;
                    if (b.sa.startedAt !== a.sa.startedAt) return b.sa.startedAt - a.sa.startedAt;
                    return b.sa.index - a.sa.index;
                  });

                const showAllSubs = Boolean(expandedAllSubTrees[s.id]);
                const displayedSubagents = showAllSubs
                  ? orderedSubagents
                  : orderedSubagents.slice(0, MAX_VISIBLE_CHILDREN);
                const hiddenSubCount = orderedSubagents.length - displayedSubagents.length;

                return (
                  <>
                    {displayedSubagents.map(({ sa, roleLabel, actionHint, hasRunningJob, isLive }) => {
                      const isSubSelected =
                        isSelected &&
                        (effectiveAgentFilter === sa.sessionId ||
                          sa.sids.includes(effectiveAgentFilter) ||
                          (effectiveAgentFilter !== "ALL" &&
                            effectiveAgentFilter !== "MAIN" &&
                            sa.sids.some((sid) => shortSid(sid) === shortSid(effectiveAgentFilter))));
                      const elapsed = formatLiveElapsed(computeSubagentElapsed(sa, nowTick, isLive), true);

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
                            className={`ws-subagent-dot hue-${sa.colorIndex} ${isLive ? "is-active" : ""}`}
                          />
                          <span className="ws-subagent-row__name">{roleLabel}</span>
                          <span className="ws-subagent-row__time">{elapsed}</span>
                        </button>
                      );
                    })}
                    {hiddenSubCount > 0 && (
                      <button
                        type="button"
                        className="ws-subagent-row ws-subagent-row--more"
                        onClick={() =>
                          setExpandedAllSubTrees((prev) => ({ ...prev, [s.id]: true }))
                        }
                      >
                        <span className="ws-row__more-text">展开显示 ({hiddenSubCount})</span>
                      </button>
                    )}
                    {showAllSubs && orderedSubagents.length > MAX_VISIBLE_CHILDREN && (
                      <button
                        type="button"
                        className="ws-subagent-row ws-subagent-row--more"
                        onClick={() =>
                          setExpandedAllSubTrees((prev) => ({ ...prev, [s.id]: false }))
                        }
                      >
                        <span className="ws-row__more-text">收起</span>
                      </button>
                    )}
                  </>
                );
              })()}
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
    const totalCount = childSessions.length;
    const activeInFolder = childSessions.filter((c) => c.active).length;
    const explicitCollapsed = collapsedFolders[folderId];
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

    const defaultOpen = totalCount > 0 || isFolderSelected || isComposeTargetingFolder;
    const isOpen = explicitCollapsed !== undefined ? !explicitCollapsed : defaultOpen;
    const showCollapsedCount = !isOpen && totalCount > 0;
    const showAll = !!expandedAllFolders[folderId];
    const displayedChildren = showAll
      ? childSessions
      : childSessions.slice(0, MAX_VISIBLE_CHILDREN);
    const hiddenCount = totalCount - displayedChildren.length;

    const menuPayload: NonNullable<ContextMenuState> = project
      ? { x: 0, y: 0, menuKey, kind: "project", project }
      : { x: 0, y: 0, menuKey, kind: "default_workspace" };

    const toggleFolderOpen = (e: React.MouseEvent) => {
      e.preventDefault();
      e.stopPropagation();
      setCollapsedFolders((prev) => ({ ...prev, [folderId]: isOpen }));
    };

    const handleFolderActivate = () => {
      if (isFolderSelected || hasChildSelected) {
        setCollapsedFolders((prev) => ({ ...prev, [folderId]: isOpen }));
        if (!isFolderSelected) {
          setMainView("workspace");
          setSelection({ kind: "workspace", id: folderId });
        }
      } else {
        setMainView("workspace");
        setSelection({ kind: "workspace", id: folderId });
        if (!isOpen) {
          setCollapsedFolders((prev) => ({ ...prev, [folderId]: false }));
        }
      }
    };

    return (
      <div key={folderId} className={`ws-folder-block ${isOpen ? "is-open" : "is-collapsed"}`}>
        <div
          role="button"
          tabIndex={0}
          className={[
            "ws-row",
            "ws-row--folder",
            isFolderSelected || isComposeTargetingFolder ? "is-selected" : "",
            hasChildSelected && !isFolderSelected ? "is-parent-active" : "",
            showCollapsedCount ? "has-folder-count" : "",
            showCollapsedCount && activeInFolder > 0 ? "has-live-count" : "",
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
          <button
            type="button"
            aria-expanded={isOpen}
            aria-label={isOpen ? `收起「${name}」` : `展开「${name}」`}
            title={isOpen ? `收起「${name}」` : `展开「${name}」`}
            className={`ws-folder-toggle ${isOpen ? "is-open" : ""}`}
            onClick={toggleFolderOpen}
          >
            <TreeChevron size={11} className="ws-folder-toggle__chev" />
          </button>
          {isOpen ? (
            <IconFolderOpen size={16} className="ws-row__icon" />
          ) : (
            <IconFolder size={16} className="ws-row__icon" />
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
          {showCollapsedCount && (
            <button
              type="button"
              className={`ws-folder-count ${activeInFolder > 0 ? "has-live" : ""}`}
              title={
                activeInFolder > 0
                  ? `已收起 ${totalCount} 个会话（${activeInFolder} 个活跃），点击展开`
                  : `已收起 ${totalCount} 个会话，点击展开`
              }
              onClick={toggleFolderOpen}
            >
              {activeInFolder > 0 && <span className="ws-folder-count__dot" aria-hidden="true" />}
              <span>{totalCount}</span>
            </button>
          )}
        </div>

        <div className={`ws-folder-collapse ${isOpen ? "is-open" : ""}`}>
          <div className="ws-folder-children">
            {totalCount === 0 ? (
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
                    <span className="ws-row__more-text">展开显示 ({hiddenCount})</span>
                  </button>
                )}
                {showAll && totalCount > MAX_VISIBLE_CHILDREN && (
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
          {(expandedAllPinned ? pinnedList : pinnedList.slice(0, MAX_VISIBLE_CHILDREN)).map((s) =>
            renderSessionRow(s, "standalone")
          )}
          {!expandedAllPinned && pinnedList.length > MAX_VISIBLE_CHILDREN && (
            <button
              type="button"
              className="ws-row ws-row--more"
              onClick={() => setExpandedAllPinned(true)}
            >
              <span className="ws-row__more-text">
                展开显示 ({pinnedList.length - MAX_VISIBLE_CHILDREN})
              </span>
            </button>
          )}
          {expandedAllPinned && pinnedList.length > MAX_VISIBLE_CHILDREN && (
            <button
              type="button"
              className="ws-row ws-row--more"
              onClick={() => setExpandedAllPinned(false)}
            >
              <span className="ws-row__more-text">收起</span>
            </button>
          )}
        </div>
      )}

      <div className="ws-section">
        <div className="ws-section__sticky">
          <div className="ws-section__head">
            <span className="ws-section__label">
              {focusActive ? `活跃会话 (${activeLogicalCount})` : "工作区"}
            </span>
            <div className="ws-section__tools">
              <button
                type="button"
                className={`ws-section__add ${focusActive ? "is-active is-live-filter" : ""}`.trim()}
                title={focusActive ? "当前仅看活跃 AI（点击显示全部）" : "聚焦当前活跃 AI"}
                aria-pressed={focusActive}
                onClick={onToggleFocusActive}
              >
                <IconFilter size={13} />
              </button>
              <button
                type="button"
                className={`ws-section__add ${showSearch ? "is-active" : ""}`}
                title="搜索项目或会话"
                onClick={onToggleSearch}
              >
                <IconSearch size={13} />
              </button>
              {onOpenHistory && (
                <button
                  type="button"
                  className={`ws-section__add ${mainView === "history" ? "is-active" : ""}`}
                  title={archivedSessionsCount > 0 ? `历史归档 (${archivedSessionsCount})` : "历史归档"}
                  aria-label="历史归档"
                  onClick={onOpenHistory}
                >
                  <IconHistory size={13} />
                </button>
              )}
              {!remoteAdminMode && (
                <button
                  type="button"
                  className="ws-section__add"
                  title="新建工作项目"
                  onClick={openCreateProject}
                >
                  <IconPlus size={14} />
                </button>
              )}
            </div>
          </div>

          <Collapse open={showSearch}>
            <div className="uni-rail__search">
              <TextInput
                autoFocus
                size="sm"
                value={search}
                onChange={(val) => setSearch(val)}
                placeholder="搜索项目或会话…"
                prefix={<IconSearch size={14} />}
              />
            </div>
          </Collapse>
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
