import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { TargetItem } from "../../lib/api";
import {
  DEFAULT_WORKSPACE_ID,
  SETTINGS_TABS,
  type AgentLaneFilter,
  type HistorySubTab,
  type InspectorTab,
  type LogicalSession,
  type MainView,
  type Selection,
  type SettingsSubTab,
} from "./workspaceTypes";
import { projectDisplayName, shortSid } from "./workspaceUtils";

export interface ParsedRouteState {
  mainView: MainView;
  stage: MainView;
  historyTab: HistorySubTab;
  historyReplaySid: string | null;
  historyLane: AgentLaneFilter;
  settingsTab: SettingsSubTab;
  inspectorTab: InspectorTab;
  selection: Selection;
}

function safeDecodeSegment(seg: string): string {
  try {
    return decodeURIComponent(seg);
  } catch {
    return seg;
  }
}

export function parseRouteFromPathname(pathname: string, search = ""): ParsedRouteState {
  const segs = pathname
    .split("/")
    .map((s) => s.trim())
    .filter(Boolean);

  const baseState = (
    mainView: MainView,
    extra: Partial<ParsedRouteState> = {}
  ): ParsedRouteState => ({
    mainView,
    stage: mainView,
    historyTab: "sessions",
    historyReplaySid: null,
    historyLane: "ALL",
    settingsTab: "nodes",
    inspectorTab: "tools",
    selection: null,
    ...extra,
  });

  if (segs[0] === "jobs") return baseState("jobs");
  if (segs[0] === "dashboard") return baseState("dashboard");

  if (segs[0] === "history") {
    const sub = segs[1];
    if ((sub === "sessions" || sub === "session") && segs[2]) {
      const replaySid = safeDecodeSegment(segs[2]);
      const tabSeg = segs[3];
      const inspectorTab: InspectorTab =
        tabSeg === "jobs" || tabSeg === "logs" || tabSeg === "tools" ? tabSeg : "tools";
      const qs = new URLSearchParams(search.startsWith("?") ? search.slice(1) : search);
      const rawLane = qs.get("lane")?.trim();
      const historyLane: AgentLaneFilter = rawLane && rawLane.length > 0 ? rawLane : "ALL";
      return baseState("history", {
        historyTab: "sessions",
        historyReplaySid: replaySid,
        historyLane,
        inspectorTab,
      });
    }
    const historyTab: HistorySubTab =
      sub === "agents" || sub === "tools" || sub === "jobs" ? sub : "sessions";
    return baseState("history", { historyTab });
  }

  if (segs[0] === "settings") {
    const sub = segs[1];
    const settingsTab: SettingsSubTab =
      sub === "access" ||
      sub === "tenants" ||
      sub === "advanced" ||
      sub === "nodes" ||
      sub === "userscript"
        ? sub
        : "nodes";
    return baseState("settings", { settingsTab });
  }

  if (segs[0] === "new") {
    const tid = segs[1] ? safeDecodeSegment(segs[1]) : null;
    return baseState("workspace", {
      selection: {
        kind: "compose",
        targetId: !tid ? null : tid === "default" ? DEFAULT_WORKSPACE_ID : tid,
      },
    });
  }

  if (segs[0] === "workspaces" || segs[0] === "workspace") {
    const rawId = segs[1] ? safeDecodeSegment(segs[1]) : "default";
    return baseState("workspace", {
      selection: {
        kind: "workspace",
        id: rawId === "default" || rawId === DEFAULT_WORKSPACE_ID ? DEFAULT_WORKSPACE_ID : rawId,
      },
    });
  }

  if ((segs[0] === "sessions" || segs[0] === "session") && segs[1]) {
    const sid = safeDecodeSegment(segs[1]);
    const tabSeg = segs[2];
    const inspectorTab: InspectorTab =
      tabSeg === "jobs" || tabSeg === "logs" || tabSeg === "tools" ? tabSeg : "tools";
    return baseState("workspace", {
      inspectorTab,
      selection: { kind: "session", id: sid },
    });
  }

  return baseState("workspace");
}

export function buildPathnameFromState(opts: {
  mainView: MainView;
  historyTab?: HistorySubTab;
  historyReplaySid?: string | null;
  historyLane?: AgentLaneFilter;
  settingsTab: SettingsSubTab;
  inspectorTab: InspectorTab;
  selection: Selection;
  resolvedSessionId?: string | null;
}): string | null {
  const {
    mainView,
    historyTab = "sessions",
    historyReplaySid = null,
    historyLane = "ALL",
    settingsTab,
    inspectorTab,
    selection,
    resolvedSessionId,
  } = opts;

  if (mainView === "jobs") return "/jobs";
  if (mainView === "dashboard") return "/dashboard";
  if (mainView === "settings") return `/settings/${settingsTab}`;

  if (mainView === "history") {
    if (historyReplaySid) {
      const base = `/history/sessions/${encodeURIComponent(historyReplaySid)}`;
      const sub =
        inspectorTab === "jobs" ? "/jobs" : inspectorTab === "logs" ? "/logs" : "";
      const laneQs =
        historyLane && historyLane !== "ALL"
          ? `?lane=${encodeURIComponent(historyLane)}`
          : "";
      return `${base}${sub}${laneQs}`;
    }
    if (historyTab === "agents") return "/history/agents";
    if (historyTab === "tools") return "/history/tools";
    if (historyTab === "jobs") return "/history/jobs";
    return "/history";
  }

  if (!selection) return null;
  if (selection.kind === "compose") {
    if (!selection.targetId) return "/new";
    return selection.targetId === DEFAULT_WORKSPACE_ID
      ? "/new/default"
      : `/new/${encodeURIComponent(selection.targetId)}`;
  }
  if (selection.kind === "workspace") {
    return selection.id === DEFAULT_WORKSPACE_ID
      ? "/workspaces/default"
      : `/workspaces/${encodeURIComponent(selection.id)}`;
  }
  if (selection.kind === "session") {
    const slug = shortSid(resolvedSessionId || selection.id);
    const base = `/sessions/${encodeURIComponent(slug)}`;
    if (inspectorTab === "jobs") return `${base}/jobs`;
    if (inspectorTab === "logs") return `${base}/logs`;
    return base;
  }
  return null;
}

export function usePathnameRouter() {
  const initialRoute = useMemo(
    () =>
      parseRouteFromPathname(
        typeof window !== "undefined" ? window.location.pathname : "/",
        typeof window !== "undefined" ? window.location.search : ""
      ),
    []
  );

  const [mainView, setMainView] = useState<MainView>(initialRoute.mainView);
  const [historyTab, setHistoryTab] = useState<HistorySubTab>(initialRoute.historyTab);
  const [historyReplaySid, setHistoryReplaySid] = useState<string | null>(
    initialRoute.historyReplaySid
  );
  const [historyLane, setHistoryLane] = useState<AgentLaneFilter>(initialRoute.historyLane);
  const [settingsTab, setSettingsTab] = useState<SettingsSubTab>(initialRoute.settingsTab);
  const [inspectorTab, setInspectorTab] = useState<InspectorTab>(initialRoute.inspectorTab);
  const [selection, setSelection] = useState<Selection>(initialRoute.selection);
  const historyReturnTabRef = useRef<HistorySubTab>(initialRoute.historyTab);
  const skipNextHistoryPushRef = useRef(false);

  const openHistoryTab = useCallback((tab: HistorySubTab = "sessions") => {
    historyReturnTabRef.current = tab;
    setMainView("history");
    setHistoryTab(tab);
    setHistoryReplaySid(null);
    setHistoryLane("ALL");
  }, []);

  const openHistoryReplay = useCallback(
    (
      sid: string,
      opts?: { lane?: AgentLaneFilter; tab?: InspectorTab; fromTab?: HistorySubTab }
    ) => {
      if (opts?.fromTab) historyReturnTabRef.current = opts.fromTab;
      setMainView("history");
      setHistoryReplaySid(sid);
      setHistoryLane(opts?.lane ?? "ALL");
      setInspectorTab(opts?.tab ?? "tools");
    },
    []
  );

  const backFromHistoryReplay = useCallback(() => {
    setMainView("history");
    setHistoryReplaySid(null);
    setHistoryLane("ALL");
    setHistoryTab(historyReturnTabRef.current || "sessions");
  }, []);

  useEffect(() => {
    const onPopState = () => {
      const parsed = parseRouteFromPathname(window.location.pathname, window.location.search);
      skipNextHistoryPushRef.current = true;
      setMainView(parsed.mainView);
      setHistoryTab(parsed.historyTab);
      setHistoryReplaySid(parsed.historyReplaySid);
      setHistoryLane(parsed.historyLane);
      setSettingsTab(parsed.settingsTab);
      setInspectorTab(parsed.inspectorTab);
      if (parsed.mainView === "workspace" || parsed.selection !== null) {
        setSelection(parsed.selection);
      }
    };
    window.addEventListener("popstate", onPopState);
    return () => window.removeEventListener("popstate", onPopState);
  }, []);

  return {
    initialRoute,
    mainView,
    setMainView,
    historyTab,
    setHistoryTab,
    historyReplaySid,
    setHistoryReplaySid,
    historyLane,
    setHistoryLane,
    openHistoryTab,
    openHistoryReplay,
    backFromHistoryReplay,
    settingsTab,
    setSettingsTab,
    inspectorTab,
    setInspectorTab,
    selection,
    setSelection,
    skipNextHistoryPushRef,
  };
}

const HISTORY_TAB_LABELS: Record<HistorySubTab, string> = {
  sessions: "历史会话",
  agents: "历史总代理",
  tools: "历史工具调用",
  jobs: "任务与自动治理",
};

export function usePathnameDocumentSync(opts: {
  mainView: MainView;
  historyTab: HistorySubTab;
  historyReplaySid: string | null;
  historyLane: AgentLaneFilter;
  settingsTab: SettingsSubTab;
  inspectorTab: InspectorTab;
  selection: Selection;
  selectedSession: LogicalSession | null;
  selectedWorkspaceProject: TargetItem | null;
  resolveSessionTitle: (s: LogicalSession) => string;
  runningJobCount: number;
  skipNextHistoryPushRef: React.MutableRefObject<boolean>;
}) {
  const {
    mainView,
    historyTab,
    historyReplaySid,
    historyLane,
    settingsTab,
    inspectorTab,
    selection,
    selectedSession,
    selectedWorkspaceProject,
    resolveSessionTitle,
    runningJobCount,
    skipNextHistoryPushRef,
  } = opts;

  const lastSyncedUrlRef = useRef<string | null>(null);
  const pendingAutoRedirectRef = useRef(false);

  useEffect(() => {
    const isUnresolvedWorkspaceSelection =
      mainView === "workspace" &&
      (!selection ||
        (selection.kind === "session" && !selectedSession) ||
        (selection.kind === "workspace" &&
          selection.id !== DEFAULT_WORKSPACE_ID &&
          !selectedWorkspaceProject) ||
        (selection.kind === "compose" &&
          selection.targetId !== null &&
          selection.targetId !== DEFAULT_WORKSPACE_ID &&
          !selectedWorkspaceProject));

    if (isUnresolvedWorkspaceSelection) {
      pendingAutoRedirectRef.current = true;
      return;
    }

    const nextUrl = buildPathnameFromState({
      mainView,
      historyTab,
      historyReplaySid,
      historyLane,
      settingsTab,
      inspectorTab,
      selection,
      resolvedSessionId: selectedSession?.id ?? null,
    });
    if (!nextUrl) return;

    const curFull = `${window.location.pathname}${window.location.search}`;
    const shouldReplaceForPopOrRedirect =
      skipNextHistoryPushRef.current || pendingAutoRedirectRef.current;
    skipNextHistoryPushRef.current = false;
    pendingAutoRedirectRef.current = false;

    if (curFull === nextUrl) {
      lastSyncedUrlRef.current = nextUrl;
      return;
    }

    const curPath = window.location.pathname;
    const isBareEntryPath =
      curPath === "/" ||
      curPath === "/index.html" ||
      curPath === "/settings" ||
      curPath === "/workspaces" ||
      curPath === "/workspace" ||
      curPath === "/sessions" ||
      curPath === "/session";

    if (shouldReplaceForPopOrRedirect || lastSyncedUrlRef.current === null || isBareEntryPath) {
      window.history.replaceState(null, "", nextUrl);
    } else {
      window.history.pushState(null, "", nextUrl);
    }
    lastSyncedUrlRef.current = nextUrl;
  }, [
    mainView,
    historyTab,
    historyReplaySid,
    historyLane,
    settingsTab,
    inspectorTab,
    selection,
    selectedSession,
    selectedWorkspaceProject,
    skipNextHistoryPushRef,
  ]);

  useEffect(() => {
    if (mainView === "jobs") {
      document.title =
        runningJobCount > 0 ? `(${runningJobCount}) 后台进程 · Nexus` : "后台进程 · Nexus";
    } else if (mainView === "history") {
      document.title = historyReplaySid
        ? `历史回放 · #${shortSid(historyReplaySid)} · Nexus`
        : `${HISTORY_TAB_LABELS[historyTab]} · 历史归档 · Nexus`;
    } else if (mainView === "dashboard") {
      document.title = "面板概览 · Nexus";
    } else if (mainView === "settings") {
      const tabLabel = SETTINGS_TABS.find((t) => t.value === settingsTab)?.label ?? "系统设置";
      document.title = `${tabLabel} · Nexus`;
    } else if (selection?.kind === "compose") {
      if (selectedWorkspaceProject) {
        document.title = `新建会话 · ${projectDisplayName(selectedWorkspaceProject)} · Nexus`;
      } else if (selection.targetId === DEFAULT_WORKSPACE_ID) {
        document.title = "新建会话 · 默认工作区 · Nexus";
      } else {
        document.title = "新建会话 · Nexus";
      }
    } else if (selectedSession) {
      document.title = `${resolveSessionTitle(selectedSession)} · Nexus`;
    } else if (selectedWorkspaceProject) {
      document.title = `${projectDisplayName(selectedWorkspaceProject)} · Nexus`;
    } else {
      document.title = "默认工作区 · Nexus";
    }
  }, [
    mainView,
    historyTab,
    historyReplaySid,
    settingsTab,
    selection,
    selectedSession,
    selectedWorkspaceProject,
    resolveSessionTitle,
    runningJobCount,
  ]);
}
