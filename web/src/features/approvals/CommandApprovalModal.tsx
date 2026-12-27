import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import type { PendingApprovalItem } from "../../lib/api";
import {
  IconChevronDown,
  IconFolder,
  IconShieldAlert,
  IconTerminal,
} from "../../components/Icons";
import { ShellCode } from "../../components/ShellCode";
import {
  Badge,
  Button,
  CodeTag,
  Modal,
  TextInput,
} from "../../components/ui";
import { formatPath } from "../workspace/workspaceUtils";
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
  const [notesById, setNotesById] = useState<Record<string, string>>({});
  const [notifPerm, setNotifPerm] = useState<string>(() =>
    typeof window !== "undefined" && "Notification" in window
      ? Notification.permission
      : "unsupported"
  );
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

  // 队列切换条目时对放行按钮加 350ms 防误触保护，防止上一条刚超时消失时鼠标点击穿透误批下一条；
  // 严格仅依赖 activeId 字符串，避免轮询刷新对象引用或 selectedId 同步触发 cleanup 清掉解锁定时器导致永久禁用
  useEffect(() => {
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
    if (!activeItem || minimized) return;
    const raf = window.requestAnimationFrame(() => {
      denyBtnRef.current?.focus({ preventScroll: true });
    });
    return () => window.cancelAnimationFrame(raf);
  }, [activeItem?.id, minimized]);

  const totalWindowMs = current
    ? Math.max(15_000, current.expiresAtMs - current.createdAtMs)
    : 120_000;
  const liveRemainingMs = current
    ? Math.max(0, current.expiresAtMs - nowMs)
    : 0;
  const remainingSec = Math.ceil(liveRemainingMs / 1000);
  const pct = Math.max(0, Math.min(100, (liveRemainingMs / totalWindowMs) * 100));
  const isUrgent = remainingSec <= 20;
  const busy = Boolean(current && decidingId === current.id);
  const currentNote = current ? (notesById[current.id] ?? "") : "";

  return (
    <>
      {pending.length > 0 && minimized && current && typeof document !== "undefined" &&
        createPortal(
          <button
            type="button"
            className={`appr-float-pill ${isUrgent ? "is-urgent" : ""}`.trim()}
            onClick={() => setMinimized(false)}
          >
            <span className="appr-float-pill__icon">
              <IconShieldAlert size={16} />
            </span>
            <span className="appr-float-pill__text">
              <strong>{pending.length} 项高危命令待授权</strong>
              <small>
                {current.matchedRule} · 剩余 {remainingSec}s（超时自动拒绝）
              </small>
            </span>
            <span className="appr-float-pill__cta">点击处理</span>
          </button>,
          document.body
        )}

      <Modal
        open={pending.length > 0 && !minimized}
        width={620}
        zIndex={9300}
        closeOnBackdrop={false}
        hideCloseButton
        onClose={() => setMinimized(true)}
        onEscape={() => setMinimized(true)}
        className="appr-dialog"
        title={
          <span className="appr-title">
            <span className="appr-title__badge">
              <IconShieldAlert size={18} />
            </span>
            <span>高危命令执行授权请求</span>
          </span>
        }
        headerExtra={
          current ? (
            <div className="nx-row" style={{ gap: 8 }}>
              {pending.length > 1 && (
                <div className="appr-queue-nav">
                  <button
                    type="button"
                    className="appr-queue-nav__btn"
                    disabled={resolvedIdx <= 0}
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
                    className="appr-queue-nav__btn"
                    disabled={resolvedIdx >= pending.length - 1}
                    onClick={() => {
                      const nxt = pending[Math.min(pending.length - 1, resolvedIdx + 1)];
                      if (nxt) setSelectedId(nxt.id);
                    }}
                  >
                    ›
                  </button>
                </div>
              )}
              <Badge tone={isUrgent ? "danger" : "warning"}>
                {remainingSec}s 后自动拒绝
              </Badge>
              <button
                type="button"
                className="appr-min-btn"
                title="暂时收起至右下角悬浮条（Esc）"
                onClick={() => setMinimized(true)}
              >
                <IconChevronDown size={14} />
                <span>收起</span>
              </button>
            </div>
          ) : null
        }
        footer={
          current ? (
            <div className="appr-footer">
              <div className="appr-footer__left">
                {notifPerm === "default" && (
                  <button
                    type="button"
                    className="st-cell-link"
                    onClick={() => {
                      void Notification.requestPermission().then((p) => setNotifPerm(p));
                    }}
                  >
                    开启后台浏览器提醒
                  </button>
                )}
              </div>
              <div className="appr-footer__actions">
                <Button
                  ref={denyBtnRef}
                  size="sm"
                  variant="danger"
                  disabled={busy || !activeItem}
                  onClick={() => void handleDecide(current.id, "deny", currentNote)}
                >
                  {busy ? "处理中…" : "拒绝执行"}
                </Button>
                <Button
                  size="sm"
                  variant="tonal"
                  disabled={busy || switchGuard || !activeItem}
                  title="在当前节点与当前工作区目录 30 分钟内自动放行命中的同类规则（不会跨工作区或跨规则放行）"
                  onClick={() => void handleDecide(current.id, "allow_session")}
                >
                  本工作区 30 分钟允许同类
                </Button>
                <Button
                  size="sm"
                  variant="primary"
                  disabled={busy || switchGuard || !activeItem}
                  onClick={() => void handleDecide(current.id, "allow_once")}
                >
                  仅允许这一次
                </Button>
              </div>
            </div>
          ) : null
        }
      >
        {current && (
          <div className="appr-body">
            <div className="appr-progress" aria-hidden="true">
              <div
                className={`appr-progress__fill ${isUrgent ? "is-urgent" : ""}`.trim()}
                style={{ width: `${pct}%` }}
              />
            </div>

            <div className="appr-alert-box">
              <div className="appr-alert-box__head">
                <Badge tone="warning">拦截规则：{current.matchedRule}</Badge>
                <span className="appr-alert-box__why">{current.reason}</span>
              </div>
              {(current.hits?.length ?? 0) > 1 && (
                <div className="appr-hits">
                  {(current.hits ?? []).map((h, idx) => (
                    <span key={idx} className="appr-hit-chip" title={h.why}>
                      <code>{h.executable}</code> · {h.rule}
                    </span>
                  ))}
                </div>
              )}
            </div>

            <div className="appr-meta-grid">
              <div className="appr-meta-item">
                <span className="appr-meta-item__k">调用工具 / 解释器</span>
                <span className="appr-meta-item__v">
                  <CodeTag>
                    <IconTerminal size={12} />
                    <span>
                      {current.toolName} · {current.shellKind}
                    </span>
                  </CodeTag>
                </span>
              </div>

              <div className="appr-meta-item">
                <span className="appr-meta-item__k">执行节点 / 发起方</span>
                <span className="appr-meta-item__v">
                  <CodeTag>{current.nodeLabel || current.nodeId}</CodeTag>
                  <Badge tone={current.isSubagent ? "brand" : "neutral"}>
                    {current.isSubagent
                      ? `子代理${current.agentRole ? ` · ${current.agentRole}` : ""} (#${current.sid})`
                      : `主控会话 (#${current.sid})`}
                  </Badge>
                </span>
              </div>

              <div className="appr-meta-item appr-meta-item--full">
                <span className="appr-meta-item__k">执行目录 (Working Directory)</span>
                <span className="appr-meta-item__v">
                  <CodeTag>
                    <IconFolder size={12} />
                    <span>
                      {current.targetLabel ? `${current.targetLabel} · ` : ""}
                      {formatPath(current.cwd)}
                    </span>
                  </CodeTag>
                </span>
              </div>
            </div>

            <div className="appr-cmd-section">
              <ShellCode
                frameless
                code={current.command}
                label="待确认的完整命令（敏感凭据已脱敏）"
                copyable
                maxHeight={220}
              />
            </div>

            <div className="appr-note-row">
              <TextInput
                size="sm"
                value={currentNote}
                onChange={(val) =>
                  setNotesById((prev) => ({
                    ...prev,
                    [current.id]: val,
                  }))
                }
                placeholder="拒绝原因备注（可选，拒绝时将一并回传给 AI 引导其改用安全替代方案）…"
              />
            </div>
          </div>
        )}
      </Modal>
    </>
  );
}
