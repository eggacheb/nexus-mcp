import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow, LogicalSize } from "@tauri-apps/api/window";
import { useCallback, useEffect, useState } from "react";
import {
  FOLDER_PICKER_BUSY_PREFIX,
  isFolderPickerBusyErrorCore,
} from "./httpErrors.mjs";

export type TauriPlatform = "windows" | "macos" | "linux";
export type DesktopMode = "local" | "remote";

export type TauriResizeDirection =
  | "East"
  | "North"
  | "NorthEast"
  | "NorthWest"
  | "South"
  | "SouthEast"
  | "SouthWest"
  | "West";

export interface DesktopInfo {
  platform: TauriPlatform;
  panelPort: number;
  mcpPort: number;
  version: string;
  maximized: boolean;
  alwaysOnTop: boolean;
  initialized: boolean;
  mode: DesktopMode;
  remoteUrl: string;
  remoteTokenConfigured: boolean;
  remoteUsername?: string;
  remoteRole?: string;
  attachLocalNode: boolean;
  managedLocalNodeId?: string | null;
  localEngineAvailable: boolean;
}

export type DesktopInfoPayload = DesktopInfo;

export interface DesktopConnectionConfig {
  initialized: boolean;
  mode: DesktopMode;
  remoteUrl: string;
  remoteTokenConfigured?: boolean;
  remoteUsername?: string;
  remoteRole?: string;
  attachLocalNode: boolean;
  managedLocalNodeId?: string | null;
  localEngineAvailable: boolean;
}

export interface RemoteLoginInput {
  serverUrl: string;
  username: string;
  password: string;
}

export interface PanelApiProxyResponse {
  status: number;
  body: string;
}

export interface PickLocalFolderOptions {
  title?: string;
  defaultPath?: string;
}

export interface TauriWindowChromeController {
  platform: TauriPlatform;
  panelPort: number;
  mcpPort: number;
  version: string;
  maximized: boolean;
  alwaysOnTop: boolean;
  infoLoaded: boolean;
  initialized: boolean;
  mode: DesktopMode;
  remoteUrl: string;
  remoteTokenConfigured: boolean;
  remoteUsername: string;
  remoteRole: string;
  attachLocalNode: boolean;
  managedLocalNodeId: string | null;
  localEngineAvailable: boolean;
  startDragging: () => void;
  startResize: (direction: TauriResizeDirection) => void;
  minimize: () => void;
  toggleMaximize: () => void;
  toggleAlwaysOnTop: () => void;
  hideToTray: () => void;
  focusMainWindow: () => void;
  notifyApprovalQueueEmpty: () => void;
  resizeWindow: (width: number, height: number) => void;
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

export class DesktopFolderPickerBusyError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "DesktopFolderPickerBusyError";
  }
}

export function isFolderPickerBusyError(err: unknown): boolean {
  if (err instanceof DesktopFolderPickerBusyError) return true;
  return isFolderPickerBusyErrorCore(err);
}

/**
 * 在 Tauri 桌面端调用进程内原生文件夹选择对话框（绑定主窗口真模态，避免 PowerShell 子进程与代理超时）。
 * 返回所选目录路径；用户取消时返回 null。
 */
export async function pickLocalFolder(
  options?: PickLocalFolderOptions
): Promise<string | null> {
  if (!isTauriDesktop()) {
    throw new Error("当前非桌面端环境，无法调用原生目录选择框");
  }
  try {
    const picked = await invoke<string | null>("desktop_pick_folder", {
      title: options?.title?.trim() || null,
      defaultPath: options?.defaultPath?.trim() || null,
    });
    return picked && picked.trim() ? picked.trim() : null;
  } catch (err) {
    const raw = err instanceof Error ? err.message : String(err || "");
    if (raw.includes(FOLDER_PICKER_BUSY_PREFIX)) {
      const clean = raw.split(FOLDER_PICKER_BUSY_PREFIX).pop()?.trim()
        || "当前已有一个系统目录选择框处于打开状态，请先完成或关闭后再试";
      throw new DesktopFolderPickerBusyError(clean);
    }
    throw err;
  }
}

const MAX_EXTERNAL_URL_LEN = 4096;

/**
 * 使用系统默认浏览器打开外部 http(s) 链接。
 * Tauri 2 WebView 会静默拦截 window.open(..., "noopener,noreferrer")，
 * 因此桌面端必须经由 tauri-plugin-opener 的 plugin:opener|open_url 命令唤起系统浏览器。
 */
export async function openExternalUrl(rawUrl: string): Promise<boolean> {
  const url = rawUrl.trim();
  if (!url || url.length > MAX_EXTERNAL_URL_LEN || /[\u0000-\u001f\u007f]/.test(url)) {
    return false;
  }
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return false;
  }
  if ((parsed.protocol !== "http:" && parsed.protocol !== "https:") || !parsed.hostname) {
    return false;
  }
  if (isTauriDesktop()) {
    try {
      await invoke("plugin:opener|open_url", { url: parsed.href });
      return true;
    } catch (err) {
      console.error("[desktop] openExternalUrl failed:", err);
      return false;
    }
  }
  return window.open(parsed.href, "_blank", "noopener,noreferrer") !== null;
}

export type BrowserExtensionSettingsTarget =
  | "chrome-tampermonkey"
  | "chrome-extensions"
  | "edge-tampermonkey"
  | "edge-extensions";

export interface BrowserExtensionOpenResult {
  opened: boolean;
  url: string;
  browserName: string;
}

const EXTENSION_SETTINGS_FALLBACK: Record<
  BrowserExtensionSettingsTarget,
  { url: string; browserName: string }
> = {
  "chrome-tampermonkey": {
    url: "chrome://extensions/?id=dhdgffkkebhmkfjojejmpbldmpobfkfo",
    browserName: "Google Chrome",
  },
  "chrome-extensions": {
    url: "chrome://extensions/",
    browserName: "Google Chrome",
  },
  "edge-tampermonkey": {
    url: "edge://extensions/?id=iikmkjmpaadaobahmlepeloendndfphd",
    browserName: "Microsoft Edge",
  },
  "edge-extensions": {
    url: "edge://extensions/",
    browserName: "Microsoft Edge",
  },
};

export async function openBrowserExtensionSettings(
  target: BrowserExtensionSettingsTarget
): Promise<BrowserExtensionOpenResult> {
  const fallback = EXTENSION_SETTINGS_FALLBACK[target];
  if (!isTauriDesktop()) {
    return { opened: false, ...fallback };
  }
  try {
    return await invoke<BrowserExtensionOpenResult>(
      "desktop_open_browser_extension_settings",
      { target }
    );
  } catch (err) {
    console.error("[desktop] openBrowserExtensionSettings failed:", err);
    return { opened: false, ...fallback };
  }
}

export async function stageDesktopUserscriptInstall(
  content: string
): Promise<string> {
  if (!isTauriDesktop()) {
    throw new Error("当前非桌面端环境，无法拉起本机一键安装服务");
  }
  return invoke<string>("desktop_stage_userscript_install", { content });
}

export async function getDesktopInfo(): Promise<DesktopInfo | null> {
  if (!isTauriDesktop()) return null;
  return invoke<DesktopInfo>("desktop_get_info");
}

export async function getDesktopConnectionConfig(): Promise<DesktopConnectionConfig | null> {
  if (!isTauriDesktop()) return null;
  return invoke<DesktopConnectionConfig>("desktop_get_connection_config");
}

export async function markDesktopInitialized(): Promise<DesktopInfo> {
  return invoke<DesktopInfo>("desktop_mark_initialized");
}

export async function enterLocalMode(preservedRemoteUrl = ""): Promise<DesktopInfo> {
  return invoke<DesktopInfo>("desktop_save_connection_config", {
    config: {
      mode: "local",
      remoteUrl: preservedRemoteUrl,
      remoteToken: "",
      attachLocalNode: false,
    },
  });
}

export async function loginRemoteAccount(
  input: RemoteLoginInput
): Promise<DesktopInfo> {
  return invoke<DesktopInfo>("desktop_login_remote", {
    input: {
      serverUrl: input.serverUrl,
      username: input.username,
      password: input.password,
      attachLocalNode: true,
    },
  });
}

export async function changeRemotePassword(
  currentPassword: string,
  newPassword: string
): Promise<boolean> {
  return invoke<boolean>("desktop_change_remote_password", {
    currentPassword,
    newPassword,
  });
}

export async function logoutDesktopAccount(): Promise<DesktopInfo> {
  return invoke<DesktopInfo>("desktop_logout");
}

export async function listenDesktopConnectionChanged(
  cb: () => void
): Promise<() => void> {
  if (!isTauriDesktop()) return () => {};
  return listen("desktop://connection-changed", () => {
    cb();
  });
}

export async function listenServerHotswapped(cb: () => void): Promise<() => void> {
  if (!isTauriDesktop()) return () => {};
  return listen("nexus://server-hotswapped", () => {
    cb();
  });
}

export function useDesktopConnectionInfo(): DesktopInfo | null {
  const inTauri = isTauriDesktop();
  const [info, setInfo] = useState<DesktopInfo | null>(null);

  useEffect(() => {
    if (!inTauri) return;
    let cancelled = false;
    const refresh = () => {
      void getDesktopInfo()
        .then((next) => {
          if (!cancelled && next) setInfo(next);
        })
        .catch(() => {});
    };

    refresh();

    let unlisten: (() => void) | undefined;
    void listenDesktopConnectionChanged(refresh)
      .then((un) => {
        if (cancelled) un();
        else unlisten = un;
      })
      .catch(() => {});

    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [inTauri]);

  return info;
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
  const [version, setVersion] = useState("2.1.0");
  const [maximized, setMaximized] = useState(false);
  const [alwaysOnTop, setAlwaysOnTop] = useState(role === "approval");
  const [infoLoaded, setInfoLoaded] = useState(false);
  const [initialized, setInitialized] = useState(true);
  const [mode, setMode] = useState<DesktopMode>("local");
  const [remoteUrl, setRemoteUrl] = useState("");
  const [remoteTokenConfigured, setRemoteTokenConfigured] = useState(false);
  const [remoteUsername, setRemoteUsername] = useState("");
  const [remoteRole, setRemoteRole] = useState("");
  const [attachLocalNode, setAttachLocalNode] = useState(false);
  const [managedLocalNodeId, setManagedLocalNodeId] = useState<string | null>(null);
  const [localEngineAvailable, setLocalEngineAvailable] = useState(true);

  useEffect(() => {
    if (!inTauri) return;
    applyRootDesktopAttrs(platform, role, maximized, alwaysOnTop);
  }, [inTauri, platform, role, maximized, alwaysOnTop]);

  useEffect(() => {
    if (!inTauri) return;
    let cancelled = false;
    const win = getCurrentWindow();

    const syncInfo = () => {
      void invoke<DesktopInfo>("desktop_get_info")
        .then((info) => {
          if (cancelled) return;
          setPlatform(info.platform);
          setPanelPort(info.panelPort);
          setMcpPort(info.mcpPort);
          if (info.version) setVersion(info.version);
          setInitialized(Boolean(info.initialized));
          setMode(info.mode ?? "local");
          setRemoteUrl(info.remoteUrl ?? "");
          setRemoteTokenConfigured(Boolean(info.remoteTokenConfigured));
          setRemoteUsername(info.remoteUsername ?? "");
          setRemoteRole(info.remoteRole ?? "");
          setAttachLocalNode(Boolean(info.attachLocalNode));
          setManagedLocalNodeId(info.managedLocalNodeId ?? null);
          setLocalEngineAvailable(info.localEngineAvailable !== false);
          if (role === "main") {
            setMaximized(info.maximized);
            setAlwaysOnTop(info.alwaysOnTop);
          }
          setInfoLoaded(true);
        })
        .catch(() => {
          if (!cancelled) setInfoLoaded(true);
        });
    };

    syncInfo();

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

    let unlistenConn: (() => void) | undefined;
    void listenDesktopConnectionChanged(syncInfo)
      .then((un) => {
        if (cancelled) un();
        else unlistenConn = un;
      })
      .catch(() => {});

    return () => {
      cancelled = true;
      unlistenResize?.();
      unlistenConn?.();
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

  const focusMainWindow = useCallback(() => {
    if (!inTauri) return;
    void invoke("desktop_focus_main").catch(() => {});
  }, [inTauri]);

  const notifyApprovalQueueEmpty = useCallback(() => {
    if (!inTauri) return;
    void invoke("desktop_dismiss_approval_if_empty").catch(() => {});
  }, [inTauri]);

  const resizeWindow = useCallback(
    (width: number, height: number) => {
      if (!inTauri) return;
      void getCurrentWindow()
        .setSize(new LogicalSize(width, height))
        .catch(() => {});
    },
    [inTauri]
  );

  const syncBackgroundTheme = useCallback(
    (theme: "light" | "dark") => {
      if (!inTauri) return;
      const color =
        role === "approval"
          ? theme === "dark"
            ? "#0b0b0d"
            : "#ffffff"
          : theme === "dark"
            ? "#0b0b0d"
            : "#ffffff";
      void getCurrentWindow().setBackgroundColor(color).catch(() => {});
    },
    [inTauri, role]
  );

  if (!inTauri) return null;

  return {
    platform,
    panelPort,
    mcpPort,
    version,
    maximized,
    alwaysOnTop,
    infoLoaded,
    initialized,
    mode,
    remoteUrl,
    remoteTokenConfigured,
    remoteUsername,
    remoteRole,
    attachLocalNode,
    managedLocalNodeId,
    localEngineAvailable,
    startDragging,
    startResize,
    minimize,
    toggleMaximize,
    toggleAlwaysOnTop,
    hideToTray,
    focusMainWindow,
    notifyApprovalQueueEmpty,
    resizeWindow,
    syncBackgroundTheme,
  };
}
