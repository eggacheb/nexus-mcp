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
import {
  getApprovalPreviewMode,
  isApprovalPreviewMode,
  type ApprovalPreviewMode,
} from "./features/approvals/useApprovalAttention";
import { OnboardingScreen } from "./features/onboarding/OnboardingScreen";
import { UpdateModal, useAppUpdater } from "./features/updater/UpdateModal";
import { WorkspacePage } from "./pages/WorkspacePage";

function isOnboardingPreviewQuery(): boolean {
  if (!import.meta.env.DEV || typeof window === "undefined") return false;
  try {
    return new URLSearchParams(window.location.search).get("preview_onboarding") === "1";
  } catch {
    return false;
  }
}

function Shell() {
  const toast = useToast();
  const { mode, resolved, setMode } = useTheme();
  const desktopChrome = useTauriWindowChrome();
  const approvalMode = isApprovalWindowMode();
  const [status, setStatus] = useState<StatusPayload | null>(null);
  const [statusOk, setStatusOk] = useState(false);
  const [svcBusy, setSvcBusy] = useState(false);
  const [connectionEpoch, setConnectionEpoch] = useState(0);
  const [previewOnboarding, setPreviewOnboarding] = useState(() => isOnboardingPreviewQuery());

  const syncBackgroundTheme = desktopChrome?.syncBackgroundTheme;
  useEffect(() => {
    if (syncBackgroundTheme) {
      syncBackgroundTheme(resolved);
    }
  }, [syncBackgroundTheme, resolved]);

  const isRemoteDesktop = desktopChrome?.mode === "remote";
  const desktopWaitingBoot = Boolean(desktopChrome && !desktopChrome.infoLoaded);
  const needsDesktopOnboarding = Boolean(
    desktopChrome &&
      desktopChrome.infoLoaded &&
      (!desktopChrome.initialized ||
        (desktopChrome.mode === "remote" && !desktopChrome.remoteTokenConfigured))
  );
  const showOnboarding = !approvalMode && (needsDesktopOnboarding || previewOnboarding);

  const updater = useAppUpdater({
    enabled:
      !approvalMode &&
      !desktopWaitingBoot &&
      !showOnboarding &&
      !status?.tenantSlug,
    relayUpdateRequired: Boolean(status?.relay?.updateRequired),
    relayMinVersion: status?.relay?.minClientVersion ?? null,
  });

  const updateModalNode = !approvalMode ? (
    <UpdateModal
      open={updater.open}
      update={updater.update}
      checking={updater.checking}
      startingInstall={updater.startingInstall}
      required={updater.effectiveRequired}
      minClientVersion={updater.effectiveMinVersion}
      fallbackVersion={status?.version || desktopChrome?.version}
      onCheck={() => void updater.checkNow(false)}
      onInstall={() => void updater.startInstall()}
      onClose={updater.close}
    />
  ) : null;

  const statusSeqRef = useRef(0);
  const loadStatus = useCallback(async (patched?: StatusPayload) => {
    if (patched) {
      statusSeqRef.current += 1;
      setStatus(patched);
      setStatusOk(true);
      return;
    }
    if (desktopWaitingBoot || needsDesktopOnboarding) return;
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
  }, [isRemoteDesktop, desktopWaitingBoot, needsDesktopOnboarding]);

  useEffect(() => {
    let cancelled = false;
    let unlistenConn: (() => void) | undefined;
    let unlistenSwap: (() => void) | undefined;
    void listenDesktopConnectionChanged(() => {
      if (cancelled) return;
      statusSeqRef.current += 1;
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
      statusSeqRef.current += 1;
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
    if (desktopWaitingBoot || needsDesktopOnboarding) return;
    void loadStatus();
    const timer = setInterval(() => {
      void loadStatus();
    }, pollIntervalMs);
    return () => clearInterval(timer);
  }, [loadStatus, pollIntervalMs, desktopWaitingBoot, needsDesktopOnboarding]);

  const handleServiceAction = async (action: "start" | "stop" | "restart" | "reload") => {
    setSvcBusy(true);
    try {
      const next = await apiPost<StatusPayload>("/api/service", { action });
      void loadStatus(next);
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
    const win = (
      <DesktopApprovalWindow
        key={connectionEpoch}
        chrome={desktopChrome}
        status={status}
        statusOk={statusOk}
        resolvedTheme={resolved}
        onRefreshStatus={() => void loadStatus()}
      />
    );
    if (import.meta.env.DEV && isApprovalPreviewMode() && !desktopChrome) {
      const currentPreview = getApprovalPreviewMode() ?? "1";
      const switchPreview = (next: ApprovalPreviewMode) => {
        const u = new URL(window.location.href);
        u.searchParams.set("preview_approval", next);
        window.history.replaceState(null, "", u.toString());
        setConnectionEpoch((n) => n + 1);
      };
      const modes: Array<{ key: ApprovalPreviewMode; label: string }> = [
        { key: "all", label: "全场景 (5)" },
        { key: "1", label: "高危命令" },
        { key: "sandbox", label: "跨目录授权" },
        { key: "single", label: "单条" },
        { key: "urgent", label: "紧急倒计时" },
      ];
      return (
        <div className="appr-dev-stage">
          <div className="appr-dev-bar">
            {modes.map((m) => (
              <button
                key={m.key}
                type="button"
                className={`nx-btn nx-btn--sm ${
                  currentPreview === m.key ? "nx-btn--primary" : "nx-btn--ghost"
                }`}
                onClick={() => switchPreview(m.key)}
              >
                {m.label}
              </button>
            ))}
            <span className="appr-dev-bar__sep" aria-hidden="true" />
            <button
              type="button"
              className="nx-btn nx-btn--ghost nx-btn--sm"
              onClick={(e) =>
                setMode(resolved === "dark" ? "light" : "dark", {
                  x: e.clientX,
                  y: e.clientY,
                })
              }
            >
              {resolved === "dark" ? "浅色" : "深色"}
            </button>
            <button
              type="button"
              className="nx-btn nx-btn--ghost nx-btn--sm"
              onClick={() => setConnectionEpoch((n) => n + 1)}
            >
              重置
            </button>
          </div>
          <div className="appr-dev-frame">{win}</div>
        </div>
      );
    }
    return win;
  }

  if (desktopWaitingBoot && desktopChrome) {
    return (
      <div className="desktop-shell-frame">
        <DesktopTitleBar
          chrome={desktopChrome}
          status={null}
          resolvedTheme={resolved}
        />
        <div className="ob-stage" />
        <DesktopResizeHandles chrome={desktopChrome} />
      </div>
    );
  }

  if (showOnboarding) {
    const onboardingNode = (
      <OnboardingScreen
        chrome={desktopChrome}
        resolvedTheme={resolved}
        themeMode={mode}
        onCycleTheme={handleCycleTheme}
        previewMode={previewOnboarding && !needsDesktopOnboarding}
        onExitPreview={() => {
          setPreviewOnboarding(false);
          if (typeof window !== "undefined") {
            const u = new URL(window.location.href);
            u.searchParams.delete("preview_onboarding");
            window.history.replaceState(null, "", u.toString());
          }
        }}
        onCompleted={() => {
          setPreviewOnboarding(false);
          setConnectionEpoch((n) => n + 1);
          void loadStatus();
        }}
      />
    );
    if (desktopChrome) {
      return (
        <div className="desktop-shell-frame">
          <DesktopTitleBar
            chrome={desktopChrome}
            status={null}
            resolvedTheme={resolved}
            update={updater.update}
            updateRequired={updater.effectiveRequired}
            minClientVersion={updater.effectiveMinVersion}
            onOpenUpdate={() => updater.setOpen(true)}
          />
          {onboardingNode}
          {updateModalNode}
          <DesktopResizeHandles chrome={desktopChrome} />
        </div>
      );
    }
    return (
      <>
        {onboardingNode}
        {updateModalNode}
      </>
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
          update={updater.update}
          updateRequired={updater.effectiveRequired}
          minClientVersion={updater.effectiveMinVersion}
          onOpenUpdate={() => updater.setOpen(true)}
        />
        {workspaceNode}
        {updateModalNode}
        <DesktopResizeHandles chrome={desktopChrome} />
      </div>
    );
  }

  return (
    <>
      {workspaceNode}
      {updateModalNode}
    </>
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
