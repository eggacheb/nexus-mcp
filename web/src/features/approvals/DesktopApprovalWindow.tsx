import type React from "react";
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import type { StatusPayload } from "../../lib/api";
import { IconX } from "../../components/Icons";
import { useToast } from "../../components/ui";
import type { TauriWindowChromeController } from "../../lib/tauriDesktop";
import {
  APPROVAL_HIDE_GRACE_MS,
  deriveApprovalWindowState,
  shouldAutoHideApprovalWindow,
} from "../../lib/approvalWindowState.mjs";
import {
  ApprovalPromptContent,
  getApprovalSessionActionCopy,
  getApprovalSourceMeta,
  splitApprovalReason,
} from "./ApprovalPromptContent";
import { useApprovalAttention } from "./useApprovalAttention";

const APPROVAL_WINDOW_WIDTH = 560;
const APPROVAL_MIN_HEIGHT = 240;
const APPROVAL_MAX_HEIGHT = 560;

export interface DesktopApprovalWindowProps {
  chrome: TauriWindowChromeController | null;
  status: StatusPayload | null;
  statusOk: boolean;
  resolvedTheme: "light" | "dark";
  onRefreshStatus: () => void;
}

export function DesktopApprovalWindow({
  chrome,
  status,
  statusOk,
  resolvedTheme,
  onRefreshStatus,
}: DesktopApprovalWindowProps) {
  const toast = useToast();
  const onRefreshStatusRef = useRef(onRefreshStatus);
  onRefreshStatusRef.current = onRefreshStatus;

  const handleAfterDecision = useCallback(() => {
    onRefreshStatusRef.current();
  }, []);

  const {
    pending,
    approvalsOk,
    approvalsError,
    decidingId,
    nowMs,
    handleDecide,
    refreshApprovals,
  } = useApprovalAttention({
    status,
    toast,
    onAfterDecision: handleAfterDecision,
  });

  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [switchGuard, setSwitchGuard] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const [confirmSession, setConfirmSession] = useState(false);
  const [wakeEpoch, setWakeEpoch] = useState(0);

  const sheetRef = useRef<HTMLDivElement>(null);
  const denyBtnRef = useRef<HTMLButtonElement>(null);
  const prevShownIdRef = useRef<string | null>(null);
  const prevPendingLenRef = useRef<number>(0);
  const lastHeightRef = useRef<number>(0);
  const dismissSentRef = useRef(false);

  const notifyQueueEmpty = chrome?.notifyApprovalQueueEmpty;
  const hideToTray = chrome?.hideToTray;
  const startDragging = chrome?.startDragging;
  const resizeWindow = chrome?.resizeWindow;
  const isMac = chrome?.platform === "macos";

  const resolvedIdx = pending.length
    ? Math.max(
        0,
        selectedId ? pending.findIndex((p) => p.id === selectedId) : 0
      )
    : -1;
  const current = resolvedIdx >= 0 ? (pending[resolvedIdx] ?? null) : null;
  const currentId = current?.id ?? null;

  useEffect(() => {
    if (currentId && selectedId !== currentId) {
      setSelectedId(currentId);
    }
  }, [currentId, selectedId]);

  // 切换条目时重置折叠态与二步确认，并施加 350ms 防误触保护（严格仅依赖 currentId 字符串）
  useEffect(() => {
    setExpanded(false);
    setConfirmSession(false);
    if (!currentId) {
      prevShownIdRef.current = null;
      setSwitchGuard(false);
      return;
    }
    const prevId = prevShownIdRef.current;
    prevShownIdRef.current = currentId;
    if (prevId && prevId !== currentId) {
      setSwitchGuard(true);
      const t = window.setTimeout(() => setSwitchGuard(false), 350);
      return () => {
        window.clearTimeout(t);
        setSwitchGuard(false);
      };
    }
    setSwitchGuard(false);
  }, [currentId]);

  useEffect(() => {
    if (!confirmSession) return;
    const t = window.setTimeout(() => setConfirmSession(false), 3500);
    return () => window.clearTimeout(t);
  }, [confirmSession]);

  // 默认聚焦「拒绝」按钮，防止盲按回车或空格误放行高危命令
  useEffect(() => {
    if (!current) return;
    const raf = window.requestAnimationFrame(() => {
      denyBtnRef.current?.focus({ preventScroll: true });
    });
    return () => window.cancelAnimationFrame(raf);
  }, [current?.id]);

  // Esc 快捷隐藏独立授权小窗至托盘
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !e.isComposing) {
        e.preventDefault();
        hideToTray?.();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [hideToTray]);

  // 跟随折叠/展开内容动态调整桌面授权小窗高度
  useLayoutEffect(() => {
    if (!resizeWindow) return;
    const el = sheetRef.current;
    if (!el) return;

    const syncHeight = () => {
      const measured = Math.ceil(el.getBoundingClientRect().height);
      if (!measured) return;
      const clamped = Math.max(
        APPROVAL_MIN_HEIGHT,
        Math.min(APPROVAL_MAX_HEIGHT, measured)
      );
      if (Math.abs(clamped - lastHeightRef.current) >= 2) {
        lastHeightRef.current = clamped;
        resizeWindow(APPROVAL_WINDOW_WIDTH, clamped);
      }
    };

    syncHeight();
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(syncHeight);
    ro.observe(el);
    return () => ro.disconnect();
  }, [resizeWindow, currentId, expanded]);

  useEffect(() => {
    if (prevPendingLenRef.current > 0 && pending.length === 0) {
      onRefreshStatusRef.current();
    }
    prevPendingLenRef.current = pending.length;
  }, [pending.length]);

  useEffect(() => {
    const resetGraceOnWake = () => {
      dismissSentRef.current = false;
      setWakeEpoch((n) => n + 1);
      void refreshApprovals();
      onRefreshStatusRef.current();
    };

    const onVisibilityChange = () => {
      if (typeof document !== "undefined" && !document.hidden) {
        resetGraceOnWake();
      }
    };

    const onWindowFocus = () => {
      if (dismissSentRef.current) {
        resetGraceOnWake();
      }
    };

    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVisibilityChange);
    }
    window.addEventListener("focus", onWindowFocus);

    return () => {
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVisibilityChange);
      }
      window.removeEventListener("focus", onWindowFocus);
    };
  }, [refreshApprovals]);

  const statusPendingCount = status?.pendingApprovalsCount ?? 0;
  const windowState = deriveApprovalWindowState({
    statusOk,
    approvalsOk,
    pendingCount: pending.length,
    statusPendingCount,
  });

  useEffect(() => {
    if (windowState !== "connected_empty") {
      dismissSentRef.current = false;
      return;
    }
    const timer = window.setTimeout(() => {
      if (shouldAutoHideApprovalWindow(windowState, true, dismissSentRef.current)) {
        dismissSentRef.current = true;
        notifyQueueEmpty?.();
      }
    }, APPROVAL_HIDE_GRACE_MS);
    return () => window.clearTimeout(timer);
  }, [windowState, wakeEpoch, notifyQueueEmpty]);

  const handleDragMouseDown = (e: React.MouseEvent<HTMLElement>) => {
    if (e.button !== 0) return;
    const target = e.target instanceof Element ? e.target : null;
    if (target && target.closest("[data-no-drag], button, a, input, pre, code")) {
      return;
    }
    if (e.detail === 1) {
      startDragging?.();
    }
  };

  const liveRemainingMs = current
    ? Math.max(0, current.expiresAtMs - nowMs)
    : 0;
  const remainingSec = Math.ceil(liveRemainingMs / 1000);
  const isUrgent = current !== null && remainingSec <= 20;
  const busy = Boolean(current && decidingId === current.id);
  const headerCopy = current
    ? splitApprovalReason(current.matchedRule, current.reason)
    : null;
  const sourceMeta = current ? getApprovalSourceMeta(current) : null;
  const sessionActionCopy = current
    ? getApprovalSessionActionCopy(current)
    : null;
  const isSandbox = sourceMeta?.tone === "sandbox";

  return (
    <div className="dt-appr-window" data-theme={resolvedTheme}>
      {current ? (
        <div
          ref={sheetRef}
          className={`dt-appr-sheet ${isMac ? "is-mac" : ""}`.trim()}
          onMouseDown={handleDragMouseDown}
        >
          <div className="dt-appr-head-block" data-tauri-drag-region>
            <header className="dt-appr-topbar" data-tauri-drag-region>
              <span className="appr-title-row" data-tauri-drag-region>
                <span
                  className={`appr-title-dot ${
                    isUrgent
                      ? "is-urgent"
                      : isSandbox
                        ? "is-sandbox"
                        : "is-danger"
                  }`.trim()}
                  aria-hidden="true"
                />
                <h1 className="appr-headline" data-tauri-drag-region>
                  {headerCopy?.title}
                </h1>
              </span>

              <div className="dt-appr-head__right" data-no-drag>
                {pending.length > 1 ? (
                  <div className="dt-appr-pager">
                    <button
                      type="button"
                      className="dt-appr-pager__btn"
                      disabled={resolvedIdx <= 0}
                      aria-label="上一条"
                      onClick={() => {
                        const prev = pending[Math.max(0, resolvedIdx - 1)];
                        if (prev) setSelectedId(prev.id);
                      }}
                    >
                      ‹
                    </button>
                    <span>
                      {Math.max(1, resolvedIdx + 1)} / {pending.length}
                    </span>
                    <button
                      type="button"
                      className="dt-appr-pager__btn"
                      disabled={resolvedIdx >= pending.length - 1}
                      aria-label="下一条"
                      onClick={() => {
                        const nxt = pending[Math.min(pending.length - 1, resolvedIdx + 1)];
                        if (nxt) setSelectedId(nxt.id);
                      }}
                    >
                      ›
                    </button>
                  </div>
                ) : null}

                <span
                  className={`dt-appr-timer ${isUrgent ? "is-urgent" : ""}`.trim()}
                  title="超时未响应将自动拒绝"
                >
                  {remainingSec}s
                </span>

                <button
                  type="button"
                  className="dt-appr-close"
                  aria-label="隐藏授权窗口"
                  title="隐藏至托盘（Esc）"
                  onClick={() => hideToTray?.()}
                >
                  <IconX size={14} />
                </button>
              </div>
            </header>

            {headerCopy?.detail ? (
              <p className="appr-subline" data-tauri-drag-region>
                {headerCopy.detail}
              </p>
            ) : null}
          </div>

          <ApprovalPromptContent
            item={current}
            expanded={expanded}
            onExpandedChange={setExpanded}
            codeMaxHeight={220}
          />

          <footer className="appr-foot" data-no-drag>
            <button
              type="button"
              className={`appr-session-pill ${confirmSession ? "is-confirming" : ""}`.trim()}
              disabled={busy || switchGuard}
              title={
                confirmSession
                  ? "再次点击确认 30 分钟内自动放行"
                  : sessionActionCopy?.title
              }
              onClick={() => {
                if (!confirmSession) {
                  setConfirmSession(true);
                  return;
                }
                setConfirmSession(false);
                void handleDecide(current.id, "allow_session");
              }}
            >
              {confirmSession
                ? `确认${sessionActionCopy?.label ?? " 30 分钟内允许同类"}？`
                : (sessionActionCopy?.label ?? "30 分钟内允许同类")}
            </button>

            <div className="appr-foot__btns">
              <button
                ref={denyBtnRef}
                type="button"
                className="appr-btn appr-btn--deny"
                disabled={busy}
                onClick={() => {
                  setConfirmSession(false);
                  void handleDecide(current.id, "deny");
                }}
              >
                {busy ? "处理中…" : "拒绝"}
              </button>
              <button
                type="button"
                className="appr-btn appr-btn--allow"
                disabled={busy || switchGuard}
                onClick={() => {
                  setConfirmSession(false);
                  void handleDecide(current.id, "allow_once");
                }}
              >
                允许
              </button>
            </div>
          </footer>
        </div>
      ) : (
        <div ref={sheetRef} className="dt-appr-empty" onMouseDown={handleDragMouseDown}>
          <span>
            {windowState === "disconnected"
              ? "连接暂时中断，正在重试同步…"
              : windowState === "connected_empty"
                ? "当前无待授权请求"
                : "正在同步待授权队列…"}
          </span>
          {windowState === "disconnected" ? (
            <>
              {approvalsError ? (
                <span className="nx-muted" style={{ fontSize: 12 }}>
                  {approvalsError}
                </span>
              ) : null}
              <button
                type="button"
                className="appr-btn appr-btn--deny"
                onClick={() => {
                  void refreshApprovals();
                  onRefreshStatusRef.current();
                }}
              >
                重试
              </button>
            </>
          ) : null}
        </div>
      )}
    </div>
  );
}
