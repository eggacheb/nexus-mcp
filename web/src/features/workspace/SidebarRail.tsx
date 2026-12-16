import React, { useEffect, useMemo, useRef, useState } from "react";
import type { ThemeMode } from "../../design/theme";
import { archiveSessions, formatLiveElapsed } from "../../lib/api";
import type {
  BackgroundJobItem,
  NodeItem,
  StatusPayload,
  TargetItem,
  ToolCallRecord,
} from "../../lib/api";
import {
  IconActivity,
  IconArchive,
  IconFilter,
  IconHistory,
  IconMonitor,
  IconMoon,
  IconNavDashboard,
  IconNavGear,
  IconNavNewChat,
  IconNexusLogo,
  IconSearch,
  IconSun,
} from "../../components/Icons";
import { Collapse, TextInput, useToast } from "../../components/ui";
import { SidebarSessionTree } from "./SidebarSessionTree";
import {
  DEFAULT_WORKSPACE_ID,
  type AgentLaneFilter,
  type ContextMenuState,
  type InspectorTab,
  type JobsScopeMode,
  type LogicalSession,
  type MainView,
  type Selection,
  type SettingsSubTab,
} from "./workspaceTypes";
import { formatPath, projectDisplayName, shortSid } from "./workspaceUtils";
import { useDesktopConnectionInfo } from "../../lib/tauriDesktop";

function extractRemoteHost(remoteUrl: string): string {
  const raw = remoteUrl.trim();
  if (!raw) return "";
  try {
    const parsed = new URL(raw.includes("://") ? raw : `https://${raw}`);
    return parsed.host || raw;
  } catch {
    return raw;
  }
}

export interface SidebarRailProps {
  loading: boolean;
  status: StatusPayload | null;
  themeMode: ThemeMode;
  resolvedTheme: "light" | "dark";
  onCycleTheme: (e?: React.MouseEvent<HTMLButtonElement>) => void;
  mainView: MainView;
  setMainView: (view: MainView) => void;
  setSettingsTab: (tab: SettingsSubTab) => void;
  inspectorTab: InspectorTab;
  setInspectorTab: (tab: InspectorTab) => void;
  setJobsScope: (scope: JobsScopeMode) => void;
  effectiveAgentFilter: AgentLaneFilter;
  setAgentFilter: (filter: AgentLaneFilter) => void;
  selection: Selection;
  setSelection: (sel: Selection) => void;
  selectedSession: LogicalSession | null;
  targets: TargetItem[];
  targetMap: Map<string, TargetItem>;
  nodeMap: Map<string, NodeItem>;
  defaultRoot: string;
  logicalSessions: LogicalSession[];
  activeLogicalCount: number;
  dormantSessions: LogicalSession[];
  bgJobs: BackgroundJobItem[];
  globalRunningJobs: BackgroundJobItem[];
  longestGlobalRunningMs: number;
  toolCalls: ToolCallRecord[];
  nowTick: number;
  pendingKnocksCount: number;
  focusActive: boolean;
  setFocusActive: React.Dispatch<React.SetStateAction<boolean>>;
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
  onExpandTopRunningJob: () => void;
  onReloadAll: (silent?: boolean) => Promise<void>;
  archivedSessionsCount: number;
  busySid: string | null;
  onOpenHistory: () => void;
  onArchiveSession: (s: LogicalSession) => Promise<void>;
  onAfterSessionLifecycleMutate?: () => void;
  onSelectAgentFilter?: (filter: AgentLaneFilter) => void;
}

export function SidebarRail({
  loading,
  status,
  themeMode,
  resolvedTheme,
  onCycleTheme,
  mainView,
  setMainView,
  setSettingsTab,
  inspectorTab,
  setInspectorTab,
  setJobsScope,
  effectiveAgentFilter,
  setAgentFilter,
  selection,
  setSelection,
  selectedSession,
  targets,
  targetMap,
  nodeMap,
  defaultRoot,
  logicalSessions,
  activeLogicalCount,
  dormantSessions,
  bgJobs,
  globalRunningJobs,
  longestGlobalRunningMs,
  toolCalls,
  nowTick,
  pendingKnocksCount,
  focusActive,
  setFocusActive,
  ctxMenu,
  resolveSessionTitle,
  isSessionPinned,
  openNewChatView,
  openCreateProject,
  openContextMenu,
  openAnchorMenu,
  onExpandTopRunningJob,
  onReloadAll,
  archivedSessionsCount,
  busySid,
  onOpenHistory,
  onArchiveSession,
  onAfterSessionLifecycleMutate,
  onSelectAgentFilter,
}: SidebarRailProps) {
  const toast = useToast();
  const desktopConn = useDesktopConnectionInfo();
  const [showSearch, setShowSearch] = useState(false);
  const [search, setSearch] = useState("");
  const [pruning, setPruning] = useState(false);
  const [themePop, setThemePop] = useState(false);
  const themePopTimerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (themePopTimerRef.current) window.clearTimeout(themePopTimerRef.current);
    };
  }, []);

  const filteredSessions = useMemo(() => {
    const q = search.trim().toLowerCase();
    return logicalSessions.filter((s) => {
      if (focusActive && !s.active) return false;
      if (!q) return true;
      const proj = s.targetId ? targetMap.get(s.targetId) : null;
      const wsName = proj ? projectDisplayName(proj) : "默认工作区";
      return (
        resolveSessionTitle(s).toLowerCase().includes(q) ||
        wsName.toLowerCase().includes(q) ||
        (s.webChatId ?? "").toLowerCase().includes(q) ||
        s.sids.some((sid) => sid.toLowerCase().includes(q))
      );
    });
  }, [logicalSessions, focusActive, search, targetMap, resolveSessionTitle]);

  const { pinnedList, sessionsByFolder } = useMemo(() => {
    const pinned: LogicalSession[] = [];
    const byFolder = new Map<string, LogicalSession[]>();

    for (const s of filteredSessions) {
      if (isSessionPinned(s)) {
        pinned.push(s);
      }
      const folderKey = s.targetId && targetMap.has(s.targetId) ? s.targetId : DEFAULT_WORKSPACE_ID;
      const list = byFolder.get(folderKey) ?? [];
      list.push(s);
      byFolder.set(folderKey, list);
    }

    return { pinnedList: pinned, sessionsByFolder: byFolder };
  }, [filteredSessions, isSessionPinned, targetMap]);

  const showDefaultFolder = useMemo(() => {
    const children = sessionsByFolder.get(DEFAULT_WORKSPACE_ID) ?? [];
    if (focusActive) return children.length > 0;
    const q = search.trim().toLowerCase();
    if (!q) return true;
    return (
      "默认工作区".includes(q) ||
      formatPath(defaultRoot).toLowerCase().includes(q) ||
      children.length > 0
    );
  }, [sessionsByFolder, focusActive, search, defaultRoot]);

  const visibleProjects = useMemo(() => {
    const q = search.trim().toLowerCase();
    return targets.filter((t) => {
      const children = sessionsByFolder.get(t.id) ?? [];
      if (focusActive) return children.length > 0;
      if (!q) return true;
      return (
        projectDisplayName(t).toLowerCase().includes(q) ||
        t.id.toLowerCase().includes(q) ||
        formatPath(t.path).toLowerCase().includes(q) ||
        children.length > 0
      );
    });
  }, [targets, sessionsByFolder, focusActive, search]);

  const handlePruneDormant = async () => {
    if (dormantSessions.length === 0) return;
    const count = dormantSessions.length;
    const archivedLogicalIds = new Set(dormantSessions.map((s) => s.id));
    const sessionIds = Array.from(new Set(dormantSessions.flatMap((s) => s.allSids)));
    const archivedSidSet = new Set(sessionIds);
    const archivedShortSet = new Set(sessionIds.map(shortSid));

    const hitCurrentSession =
      (selectedSession &&
      (archivedLogicalIds.has(selectedSession.id) ||
        selectedSession.allSids.some((sid) => archivedSidSet.has(sid)))
        ? selectedSession
        : null) ??
      (selection?.kind === "session"
        ? dormantSessions.find(
            (s) =>
              s.id === selection.id ||
              s.allSids.includes(selection.id) ||
              archivedShortSet.has(shortSid(selection.id))
          ) ?? null
        : null);

    setPruning(true);
    try {
      await archiveSessions(sessionIds, true);
      toast(`已归档 ${count} 个休眠会话`, "success");
      if (hitCurrentSession) {
        const resolveFolderKey = (s: LogicalSession) =>
          s.targetId && targetMap.has(s.targetId) ? s.targetId : DEFAULT_WORKSPACE_ID;
        const folderKey = resolveFolderKey(hitCurrentSession);
        const remaining = logicalSessions.filter(
          (s) =>
            !archivedLogicalIds.has(s.id) &&
            !s.allSids.some((sid) => archivedSidSet.has(sid))
        );
        const nextSession =
          remaining.find((s) => s.active && resolveFolderKey(s) === folderKey) ??
          (!focusActive
            ? remaining.find((s) => resolveFolderKey(s) === folderKey)
            : undefined);
        setAgentFilter("ALL");
        onSelectAgentFilter?.("ALL");
        setSelection(
          nextSession
            ? { kind: "session", id: nextSession.id }
            : { kind: "workspace", id: folderKey }
        );
      }
      onAfterSessionLifecycleMutate?.();
      await onReloadAll(true);
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setPruning(false);
    }
  };

  const isGlobalComposeSelected =
    mainView === "workspace" && selection?.kind === "compose" && selection.targetId === null;
  const isFolderComposeActive =
    mainView === "workspace" && selection?.kind === "compose" && selection.targetId !== null;
  const execOk = status?.executor?.ok !== false && status?.executor?.state !== "offline";
  const svcRunning = status?.service?.state === "running";
  const healthy = execOk && svcRunning;
  const isRemoteMode = desktopConn?.mode === "remote";
  const remoteHost = isRemoteMode ? extractRemoteHost(desktopConn.remoteUrl) : "";
  const remoteOnline = isRemoteMode && Boolean(status) && svcRunning;
  const themeLabel =
    themeMode === "light" ? "浅色外观" : themeMode === "dark" ? "深色外观" : "跟随系统外观";
  const themeShortLabel =
    themeMode === "light" ? "浅色" : themeMode === "dark" ? "深色" : "自动";

  return (
    <aside
      className="vgo-rail uni-rail"
      aria-label="项目会话与主导航"
      onContextMenu={(e) => openContextMenu(e, { x: 0, y: 0, kind: "blank" })}
    >
      <div className="uni-rail__card">
        <div className="uni-rail__head">
          <button
            type="button"
            className="uni-brand"
            onClick={() => {
              setAgentFilter("ALL");
              onSelectAgentFilter?.("ALL");
              setMainView("workspace");
              if (logicalSessions.length > 0) {
                setSelection({ kind: "session", id: logicalSessions[0].id });
              } else {
                setSelection({ kind: "workspace", id: DEFAULT_WORKSPACE_ID });
              }
            }}
          >
            <span className="uni-brand__mark">
              <IconNexusLogo size={18} theme={resolvedTheme} />
            </span>
            <strong className="uni-brand__title">Nexus MCP</strong>
          </button>

          <div className="ws-pane__tools">
            <button
              type="button"
              className={`ws-tool-btn ${focusActive ? "is-active" : ""}`}
              title={focusActive ? "当前仅看活跃 AI（点击显示全部）" : "聚焦当前活跃 AI"}
              aria-pressed={focusActive}
              onClick={() => setFocusActive((v) => !v)}
            >
              <IconFilter size={15} />
              {focusActive && <span className="ws-tool-btn__dot" />}
            </button>
            <button
              type="button"
              className={`ws-tool-btn ${showSearch ? "is-active" : ""}`}
              title="搜索项目或会话"
              onClick={() => {
                setShowSearch((v) => {
                  if (v) setSearch("");
                  return !v;
                });
              }}
            >
              <IconSearch size={15} />
            </button>
          </div>
        </div>

        <nav className="uni-rail__quick" aria-label="快捷入口">
          <button
            type="button"
            className={`ws-row ws-row--nav ${
              isGlobalComposeSelected
                ? "is-selected"
                : isFolderComposeActive
                  ? "is-parent-active"
                  : ""
            }`.trim()}
            onClick={() => openNewChatView(null)}
          >
            <IconNavNewChat size={17} className="ws-row__icon" />
            <span className="ws-row__text">新聊天</span>
          </button>

          <button
            type="button"
            className={`ws-row ws-row--nav ${mainView === "jobs" ? "is-selected" : ""}`}
            onClick={() => {
              onExpandTopRunningJob();
              setMainView("jobs");
            }}
          >
            <IconActivity size={17} className="ws-row__icon" />
            <span className="ws-row__text">后台进程</span>
            {globalRunningJobs.length > 0 ? (
              <span className="ws-rail-job-pill is-running">
                <span className="ws-rail-job-pill__dot" />
                <span>
                  {globalRunningJobs.length} · {formatLiveElapsed(longestGlobalRunningMs, true)}
                </span>
              </span>
            ) : bgJobs.length > 0 ? (
              <span className="ws-rail-job-pill">{bgJobs.length}</span>
            ) : null}
          </button>

          <button
            type="button"
            className={`ws-row ws-row--nav ${mainView === "history" ? "is-selected" : ""}`}
            onClick={onOpenHistory}
          >
            <IconHistory size={17} className="ws-row__icon" />
            <span className="ws-row__text">历史归档</span>
            {archivedSessionsCount > 0 && (
              <span className="ws-rail-job-pill">{archivedSessionsCount}</span>
            )}
          </button>

          <button
            type="button"
            className={`ws-row ws-row--nav ${mainView === "dashboard" ? "is-selected" : ""}`}
            onClick={() => setMainView("dashboard")}
          >
            <IconNavDashboard size={17} className="ws-row__icon" />
            <span className="ws-row__text">仪表盘</span>
          </button>

          <button
            type="button"
            className={`ws-row ws-row--nav ${mainView === "settings" ? "is-selected" : ""}`}
            onClick={() => {
              if (pendingKnocksCount > 0) setSettingsTab("nodes");
              setMainView("settings");
            }}
          >
            <IconNavGear size={17} className="ws-row__icon" />
            <span className="ws-row__text">系统设置</span>
            {pendingKnocksCount > 0 && (
              <span
                className="ws-knock-dot"
                title={`${pendingKnocksCount} 台局域网设备请求接入`}
              />
            )}
          </button>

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
        </nav>

        <div className="ws-pane__body">
          <SidebarSessionTree
            loading={loading} mainView={mainView} setMainView={setMainView}
            inspectorTab={inspectorTab} setInspectorTab={setInspectorTab}
            setJobsScope={setJobsScope} effectiveAgentFilter={effectiveAgentFilter}
            setAgentFilter={setAgentFilter} selection={selection} setSelection={setSelection}
            selectedSession={selectedSession} pinnedList={pinnedList}
            sessionsByFolder={sessionsByFolder} showDefaultFolder={showDefaultFolder}
            visibleProjects={visibleProjects} nodeMap={nodeMap} defaultRoot={defaultRoot}
            activeLogicalCount={activeLogicalCount} focusActive={focusActive}
            bgJobs={bgJobs} toolCalls={toolCalls} nowTick={nowTick} ctxMenu={ctxMenu}
            resolveSessionTitle={resolveSessionTitle} isSessionPinned={isSessionPinned}
            openNewChatView={openNewChatView} openCreateProject={openCreateProject}
            openContextMenu={openContextMenu} openAnchorMenu={openAnchorMenu}
            busySid={busySid} onArchiveSession={onArchiveSession} pruning={pruning}
          />
        </div>

        <div className="uni-rail__foot">
          <button
            type="button"
            className="uni-rail__status-btn"
            title={isRemoteMode ? "点击前往系统设置调整远程连接" : "点击查看服务仪表盘"}
            onClick={() => {
              if (isRemoteMode) {
                setSettingsTab("advanced");
                setMainView("settings");
              } else {
                setMainView("dashboard");
              }
            }}
          >
            <span
              className={`uni-status-dot ${(isRemoteMode ? remoteOnline : healthy) ? "is-ok" : "is-err"}`}
            />
            <span className="uni-rail__status-text">
              {isRemoteMode ? (
                <>
                  <strong>
                    {remoteOnline
                      ? `远程在线 · ${remoteHost || "远程主机"}`
                      : "远程未连接"}
                  </strong>
                  <small>
                    {remoteOnline
                      ? `v${status?.version ?? "0.7.0"}`
                      : remoteHost || "点击配置远程服务端"}
                  </small>
                </>
              ) : (
                <>
                  <strong>{svcRunning ? "服务在线" : "服务已停"}</strong>
                  <small>
                    :{status?.service?.port ?? 8787} · v{status?.version ?? "0.7.0"}
                  </small>
                </>
              )}
            </span>
          </button>

          <div className="uni-rail__foot-acts">
            {dormantSessions.length > 0 && (
              <button
                type="button"
                className="ws-tool-btn"
                disabled={pruning}
                title={`归档 ${dormantSessions.length} 个未置顶休眠会话`}
                onClick={() => void handlePruneDormant()}
              >
                <IconArchive size={14} />
              </button>
            )}
            <button
              type="button"
              className={`uni-dock__theme-btn ${themePop ? "is-pop" : ""}`.trim()}
              title={`${themeLabel}（点击切换）`}
              onClick={(e) => {
                setThemePop(true);
                if (themePopTimerRef.current) window.clearTimeout(themePopTimerRef.current);
                themePopTimerRef.current = window.setTimeout(() => setThemePop(false), 240);
                onCycleTheme(e);
              }}
            >
              {themeMode === "light" ? (
                <IconSun size={14} />
              ) : themeMode === "dark" ? (
                <IconMoon size={14} />
              ) : (
                <IconMonitor size={14} />
              )}
              <span>{themeShortLabel}</span>
            </button>
          </div>
        </div>
      </div>
    </aside>
  );
}
