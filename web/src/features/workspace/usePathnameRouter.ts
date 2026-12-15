import { useEffect, useMemo, useRef, useState } from "react";
import type { TargetItem } from "../../lib/api";
import {
  DEFAULT_WORKSPACE_ID,
  SETTINGS_TABS,
  type InspectorTab,
  type LogicalSession,
  type MainView,
  type Selection,
  type SettingsSubTab,
} from "./workspaceTypes";
import { projectDisplayName, shortSid } from "./workspaceUtils";

export interface ParsedRouteState {
  mainView: MainView;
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

export function parseRouteFromPathname(pathname: string): ParsedRouteState {
  const segs = pathname
    .split("/")
    .map((s) => s.trim())
    .filter(Boolean);

  if (segs[0] === "jobs") {
    return { mainView: "jobs", settingsTab: "nodes", inspectorTab: "tools", selection: null };
  }
  if (segs[0] === "dashboard") {
    return {
      mainView: "dashboard",
      settingsTab: "nodes",
      inspectorTab: "tools",
      selection: null,
    };
  }
  if (segs[0] === "settings") {
    const sub = segs[1];
    const settingsTab: SettingsSubTab =
      sub === "access" || sub === "advanced" || sub === "nodes" ? sub : "nodes";
    return { mainView: "settings", settingsTab, inspectorTab: "tools", selection: null };
  }
  if (segs[0] === "new") {
    const tid = segs[1] ? safeDecodeSegment(segs[1]) : null;
    return {
      mainView: "workspace",
      settingsTab: "nodes",
      inspectorTab: "tools",
      selection: {
        kind: "compose",
        targetId: !tid ? null : tid === "default" ? DEFAULT_WORKSPACE_ID : tid,
      },
    };
  }
  if (segs[0] === "workspaces" || segs[0] === "workspace") {
    const rawId = segs[1] ? safeDecodeSegment(segs[1]) : "default";
    return {
      mainView: "workspace",
      settingsTab: "nodes",
      inspectorTab: "tools",
      selection: {
        kind: "workspace",
        id: rawId === "default" || rawId === DEFAULT_WORKSPACE_ID ? DEFAULT_WORKSPACE_ID : rawId,
      },
    };
  }
  if ((segs[0] === "sessions" || segs[0] === "session") && segs[1]) {
    const sid = safeDecodeSegment(segs[1]);
    const tabSeg = segs[2];
    const inspectorTab: InspectorTab =
      tabSeg === "jobs" || tabSeg === "logs" || tabSeg === "tools" ? tabSeg : "tools";
    return {
      mainView: "workspace",
      settingsTab: "nodes",
      inspectorTab,
      selection: { kind: "session", id: sid },
    };
  }

  return { mainView: "workspace", settingsTab: "nodes", inspectorTab: "tools", selection: null };
}

export function buildPathnameFromState(opts: {
  mainView: MainView;
  settingsTab: SettingsSubTab;
  inspectorTab: InspectorTab;
  selection: Selection;
  resolvedSessionId?: string | null;
}): string | null {
  const { mainView, settingsTab, inspectorTab, selection, resolvedSessionId } = opts;
  if (mainView === "jobs") return "/jobs";
  if (mainView === "dashboard") return "/dashboard";
  if (mainView === "settings") return `/settings/${settingsTab}`;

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
      parseRouteFromPathname(typeof window !== "undefined" ? window.location.pathname : "/"),
    []
  );

  const [mainView, setMainView] = useState<MainView>(initialRoute.mainView);
  const [settingsTab, setSettingsTab] = useState<SettingsSubTab>(initialRoute.settingsTab);
  const [inspectorTab, setInspectorTab] = useState<InspectorTab>(initialRoute.inspectorTab);
  const [selection, setSelection] = useState<Selection>(initialRoute.selection);
  const skipNextHistoryPushRef = useRef(false);

  useEffect(() => {
    const onPopState = () => {
      const parsed = parseRouteFromPathname(window.location.pathname);
      skipNextHistoryPushRef.current = true;
      setMainView(parsed.mainView);
      setSettingsTab(parsed.settingsTab);
      setInspectorTab(parsed.inspectorTab);
      if (parsed.selection !== null) {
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
    settingsTab,
    setSettingsTab,
    inspectorTab,
    setInspectorTab,
    selection,
    setSelection,
    skipNextHistoryPushRef,
  };
}

export function usePathnameDocumentSync(opts: {
  mainView: MainView;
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
    settingsTab,
    inspectorTab,
    selection,
    selectedSession,
    selectedWorkspaceProject,
    resolveSessionTitle,
    runningJobCount,
    skipNextHistoryPushRef,
  } = opts;

  useEffect(() => {
    const nextPath = buildPathnameFromState({
      mainView,
      settingsTab,
      inspectorTab,
      selection,
      resolvedSessionId: selectedSession?.id ?? null,
    });
    if (!nextPath) return;

    if (skipNextHistoryPushRef.current) {
      skipNextHistoryPushRef.current = false;
      if (window.location.pathname !== nextPath) {
        window.history.replaceState(null, "", nextPath);
      }
      return;
    }

    const curPath = window.location.pathname;
    if (curPath === nextPath) return;

    if (curPath === "/" || curPath === "/index.html" || curPath === "/settings") {
      window.history.replaceState(null, "", nextPath);
    } else {
      window.history.pushState(null, "", nextPath);
    }
  }, [mainView, settingsTab, inspectorTab, selection, selectedSession?.id, skipNextHistoryPushRef]);

  useEffect(() => {
    if (mainView === "jobs") {
      document.title =
        runningJobCount > 0 ? `(${runningJobCount}) 后台进程 · Nexus` : "后台进程 · Nexus";
    } else if (mainView === "dashboard") {
      document.title = "仪表盘 · Nexus";
    } else if (mainView === "settings") {
      const tabLabel = SETTINGS_TABS.find((t) => t.value === settingsTab)?.label ?? "系统设置";
      document.title = `${tabLabel} · Nexus`;
    } else if (selection?.kind === "compose") {
      if (selectedWorkspaceProject) {
        document.title = `新聊天 · ${projectDisplayName(selectedWorkspaceProject)} · Nexus`;
      } else if (selection.targetId === DEFAULT_WORKSPACE_ID) {
        document.title = "新聊天 · 默认工作区 · Nexus";
      } else {
        document.title = "新聊天 · Nexus";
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
    settingsTab,
    selection,
    selectedSession,
    selectedWorkspaceProject,
    resolveSessionTitle,
    runningJobCount,
  ]);
}
