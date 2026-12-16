import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { useCallback, useEffect, useState } from "react";

export type TauriPlatform = "windows" | "macos" | "linux";

export type TauriResizeDirection =
  | "East"
  | "North"
  | "NorthEast"
  | "NorthWest"
  | "South"
  | "SouthEast"
  | "SouthWest"
  | "West";

export interface DesktopInfoPayload {
  platform: TauriPlatform;
  panelPort: number;
  mcpPort: number;
  version: string;
  maximized: boolean;
  alwaysOnTop: boolean;
}

export interface PanelApiProxyResponse {
  status: number;
  body: string;
}

export interface TauriWindowChromeController {
  platform: TauriPlatform;
  panelPort: number;
  mcpPort: number;
  maximized: boolean;
  alwaysOnTop: boolean;
  startDragging: () => void;
  startResize: (direction: TauriResizeDirection) => void;
  minimize: () => void;
  toggleMaximize: () => void;
  toggleAlwaysOnTop: () => void;
  hideToTray: () => void;
  openInBrowser: (routePath?: string) => void;
  focusMainWindow: () => void;
  notifyApprovalQueueEmpty: () => void;
  syncBackgroundTheme: (theme: "light" | "dark") => void;
}

export function isTauriDesktop(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export function isApprovalWindowMode(): boolean {
  if (typeof window === "undefined") return false;
  try {
    return new URLSearchParams(window.location.search).get("desktop_mode") === "approval";
  } catch {
    return false;
  }
}

export async function invokePanelApi(
  method: string,
  path: string,
  body?: string
): Promise<PanelApiProxyResponse> {
  return invoke<PanelApiProxyResponse>("panel_api_request", {
    method,
    path,
    body: body ?? null,
  });
}

function detectInitialPlatform(): TauriPlatform {
  if (typeof navigator === "undefined") return "windows";
  const ua = navigator.userAgent.toLowerCase();
  if (ua.includes("mac")) return "macos";
  if (ua.includes("linux")) return "linux";
  return "windows";
}

function applyRootDesktopAttrs(
  platform: TauriPlatform,
  role: "main" | "approval",
  maximized: boolean,
  alwaysOnTop: boolean
): void {
  if (typeof document === "undefined") return;
  const root = document.documentElement;
  root.dataset.desktopShell = "1";
  root.dataset.desktopPlatform = platform;
  root.dataset.desktopRole = role;
  root.dataset.desktopMaximized = maximized ? "1" : "0";
  root.dataset.desktopPinned = alwaysOnTop ? "1" : "0";
}

export function useTauriWindowChrome(): TauriWindowChromeController | null {
  const inTauri = isTauriDesktop();
  const role: "main" | "approval" = isApprovalWindowMode() ? "approval" : "main";

  const [platform, setPlatform] = useState<TauriPlatform>(detectInitialPlatform);
  const [panelPort, setPanelPort] = useState(8788);
  const [mcpPort, setMcpPort] = useState(8787);
  const [maximized, setMaximized] = useState(false);
  const [alwaysOnTop, setAlwaysOnTop] = useState(role === "approval");

  useEffect(() => {
    if (!inTauri) return;
    applyRootDesktopAttrs(platform, role, maximized, alwaysOnTop);
  }, [inTauri, platform, role, maximized, alwaysOnTop]);

  useEffect(() => {
    if (!inTauri) return;
    let cancelled = false;
    const win = getCurrentWindow();

    void invoke<DesktopInfoPayload>("desktop_get_info")
      .then((info) => {
        if (cancelled) return;
        setPlatform(info.platform);
        setPanelPort(info.panelPort);
        setMcpPort(info.mcpPort);
        if (role === "main") {
          setMaximized(info.maximized);
          setAlwaysOnTop(info.alwaysOnTop);
        }
      })
      .catch(() => {});

    let unlistenResize: (() => void) | undefined;
    void win
      .onResized(async () => {
        try {
          const isMax = await win.isMaximized();
          if (!cancelled) setMaximized(isMax);
        } catch {
          // ignore
        }
      })
      .then((un) => {
        if (cancelled) un();
        else unlistenResize = un;
      })
      .catch(() => {});

    return () => {
      cancelled = true;
      unlistenResize?.();
    };
  }, [inTauri, role]);

  const startDragging = useCallback(() => {
    if (!inTauri) return;
    void getCurrentWindow().startDragging().catch(() => {});
  }, [inTauri]);

  const startResize = useCallback(
    (direction: TauriResizeDirection) => {
      if (!inTauri) return;
      void getCurrentWindow().startResizeDragging(direction).catch(() => {});
    },
    [inTauri]
  );

  const minimize = useCallback(() => {
    if (!inTauri) return;
    void getCurrentWindow().minimize().catch(() => {});
  }, [inTauri]);

  const toggleMaximize = useCallback(() => {
    if (!inTauri) return;
    const win = getCurrentWindow();
    void win
      .toggleMaximize()
      .then(() => win.isMaximized())
      .then((isMax) => setMaximized(isMax))
      .catch(() => {});
  }, [inTauri]);

  const toggleAlwaysOnTop = useCallback(() => {
    if (!inTauri) return;
    const next = !alwaysOnTop;
    setAlwaysOnTop(next);
    void invoke<boolean>("desktop_set_always_on_top", { enabled: next })
      .then((confirmed) => setAlwaysOnTop(confirmed))
      .catch(() => setAlwaysOnTop(!next));
  }, [inTauri, alwaysOnTop]);

  const hideToTray = useCallback(() => {
    if (!inTauri) return;
    void invoke("desktop_hide_window", { label: role }).catch(() => {
      void getCurrentWindow().hide().catch(() => {});
    });
  }, [inTauri, role]);

  const openInBrowser = useCallback(
    (routePath?: string) => {
      if (!inTauri) return;
      const currentRoute =
        routePath ??
        (typeof window !== "undefined"
          ? `${window.location.pathname}${window.location.search}`
          : "/");
      void invoke("desktop_open_in_browser", { path: currentRoute }).catch(() => {});
    },
    [inTauri]
  );

  const focusMainWindow = useCallback(() => {
    if (!inTauri) return;
    void invoke("desktop_focus_main").catch(() => {});
  }, [inTauri]);

  const notifyApprovalQueueEmpty = useCallback(() => {
    if (!inTauri) return;
    void invoke("desktop_dismiss_approval_if_empty").catch(() => {});
  }, [inTauri]);

  const syncBackgroundTheme = useCallback(
    (theme: "light" | "dark") => {
      if (!inTauri) return;
      const color = theme === "dark" ? "#0f131d" : "#f4f5f8";
      void getCurrentWindow().setBackgroundColor(color).catch(() => {});
    },
    [inTauri]
  );

  if (!inTauri) return null;

  return {
    platform,
    panelPort,
    mcpPort,
    maximized,
    alwaysOnTop,
    startDragging,
    startResize,
    minimize,
    toggleMaximize,
    toggleAlwaysOnTop,
    hideToTray,
    openInBrowser,
    focusMainWindow,
    notifyApprovalQueueEmpty,
    syncBackgroundTheme,
  };
}
