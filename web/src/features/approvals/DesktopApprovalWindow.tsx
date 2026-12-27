import type React from "react";
import { useCallback, useEffect, useRef, useState } from "react";
import type { StatusPayload } from "../../lib/api";
import {
  IconExternalLink,
  IconFolder,
  IconShieldAlert,
  IconTerminal,
  IconX,
} from "../../components/Icons";
import { ShellCode } from "../../components/ShellCode";
import {
  Badge,
  Button,
  CodeTag,
  TextInput,
  useToast,
} from "../../components/ui";
import type { TauriWindowChromeController } from "../../lib/tauriDesktop";
import {
  APPROVAL_HIDE_GRACE_MS,
  deriveApprovalWindowState,
  shouldAutoHideApprovalWindow,
} from "../../lib/approvalWindowState.mjs";
import { formatPath } from "../workspace/workspaceUtils";
import { useApprovalAttention } from "./useApprovalAttention";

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
  const [notesById, setNotesById] = useState<Record<string, string>>({});
  const [wakeEpoch, setWakeEpoch] = useState(0);

  const denyBtnRef = useRef<HTMLButtonElement>(null);
  const prevShownIdRef = useRef<string | null>(null);
  const prevPendingLenRef = useRef<number>(0);
  const dismissSentRef = useRef(false);

  const notifyQueueEmpty = chrome?.notifyApprovalQueueEmpty;
  const hideToTray = chrome?.hideToTray;
  const focusMainWindow = chrome?.focusMainWindow;
  const startDragging = chrome?.startDragging;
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

  // 队列切换条目时对放行按钮加 350ms 防误触保护，防止上一条刚超时消失时点击穿透误批下一条；
  // 严格仅依赖 currentId 字符串，避免轮询刷新对象引用或 selectedId 同步触发 cleanup 清掉解锁定时器导致按钮永久禁用
  useEffect(() => {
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

  // 默认聚焦「拒绝执行」按钮，防止盲按回车或空格误放行高危命令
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

  // 当本地队列因超时或远端撤单归零时，立即刷新一次全局状态以加速触发空队列自动收起
  useEffect(() => {
    if (prevPendingLenRef.current > 0 && pending.length === 0) {
      onRefreshStatusRef.current();
    }
    prevPendingLenRef.current = pending.length;
  }, [pending.length]);

  // 每次窗口从隐藏态重新唤起时，立即拉取状态并递增 wakeEpoch 重置 700ms 宽限期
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

  // 联合 statusOk / approvalsOk / 队列长度推导三态：
  // 仅当持续停留在 connected_empty 满 700ms 宽限期后才自动隐藏，断连或恢复切入均重新计时，消除双 effect 竞态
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
    if (target && target.closest("[data-no-drag], button, a, input")) {
      return;
    }
    if (e.detail === 1) {
      startDragging?.();
    }
  };

  const totalWindowMs = current
    ? Math.max(15_000, current.expiresAtMs - current.createdAtMs)
    : 120_000;
  const liveRemainingMs = current
    ? Math.max(0, current.expiresAtMs - nowMs)
    : 0;
  const remainingSec = Math.ceil(liveRemainingMs / 1000);
  const pct = current
    ? Math.max(0, Math.min(100, (liveRemainingMs / totalWindowMs) * 100))
    : 0;
  const isUrgent = current !== null && remainingSec <= 20;
  const busy = Boolean(current && decidingId === current.id);
  const currentNote = current ? (notesById[current.id] ?? "") : "";

  const badgeCls = isUrgent ? "dt-appr-bar__badge is-urgent" : "dt-appr-bar__badge";
  const timerCls = isUrgent ? "dt-appr-timer is-urgent" : "dt-appr-timer";
  const fillCls = isUrgent
    ? "dt-appr-progress__fill is-urgent"
    : "dt-appr-progress__fill";

  const sessionBadgeLabel = current
    ? current.isSubagent
      ? "子代理" +
        (current.agentRole ? " · " + current.agentRole : "") +
        " (#" +
        current.sid +
        ")"
      : "主控会话 (#" + current.sid + ")"
    : "";

  const cwdDisplay = current
    ? (current.targetLabel ? current.targetLabel + " · " : "") +
      formatPath(current.cwd)
    : "";

  return (
    <div
      className="dt-appr-window"
      data-theme={resolvedTheme}
      style={{
        height: "100%",
        display: "flex",
        flexDirection: "column",
        background: "var(--nx-surface)",
      }}
    >
      {/* 顶部 40px 拖拽栏 */}
      <header
        className="dt-appr-bar"
        data-tauri-drag-region
        onMouseDown={handleDragMouseDown}
      >
        <div className="dt-appr-bar__lead" data-tauri-drag-region>
          {isMac ? (
            <div
              className="dt-appr-bar__mac-spacer"
              data-tauri-drag-region
              aria-hidden="true"
            />
          ) : null}

          <span className={badgeCls} data-tauri-drag-region>
            <IconShieldAlert size={15} />
          </span>
          <span data-tauri-drag-region>高危命令待授权</span>

          {pending.length > 1 ? (
            <div className="dt-appr-queue" data-no-drag>
              <button
                type="button"
                className="dt-appr-queue__btn"
                disabled={resolvedIdx <= 0}
                title="上一条待授权请求"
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
                className="dt-appr-queue__btn"
                disabled={resolvedIdx >= pending.length - 1}
                title="下一条待授权请求"
                onClick={() => {
                  const nxt = pending[Math.min(pending.length - 1, resolvedIdx + 1)];
                  if (nxt) setSelectedId(nxt.id);
                }}
              >
                ›
              </button>
            </div>
          ) : null}
        </div>

        <div className="dt-appr-bar__spacer" data-tauri-drag-region />

        <div className="dt-appr-bar__controls" data-no-drag>
          {current ? (
            <span className={timerCls} title="超时未响应将自动拒绝执行">
              {remainingSec}s
            </span>
          ) : null}

          <Button
            size="xs"
            variant="ghost"
            title="唤起并聚焦 Nexus MCP 主工作台"
            onClick={() => focusMainWindow?.()}
          >
            <IconExternalLink size={13} />
            <span>主工作台</span>
          </Button>

          <button
            type="button"
            className="dt-appr-close is-danger"
            aria-label="隐藏授权窗口"
            title="隐藏至系统托盘（Esc）"
            onClick={() => hideToTray?.()}
          >
            <IconX size={14} />
          </button>
        </div>
      </header>

      {/* 2px 实时倒计时进度条 */}
      <div className="dt-appr-progress" aria-hidden="true">
        <div className={fillCls} style={{ width: String(pct) + "%" }} />
      </div>

      {/* 中部滚动区 + 底部操作栏（方案 A 单层无套盒） */}
      {current ? (
        <>
          <div className="dt-appr-body">
            {/* 第一段：1px 底细线元信息带（命中规则 CodeTag、工作目录 formatPath(current.cwd)、会话/节点标识） */}
            <div
              style={{
                padding: "10px 16px",
                borderBottom: "1px solid var(--nx-border)",
                display: "flex",
                flexDirection: "column",
                gap: 7,
                flexShrink: 0,
              }}
            >
              <div
                style={{
                  display: "flex",
                  alignItems: "center",
                  gap: 7,
                  flexWrap: "wrap",
                }}
              >
                <CodeTag title={current.reason}>{current.matchedRule}</CodeTag>
                <span
                  style={{
                    fontSize: 13,
                    color: "var(--nx-text2)",
                    lineHeight: 1.45,
                  }}
                >
                  {current.reason}
                </span>
              </div>

              {(current.hits?.length ?? 0) > 1 ? (
                <div className="dt-appr-hits">
                  {(current.hits ?? []).map((h, idx) => (
                    <CodeTag key={idx} title={h.why}>
                      <span>{h.executable + " · " + h.rule}</span>
                    </CodeTag>
                  ))}
                </div>
              ) : null}

              <div
                style={{
                  display: "flex",
                  alignItems: "center",
                  gap: 6,
                  flexWrap: "wrap",
                }}
              >
                <CodeTag title={current.cwd}>
                  <IconFolder size={12} />
                  <span
                    style={{
                      maxWidth: 270,
                      overflow: "hidden",
                      textOverflow: "ellipsis",
                      whiteSpace: "nowrap",
                    }}
                  >
                    {cwdDisplay}
                  </span>
                </CodeTag>

                <CodeTag>
                  <IconTerminal size={12} />
                  <span>{current.toolName + " · " + current.shellKind}</span>
                </CodeTag>

                <CodeTag>{current.nodeLabel || current.nodeId}</CodeTag>

                <Badge tone={current.isSubagent ? "brand" : "neutral"}>
                  {sessionBadgeLabel}
                </Badge>
              </div>
            </div>

            {/* 第二段：无框通栏命令区（底部无额外线，由第三段 1px 顶细线承接） */}
            <div
              className="dt-appr-cmd"
              style={{
                borderBottom: 0,
              }}
            >
              <ShellCode
                code={current.command}
                frameless
                copyable
                label="待确认的完整命令（敏感凭据已脱敏）"
                maxHeight={185}
              />
            </div>

            {/* 第三段：1px 顶细线可选审计备注 */}
            <div
              className="dt-appr-note nx-flex-1"
              style={{
                flex: "0 0 auto",
                borderTop: "1px solid var(--nx-border)",
              }}
            >
              <TextInput
                size="sm"
                value={currentNote}
                onChange={(val) =>
                  setNotesById((prev) => ({
                    ...prev,
                    [current.id]: val,
                  }))
                }
                placeholder="拒绝原因或审计备注（可选，拒绝时将一并回传给 AI 引导其改用安全替代方案）…"
              />
            </div>
          </div>

          {/* 底部 1px 顶细线操作栏（左拒绝、右放行组） */}
          <footer className="dt-appr-footer">
            <div className="dt-appr-footer__left">
              <Button
                ref={denyBtnRef}
                size="sm"
                variant="danger"
                disabled={busy}
                onClick={() => void handleDecide(current.id, "deny", currentNote)}
              >
                {busy ? "处理中…" : "拒绝执行"}
              </Button>
            </div>

            <div className="dt-appr-footer__actions">
              <Button
                size="sm"
                variant="tonal"
                disabled={busy || switchGuard}
                title="在当前节点与当前工作区目录 30 分钟内自动放行命中的同类规则（不会跨工作区或跨规则放行）"
                onClick={() =>
                  void handleDecide(current.id, "allow_session", currentNote)
                }
              >
                本工作区 30 分钟允许同类
              </Button>
              <Button
                size="sm"
                variant="primary"
                disabled={busy || switchGuard}
                onClick={() =>
                  void handleDecide(current.id, "allow_once", currentNote)
                }
              >
                仅允许这一次
              </Button>
            </div>
          </footer>
        </>
      ) : (
        <div className="dt-appr-empty" style={{ flexDirection: "column", gap: 10 }}>
          <span>
            {windowState === "disconnected"
              ? "与服务端连接暂时中断，正在重试同步待授权队列…"
              : windowState === "connected_empty"
                ? "当前无待授权高危命令"
                : "正在同步待授权命令队列…"}
          </span>
          {windowState === "disconnected" ? (
            <>
              {approvalsError ? (
                <span className="nx-muted" style={{ fontSize: 12 }}>
                  {approvalsError}
                </span>
              ) : null}
              <Button
                size="xs"
                variant="tonal"
                onClick={() => {
                  void refreshApprovals();
                  onRefreshStatusRef.current();
                }}
              >
                立即重试
              </Button>
            </>
          ) : null}
        </div>
      )}
    </div>
  );
}
