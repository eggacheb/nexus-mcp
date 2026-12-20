import React, { useCallback, useEffect, useRef, useState } from "react";
import { resolveTheme, useTheme } from "./design/theme";
import type { ThemeMode, ThemeTransitionOrigin } from "./design/theme";
import { apiGet, apiPost } from "./lib/api";
import type { StatusPayload } from "./lib/api";
import {
  isApprovalWindowMode,
  listenDesktopConnectionChanged,
  listenServerHotswapped,
  useTauriWindowChrome,
} from "./lib/tauriDesktop";
import { DesktopResizeHandles } from "./components/desktop/DesktopResizeHandles";
import { DesktopTitleBar } from "./components/desktop/DesktopTitleBar";
import { ToastProvider, useToast } from "./components/ui";
import { DesktopApprovalWindow } from "./features/approvals/DesktopApprovalWindow";
import { WorkspacePage } from "./pages/WorkspacePage";

function Shell() {
  const toast = useToast();
  const { mode, resolved, setMode } = useTheme();
  const desktopChrome = useTauriWindowChrome();
  const approvalMode = isApprovalWindowMode();
  const [status, setStatus] = useState<StatusPayload | null>(null);
  const [statusOk, setStatusOk] = useState(false);
  const [svcBusy, setSvcBusy] = useState(false);
  const [connectionEpoch, setConnectionEpoch] = useState(0);

  const syncBackgroundTheme = desktopChrome?.syncBackgroundTheme;
  useEffect(() => {
    if (syncBackgroundTheme) {
      syncBackgroundTheme(resolved);
    }
  }, [syncBackgroundTheme, resolved]);

  const isRemoteDesktop = desktopChrome?.mode === "remote";
  const statusSeqRef = useRef(0);
  const loadStatus = useCallback(async () => {
    const seq = ++statusSeqRef.current;
    try {
      const data = await apiGet<StatusPayload>("/api/status");
      if (seq !== statusSeqRef.current) return;
      setStatus(data);
      setStatusOk(true);
    } catch {
      if (seq !== statusSeqRef.current) return;
      setStatusOk(false);
      if (isRemoteDesktop) {
        setStatus(null);
      }
    }
  }, [isRemoteDesktop]);

  useEffect(() => {
    let cancelled = false;
    let unlistenConn: (() => void) | undefined;
    let unlistenSwap: (() => void) | undefined;
    void listenDesktopConnectionChanged(() => {
      if (cancelled) return;
      setStatus(null);
      setStatusOk(false);
      setConnectionEpoch((n) => n + 1);
      void loadStatus();
    })
      .then((un) => {
        if (cancelled) un();
        else unlistenConn = un;
      })
      .catch(() => {});
    void listenServerHotswapped(() => {
      if (cancelled) return;
      setStatusOk(false);
      setConnectionEpoch((n) => n + 1);
      void loadStatus();
    })
      .then((un) => {
        if (cancelled) un();
        else unlistenSwap = un;
      })
      .catch(() => {});
    return () => {
      cancelled = true;
      unlistenConn?.();
      unlistenSwap?.();
    };
  }, [loadStatus]);

  const pollIntervalMs = approvalMode ? 2000 : 5000;
  useEffect(() => {
    void loadStatus();
    const timer = setInterval(() => {
      void loadStatus();
    }, pollIntervalMs);
    return () => clearInterval(timer);
  }, [loadStatus, pollIntervalMs]);

  const handleServiceAction = async (action: "start" | "stop" | "restart" | "reload") => {
    setSvcBusy(true);
    try {
      const next = await apiPost<StatusPayload>("/api/service", { action });
      setStatus(next);
      const labels = {
        start: "已启动 MCP 服务",
        stop: "已停止 MCP 服务",
        restart: "已重启 MCP 服务",
        reload: "配置已重载",
      };
      toast(labels[action], "success");
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setSvcBusy(false);
    }
  };

  const handleCycleTheme = (e?: React.MouseEvent<HTMLButtonElement>) => {
    const order: ThemeMode[] = ["light", "dark", "system"];
    const next = order[(order.indexOf(mode) + 1) % order.length];
    let origin: ThemeTransitionOrigin | undefined;
    if (e) {
      if (e.clientX > 0 || e.clientY > 0) {
        origin = { x: e.clientX, y: e.clientY };
      } else if (e.currentTarget) {
        const rect = e.currentTarget.getBoundingClientRect();
        origin = { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 };
      }
    }
    const nextSys = resolveTheme("system") === "dark" ? "深色" : "浅色";
    const visualChanged = setMode(next, origin);
    const names: Record<ThemeMode, string> = {
      light: "浅色外观",
      dark: "深色外观",
      system: `跟随系统（当前${nextSys}）`,
    };
    if (visualChanged) {
      window.setTimeout(() => toast(`已切换至${names[next]}`, "info"), 80);
    } else {
      toast(`已切换至${names[next]}`, "info");
    }
  };

  if (approvalMode) {
    return (
      <DesktopApprovalWindow
        key={connectionEpoch}
        chrome={desktopChrome}
        status={status}
        statusOk={statusOk}
        resolvedTheme={resolved}
        onRefreshStatus={() => void loadStatus()}
      />
    );
  }

  const workspaceNode = (
    <WorkspacePage
      key={connectionEpoch}
      status={status}
      svcBusy={svcBusy}
      onServiceAction={handleServiceAction}
      onRefreshStatus={loadStatus}
      themeMode={mode}
      resolvedTheme={resolved}
      onCycleTheme={handleCycleTheme}
    />
  );

  if (desktopChrome) {
    return (
      <div className="desktop-shell-frame">
        <DesktopTitleBar
          chrome={desktopChrome}
          status={status}
          resolvedTheme={resolved}
        />
        {workspaceNode}
        <DesktopResizeHandles chrome={desktopChrome} />
      </div>
    );
  }

  return workspaceNode;
}

export function App() {
  return (
    <ToastProvider>
      <Shell />
    </ToastProvider>
  );
}

export default App;
