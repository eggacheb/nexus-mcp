import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import type { PendingApprovalItem } from "../../lib/api";
import { IconChevronDown } from "../../components/Icons";
import { Modal } from "../../components/ui";
import {
  ApprovalPromptContent,
  getApprovalSessionActionCopy,
  getApprovalSourceMeta,
  shouldAutoExpandApproval,
  splitApprovalReason,
} from "./ApprovalPromptContent";
import type { ApprovalAttentionController } from "./useApprovalAttention";

const SWITCH_GUARD_MS = 350;

export function CommandApprovalModal({
  controller,
}: {
  controller: ApprovalAttentionController;
}) {
  const {
    pending,
    minimized,
    setMinimized,
    decidingId,
    nowMs,
    handleDecide,
  } = controller;

  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [switchGuard, setSwitchGuard] = useState(false);
  const [expandedState, setExpandedState] = useState<{
    id: string | null;
    value: boolean;
  }>({ id: null, value: false });
  const [confirmSessionForId, setConfirmSessionForId] = useState<string | null>(null);
  const denyBtnRef = useRef<HTMLButtonElement>(null);
  const lastActiveRef = useRef<PendingApprovalItem | null>(null);
  const prevVisibleIdRef = useRef<string | null>(null);
  const guardUntilRef = useRef<number>(0);

  const resolvedIdx = pending.length
    ? Math.max(
        0,
        selectedId ? pending.findIndex((p) => p.id === selectedId) : 0
      )
    : -1;
  const activeItem = resolvedIdx >= 0 ? (pending[resolvedIdx] ?? null) : null;
  if (activeItem) {
    lastActiveRef.current = activeItem;
  }
  const current = activeItem ?? lastActiveRef.current;
  const activeId = activeItem?.id ?? null;
  const visibleActiveId = !minimized ? activeId : null;

  // 渲染期同步感知空队列首次弹出、条目切换与取消最小化恢复，首帧即阻断误触
  const justAppearedOrSwitched =
    visibleActiveId !== null && visibleActiveId !== prevVisibleIdRef.current;
  if (justAppearedOrSwitched) {
    guardUntilRef.current = Date.now() + SWITCH_GUARD_MS;
  }
  const effectiveSwitchGuard =
    switchGuard || justAppearedOrSwitched || Date.now() < guardUntilRef.current;

  const defaultExpanded = shouldAutoExpandApproval(current);
  const expanded =
    current && expandedState.id === current.id
      ? expandedState.value
      : defaultExpanded;
  const handleExpandedChange = (next: boolean) => {
    if (!current) return;
    setExpandedState({ id: current.id, value: next });
  };

  useEffect(() => {
    if (activeId && selectedId !== activeId) {
      setSelectedId(activeId);
    }
  }, [activeId, selectedId]);

  useEffect(() => {
    setConfirmSessionForId(null);
  }, [activeId]);

  // 首次弹出、切换条目或取消最小化恢复显示时施加 350ms 同步防误触保护
  useEffect(() => {
    if (!visibleActiveId) {
      prevVisibleIdRef.current = null;
      guardUntilRef.current = 0;
      setSwitchGuard(false);
      return;
    }
    prevVisibleIdRef.current = visibleActiveId;
    const now = Date.now();
    if (guardUntilRef.current <= now) {
      guardUntilRef.current = now + SWITCH_GUARD_MS;
    }
    setSwitchGuard(true);
    let t: number | null = null;
    const scheduleRelease = () => {
      const remain = guardUntilRef.current - Date.now();
      if (remain <= 0) {
        t = null;
        setSwitchGuard(false);
        return;
      }
      t = window.setTimeout(scheduleRelease, Math.max(16, remain));
    };
    t = window.setTimeout(
      scheduleRelease,
      Math.max(16, guardUntilRef.current - now)
    );
    return () => {
      if (t !== null) window.clearTimeout(t);
    };
  }, [visibleActiveId]);

  useEffect(() => {
    if (!confirmSessionForId) return;
    const t = window.setTimeout(() => setConfirmSessionForId(null), 3500);
    return () => window.clearTimeout(t);
  }, [confirmSessionForId]);

  useEffect(() => {
    if (minimized) setConfirmSessionForId(null);
  }, [minimized]);

  useEffect(() => {
    if (!activeItem || minimized) return;
    const raf = window.requestAnimationFrame(() => {
      denyBtnRef.current?.focus({ preventScroll: true });
    });
    return () => window.cancelAnimationFrame(raf);
  }, [activeItem?.id, minimized]);

  const isConfirmingSession = Boolean(
    activeId && confirmSessionForId === activeId
  );

  const liveRemainingMs = current
    ? Math.max(0, current.expiresAtMs - nowMs)
    : 0;
  const remainingSec = Math.ceil(liveRemainingMs / 1000);
  const isUrgent = remainingSec <= 20;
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
    <>
      {pending.length > 0 && minimized && current && typeof document !== "undefined" &&
        createPortal(
          <button
            type="button"
            className={`appr-float-pill ${isUrgent ? "is-urgent" : ""}`.trim()}
            onClick={() => setMinimized(false)}
          >
            <span
              className={`appr-live-dot ${isUrgent ? "is-urgent" : ""}`.trim()}
              aria-hidden="true"
            />
            <span className="appr-float-pill__text">
              <strong>
                {headerCopy?.title || current.matchedRule}
                {pending.length > 1 ? ` (+${pending.length - 1})` : ""}
              </strong>
              <small>{remainingSec}s</small>
            </span>
          </button>,
          document.body
        )}

      <Modal
        open={pending.length > 0 && !minimized}
        width={560}
        zIndex={9300}
        closeOnBackdrop={false}
        hideCloseButton
        onClose={() => setMinimized(true)}
        onEscape={() => setMinimized(true)}
        className="appr-dialog"
        title={
          <span className="appr-title-row">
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
            <span className="appr-headline">{headerCopy?.title ?? "安全授权"}</span>
          </span>
        }
        headerExtra={
          current ? (
            <div className="appr-modal-head-right">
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
                aria-label="收起审批窗口"
                title="收起至右下角（Esc）"
                onClick={() => setMinimized(true)}
              >
                <IconChevronDown size={15} />
              </button>
            </div>
          ) : null
        }
      >
        {current ? (
          <div className="appr-modal-stack">
            {headerCopy?.detail ? (
              <p className="appr-subline">{headerCopy.detail}</p>
            ) : null}

            <ApprovalPromptContent
              item={current}
              expanded={expanded}
              onExpandedChange={handleExpandedChange}
              codeMaxHeight={220}
            />

            <div key={current.id} className="appr-foot">
              <button
                type="button"
                className={`appr-session-pill ${isConfirmingSession ? "is-confirming" : ""}`.trim()}
                disabled={busy || effectiveSwitchGuard || !activeItem}
                title={
                  isConfirmingSession
                    ? "再次点击确认 30 分钟内自动放行"
                    : sessionActionCopy?.title
                }
                onClick={() => {
                  if (!activeItem || busy || Date.now() < guardUntilRef.current) return;
                  const targetId = activeItem.id;
                  if (confirmSessionForId !== targetId) {
                    setConfirmSessionForId(targetId);
                    return;
                  }
                  setConfirmSessionForId(null);
                  void handleDecide(targetId, "allow_session");
                }}
              >
                {isConfirmingSession
                  ? `确认${sessionActionCopy?.label ?? " 30 分钟内允许同类"}？`
                  : (sessionActionCopy?.label ?? "30 分钟内允许同类")}
              </button>

              <div className="appr-foot__btns">
                <button
                  ref={denyBtnRef}
                  type="button"
                  className="appr-btn appr-btn--deny"
                  disabled={busy || !activeItem}
                  onClick={() => {
                    if (!activeItem || busy) return;
                    setConfirmSessionForId(null);
                    void handleDecide(activeItem.id, "deny");
                  }}
                >
                  {busy ? "处理中…" : "拒绝"}
                </button>
                <button
                  type="button"
                  className="appr-btn appr-btn--allow"
                  disabled={busy || effectiveSwitchGuard || !activeItem}
                  onClick={() => {
                    if (!activeItem || busy || Date.now() < guardUntilRef.current) return;
                    setConfirmSessionForId(null);
                    void handleDecide(activeItem.id, "allow_once");
                  }}
                >
                  允许
                </button>
              </div>
            </div>
          </div>
        ) : null}
      </Modal>
    </>
  );
}
