import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import type { PendingApprovalItem } from "../../lib/api";
import { IconChevronDown } from "../../components/Icons";
import { Modal } from "../../components/ui";
import {
  ApprovalPromptContent,
  getApprovalSessionActionCopy,
  getApprovalSourceMeta,
  splitApprovalReason,
} from "./ApprovalPromptContent";
import type { ApprovalAttentionController } from "./useApprovalAttention";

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
  const [expanded, setExpanded] = useState(false);
  const [confirmSession, setConfirmSession] = useState(false);
  const denyBtnRef = useRef<HTMLButtonElement>(null);
  const lastActiveRef = useRef<PendingApprovalItem | null>(null);
  const prevShownIdRef = useRef<string | null>(null);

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

  useEffect(() => {
    if (activeId && selectedId !== activeId) {
      setSelectedId(activeId);
    }
  }, [activeId, selectedId]);

  // 队列切换条目时重置折叠态与二步确认，并加 350ms 防误触保护（严格仅依赖 activeId 字符串）
  useEffect(() => {
    setExpanded(false);
    setConfirmSession(false);
    if (!activeId) {
      prevShownIdRef.current = null;
      setSwitchGuard(false);
      return;
    }
    const prevId = prevShownIdRef.current;
    prevShownIdRef.current = activeId;
    if (prevId && prevId !== activeId) {
      setSwitchGuard(true);
      const t = window.setTimeout(() => setSwitchGuard(false), 350);
      return () => {
        window.clearTimeout(t);
        setSwitchGuard(false);
      };
    }
    setSwitchGuard(false);
  }, [activeId]);

  useEffect(() => {
    if (!confirmSession) return;
    const t = window.setTimeout(() => setConfirmSession(false), 3500);
    return () => window.clearTimeout(t);
  }, [confirmSession]);

  useEffect(() => {
    if (minimized) setConfirmSession(false);
  }, [minimized]);

  useEffect(() => {
    if (!activeItem || minimized) return;
    const raf = window.requestAnimationFrame(() => {
      denyBtnRef.current?.focus({ preventScroll: true });
    });
    return () => window.cancelAnimationFrame(raf);
  }, [activeItem?.id, minimized]);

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
                aria-label="收起授权弹窗"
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
              onExpandedChange={setExpanded}
              codeMaxHeight={220}
            />

            <div className="appr-foot">
              <button
                type="button"
                className={`appr-session-pill ${confirmSession ? "is-confirming" : ""}`.trim()}
                disabled={busy || switchGuard || !activeItem}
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
                  disabled={busy || !activeItem}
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
                  disabled={busy || switchGuard || !activeItem}
                  onClick={() => {
                    setConfirmSession(false);
                    void handleDecide(current.id, "allow_once");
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
