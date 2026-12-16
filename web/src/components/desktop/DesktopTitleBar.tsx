import type React from "react";
import type { StatusPayload } from "../../lib/api";
import type { TauriWindowChromeController } from "../../lib/tauriDesktop";

export interface DesktopTitleBarProps {
  chrome: TauriWindowChromeController;
  status: StatusPayload | null;
  resolvedTheme: "light" | "dark";
}

export function DesktopTitleBar({
  chrome,
  status,
  resolvedTheme,
}: DesktopTitleBarProps) {
  const pendingCount = status?.pendingApprovalsCount ?? 0;
  const execOnline =
    status?.executor?.ok !== false && status?.executor?.state !== "offline";
  const serviceOnline = status?.service?.state === "running" && execOnline;
  const mcpPort = status?.service?.port ?? chrome.mcpPort;

  const dotClass =
    pendingCount > 0
      ? "dt-bar__dot is-pending"
      : serviceOnline
        ? "dt-bar__dot is-online"
        : "dt-bar__dot is-offline";

  const pinBtnClass = chrome.alwaysOnTop
    ? "dt-bar__tool-btn is-active"
    : "dt-bar__tool-btn";

  const handleDragMouseDown = (e: React.MouseEvent<HTMLElement>) => {
    if (e.button !== 0) return;
    const target = e.target instanceof Element ? e.target : null;
    if (target && target.closest("[data-no-drag], button, a, input")) {
      return;
    }
    if (e.detail === 2) {
      chrome.toggleMaximize();
      return;
    }
    if (e.detail === 1) {
      chrome.startDragging();
    }
  };

  const handlePendingPillClick = () => {
    if (typeof document !== "undefined") {
      const floatPill =
        document.querySelector<HTMLButtonElement>(".appr-float-pill");
      if (floatPill) {
        floatPill.click();
        return;
      }
    }
    chrome.focusMainWindow();
  };

  return (
    <header
      className="dt-bar"
      data-tauri-drag-region
      data-theme-resolved={resolvedTheme}
      onMouseDown={handleDragMouseDown}
    >
      <div className="dt-bar__lead" data-tauri-drag-region>
        {chrome.platform === "macos" ? (
          <div
            className="dt-bar__mac-spacer"
            data-tauri-drag-region
            aria-hidden="true"
          />
        ) : null}

        <div className="dt-bar__telemetry">
          <span className={dotClass} aria-hidden="true" />
          <span className="dt-bar__port">MCP :{mcpPort}</span>
          {chrome.alwaysOnTop ? (
            <span className="dt-bar__pin-tag">· 已置顶</span>
          ) : null}
          {pendingCount > 0 ? (
            <button
              type="button"
              className="dt-bar__appr-pill"
              data-no-drag
              title={
                status?.pendingApprovalSummary
                  ? "待授权高危命令：" + status.pendingApprovalSummary
                  : "查看待授权高危命令"
              }
              onClick={handlePendingPillClick}
            >
              {pendingCount} 项命令待授权
            </button>
          ) : null}
        </div>
      </div>

      <div className="dt-bar__spacer" data-tauri-drag-region />

      <div className="dt-bar__controls" data-no-drag>
        <button
          type="button"
          className={pinBtnClass}
          aria-pressed={chrome.alwaysOnTop}
          onClick={chrome.toggleAlwaysOnTop}
          title={chrome.alwaysOnTop ? "取消窗口置顶" : "窗口置顶"}
          aria-label={chrome.alwaysOnTop ? "取消窗口置顶" : "窗口置顶"}
        >
          <svg
            className="dt-bar__pin-icon"
            width="15"
            height="15"
            viewBox="0 0 16 16"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.6"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
          >
            <path d="M5.6 2.5h4.8l-.55 3.1 1.75 1.55v1.1H4.4v-1.1l1.75-1.55L5.6 2.5Z" />
            <path d="M8 8.25v5.25" />
          </svg>
        </button>

        <button
          type="button"
          className="dt-bar__tool-btn"
          onClick={() => chrome.openInBrowser()}
          title="在默认浏览器中打开当前视图"
          aria-label="在默认浏览器中打开当前视图"
        >
          <svg
            width="15"
            height="15"
            viewBox="0 0 16 16"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.6"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
          >
            <path d="M12.5 8.8v3.2a1.5 1.5 0 0 1-1.5 1.5H4A1.5 1.5 0 0 1 2.5 12V5A1.5 1.5 0 0 1 4 3.5h3.2" />
            <path d="M9.8 2.5h3.7v3.7" />
            <path d="M13.3 2.7 7.6 8.4" />
          </svg>
        </button>

        {chrome.platform !== "macos" ? (
          <>
            <span className="dt-bar__divider" aria-hidden="true" />

            <button
              type="button"
              className="dt-bar__win-btn"
              onClick={chrome.minimize}
              title="最小化"
              aria-label="最小化"
            >
              <svg
                width="12"
                height="12"
                viewBox="0 0 12 12"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.35"
                strokeLinecap="round"
                aria-hidden="true"
              >
                <path d="M1 6h10" />
              </svg>
            </button>

            <button
              type="button"
              className="dt-bar__win-btn"
              onClick={chrome.toggleMaximize}
              title={chrome.maximized ? "向下还原" : "最大化"}
              aria-label={chrome.maximized ? "向下还原" : "最大化"}
            >
              {chrome.maximized ? (
                <svg
                  width="12"
                  height="12"
                  viewBox="0 0 12 12"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.3"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  aria-hidden="true"
                >
                  <rect x="1.25" y="3.25" width="7.5" height="7.5" rx="1.4" />
                  <path d="M3.5 3.25V2.35A1.1 1.1 0 0 1 4.6 1.25h5.05A1.1 1.1 0 0 1 10.75 2.35V7.4A1.1 1.1 0 0 1 9.65 8.5H8.75" />
                </svg>
              ) : (
                <svg
                  width="12"
                  height="12"
                  viewBox="0 0 12 12"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.35"
                  strokeLinejoin="round"
                  aria-hidden="true"
                >
                  <rect x="1.25" y="1.25" width="9.5" height="9.5" rx="1.7" />
                </svg>
              )}
            </button>

            <button
              type="button"
              className="dt-bar__win-btn dt-bar__win-btn--close"
              onClick={chrome.hideToTray}
              title="隐藏到系统托盘（后台服务继续运行）"
              aria-label="隐藏到系统托盘（后台服务继续运行）"
            >
              <svg
                width="12"
                height="12"
                viewBox="0 0 12 12"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.4"
                strokeLinecap="round"
                aria-hidden="true"
              >
                <path d="M1.5 1.5l9 9M10.5 1.5l-9 9" />
              </svg>
            </button>
          </>
        ) : null}
      </div>
    </header>
  );
}
