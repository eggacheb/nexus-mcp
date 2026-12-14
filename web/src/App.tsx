import React, { useCallback, useEffect, useState } from "react";
import { resolveTheme, useTheme } from "./design/theme";
import type { ThemeMode, ThemeTransitionOrigin } from "./design/theme";
import { apiGet, apiPost } from "./lib/api";
import type { StatusPayload } from "./lib/api";
import { ToastProvider, useToast } from "./components/ui";
import { WorkspacePage } from "./pages/WorkspacePage";

function Shell() {
  const toast = useToast();
  const { mode, resolved, setMode } = useTheme();
  const [status, setStatus] = useState<StatusPayload | null>(null);
  const [svcBusy, setSvcBusy] = useState(false);

  const loadStatus = useCallback(async () => {
    try {
      const data = await apiGet<StatusPayload>("/api/status");
      setStatus(data);
    } catch {
      // 轮询静默忽略网络抖动
    }
  }, []);

  useEffect(() => {
    void loadStatus();
    const timer = setInterval(() => {
      void loadStatus();
    }, 5000);
    return () => clearInterval(timer);
  }, [loadStatus]);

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

  return (
    <WorkspacePage
      status={status}
      svcBusy={svcBusy}
      onServiceAction={handleServiceAction}
      onRefreshStatus={loadStatus}
      themeMode={mode}
      resolvedTheme={resolved}
      onCycleTheme={handleCycleTheme}
    />
  );
}

export function App() {
  return (
    <ToastProvider>
      <Shell />
    </ToastProvider>
  );
}

export default App;
