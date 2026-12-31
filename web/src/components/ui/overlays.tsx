import React, {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { createPortal } from "react-dom";
import { IconCheck, IconCopy, IconHelpCircle, IconX } from "../Icons";
import { Button } from "./controls";

/* ============================================================================
 * Shared Motion, Directional Tab Stage & Top-of-Stack Escape Primitives
 * ============================================================================ */

export function usePresence(open: boolean, exitMs = 150): {
  mounted: boolean;
  state: "open" | "closing";
} {
  const [mounted, setMounted] = useState(open);
  if (open && !mounted) {
    setMounted(true);
  }
  useEffect(() => {
    if (open) {
      setMounted(true);
      return;
    }
    if (!mounted) return;
    const timer = window.setTimeout(() => setMounted(false), exitMs);
    return () => window.clearTimeout(timer);
  }, [open, mounted, exitMs]);

  return { mounted: open || mounted, state: open ? "open" : "closing" };
}

let nextEscapeLayerId = 1;
const escapeLayerStack: Array<{ id: number; onEscape: () => void }> = [];
let escapeListenerBound = false;

function ensureGlobalEscapeListener() {
  if (escapeListenerBound || typeof window === "undefined") return;
  escapeListenerBound = true;
  window.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      if (e.isComposing || e.keyCode === 229) return;
      if (e.key !== "Escape" || escapeLayerStack.length === 0) return;
      const top = escapeLayerStack[escapeLayerStack.length - 1];
      if (!top) return;
      e.preventDefault();
      e.stopPropagation();
      top.onEscape();
    },
    true
  );
}

export function useEscapeLayer(active: boolean, onEscape: () => void): void {
  const cbRef = useRef(onEscape);
  cbRef.current = onEscape;

  useEffect(() => {
    if (!active) return;
    ensureGlobalEscapeListener();
    const id = nextEscapeLayerId++;
    const entry = { id, onEscape: () => cbRef.current() };
    escapeLayerStack.push(entry);
    return () => {
      const idx = escapeLayerStack.findIndex((item) => item.id === id);
      if (idx !== -1) escapeLayerStack.splice(idx, 1);
    };
  }, [active]);
}

/**
 * Zero-measurement smooth Grid 0fr <-> 1fr collapsible container.
 */
export function Collapse({
  open,
  unmountOnExit = true,
  className = "",
  innerClassName = "",
  children,
}: {
  open: boolean;
  unmountOnExit?: boolean;
  className?: string;
  innerClassName?: string;
  children: React.ReactNode;
}) {
  const [mounted, setMounted] = useState(open);
  const [expanded, setExpanded] = useState(open);

  useEffect(() => {
    if (open) {
      setMounted(true);
      let raf2 = 0;
      const raf1 = window.requestAnimationFrame(() => {
        raf2 = window.requestAnimationFrame(() => setExpanded(true));
      });
      return () => {
        window.cancelAnimationFrame(raf1);
        if (raf2) window.cancelAnimationFrame(raf2);
      };
    }
    setExpanded(false);
    if (!unmountOnExit) return;
    const timer = window.setTimeout(() => setMounted(false), 240);
    return () => window.clearTimeout(timer);
  }, [open, unmountOnExit]);

  if (unmountOnExit && !mounted && !open) return null;

  return (
    <div className={`nx-collapse ${expanded ? "is-open" : ""} ${className}`.trim()}>
      <div className={`nx-collapse__inner ${innerClassName}`.trim()}>{children}</div>
    </div>
  );
}

export type TabMotionDir = "forward" | "backward" | "initial";

export function useTabDirection<T extends string>(
  activeKey: T,
  order: readonly T[]
): TabMotionDir {
  const prevRef = useRef<{ key: T; dir: TabMotionDir }>({
    key: activeKey,
    dir: "initial",
  });

  if (prevRef.current.key !== activeKey) {
    const prevIdx = order.indexOf(prevRef.current.key);
    const nextIdx = order.indexOf(activeKey);
    const dir: TabMotionDir =
      prevIdx !== -1 && nextIdx !== -1 && prevIdx !== nextIdx
        ? nextIdx > prevIdx
          ? "forward"
          : "backward"
        : "initial";
    prevRef.current = { key: activeKey, dir };
  }

  return prevRef.current.dir;
}

/**
 * Directional tab stage for conditional tab views (Inspector tools/jobs/logs, modal tabs).
 */
export function TabStage<T extends string>({
  activeKey,
  order,
  className = "",
  children,
}: {
  activeKey: T;
  order: readonly T[];
  className?: string;
  children: React.ReactNode;
}) {
  const dir = useTabDirection(activeKey, order);
  return (
    <div
      key={activeKey}
      data-tab-dir={dir}
      className={`nx-tab-stage ${className}`.trim()}
    >
      {children}
    </div>
  );
}

const FrozenTabSlot = React.memo(
  function FrozenTabSlot({
    children,
  }: {
    active: boolean;
    children: React.ReactNode;
  }) {
    return <>{children}</>;
  },
  (prev, next) =>
    (!prev.active && !next.active) ||
    (prev.active === next.active && prev.children === next.children)
);

interface TabSlideContextValue {
  current: string;
  exiting: string | null;
  dir: TabMotionDir;
}

const TabSlideContext = createContext<TabSlideContextValue | null>(null);

/**
 * True side-by-side GPU horizontal slide deck for keep-alive tabs (Settings).
 * - Outgoing and incoming pages sit side-by-side separated by a crisp 24px gap
 *   on a single composited track (`translate3d` only, opacity 1) — zero overlap,
 *   zero double-exposure text ghosting, zero 1-frame flash.
 * - Hidden/exiting panels are frozen via FrozenTabSlot (0ms React work).
 */
export function TabSlideViewport<T extends string>({
  activeKey,
  order,
  gap = 24,
  duration = 340,
  className = "",
  children,
}: {
  activeKey: T;
  order: readonly T[];
  gap?: number;
  duration?: number;
  className?: string;
  children: React.ReactNode;
}) {
  const viewportRef = useRef<HTMLDivElement>(null);
  const trackRef = useRef<HTMLDivElement>(null);
  const animRef = useRef<Animation | null>(null);

  const [state, setState] = useState<{
    current: T;
    exiting: T | null;
    dir: TabMotionDir;
    seq: number;
  }>({
    current: activeKey,
    exiting: null,
    dir: "initial",
    seq: 0,
  });

  if (state.current !== activeKey) {
    const prevIdx = order.indexOf(state.current);
    const nextIdx = order.indexOf(activeKey);
    const dir: TabMotionDir =
      prevIdx !== -1 && nextIdx !== -1 && nextIdx < prevIdx ? "backward" : "forward";
    setState({
      current: activeKey,
      exiting: state.current,
      dir,
      seq: state.seq + 1,
    });
  }

  useEffect(() => {
    return () => {
      animRef.current?.cancel();
      animRef.current = null;
    };
  }, []);

  useLayoutEffect(() => {
    if (state.seq === 0 || !state.exiting) return;
    const viewport = viewportRef.current;
    const track = trackRef.current;
    const reduced =
      typeof window !== "undefined" &&
      window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;

    animRef.current?.cancel();
    animRef.current = null;

    if (!viewport || !track || typeof track.animate !== "function" || reduced) {
      setState((prev) => (prev.seq === state.seq ? { ...prev, exiting: null } : prev));
      return;
    }

    const width = viewport.getBoundingClientRect().width;
    if (width <= 0) {
      setState((prev) => (prev.seq === state.seq ? { ...prev, exiting: null } : prev));
      return;
    }

    const offsetPx = width + gap;
    const startX = state.dir === "backward" ? -offsetPx : offsetPx;
    const activeSeq = state.seq;

    const anim = track.animate(
      [
        { transform: `translate3d(${startX}px, 0, 0)` },
        { transform: "translate3d(0px, 0, 0)" },
      ],
      {
        duration,
        easing: "cubic-bezier(0.22, 1, 0.36, 1)",
        fill: "none",
      }
    );
    animRef.current = anim;

    anim.onfinish = () => {
      if (animRef.current !== anim) return;
      animRef.current = null;
      setState((prev) => (prev.seq === activeSeq ? { ...prev, exiting: null } : prev));
    };
    anim.oncancel = () => {
      if (animRef.current === anim) {
        animRef.current = null;
      }
    };
  }, [state.seq, state.exiting, state.dir, gap, duration]);

  const ctxValue = React.useMemo<TabSlideContextValue>(
    () => ({ current: state.current, exiting: state.exiting, dir: state.dir }),
    [state.current, state.exiting, state.dir]
  );

  return (
    <div
      ref={viewportRef}
      className={`nx-tab-viewport ${state.exiting ? "is-sliding" : ""} ${className}`.trim()}
      style={{ ["--nx-slide-gap" as string]: `${gap}px` }}
    >
      <div ref={trackRef} className="nx-tab-track">
        <TabSlideContext.Provider value={ctxValue}>{children}</TabSlideContext.Provider>
      </div>
    </div>
  );
}

export function TabSlidePanel({
  tabKey,
  className = "",
  children,
}: {
  tabKey: string;
  className?: string;
  children: React.ReactNode;
}) {
  const ctx = useContext(TabSlideContext);
  const active = ctx ? ctx.current === tabKey : true;
  const exiting = Boolean(ctx && ctx.exiting === tabKey && !active);
  const exitSide = exiting ? (ctx?.dir === "backward" ? "right" : "left") : null;
  const isVisible = active || exiting;

  return (
    <div
      data-tab-state={active ? "active" : exiting ? "exiting" : "hidden"}
      aria-hidden={!active || undefined}
      className={`nx-keepalive-panel ${exitSide === "left" ? "is-exiting-left" : ""} ${exitSide === "right" ? "is-exiting-right" : ""} ${className}`.trim()}
      style={isVisible ? undefined : { display: "none" }}
    >
      <FrozenTabSlot active={active}>{children}</FrozenTabSlot>
    </div>
  );
}

/**
 * Legacy single-panel keep-alive wrapper retained for backward compatibility.
 */
export function TabKeepAlivePanel({
  active,
  dir = "initial",
  className = "",
  children,
}: {
  active: boolean;
  dir?: TabMotionDir;
  className?: string;
  children: React.ReactNode;
}) {
  return (
    <div
      data-tab-dir={dir}
      data-tab-state={active ? "active" : "hidden"}
      aria-hidden={!active || undefined}
      className={`nx-keepalive-panel ${className}`.trim()}
      style={active ? undefined : { display: "none" }}
    >
      <FrozenTabSlot active={active}>{children}</FrozenTabSlot>
    </div>
  );
}

/* ============================================================================
 * Toast Stack (Portaled to document.body)
 * ============================================================================ */

interface ToastItem {
  id: number;
  text: string;
  tone: "info" | "success" | "error";
  leaving?: boolean;
}

const ToastCtx = createContext<(text: string, tone?: ToastItem["tone"]) => void>(() => {});

export function ToastProvider({ children }: { children: React.ReactNode }) {
  const [items, setItems] = useState<ToastItem[]>([]);
  const timersRef = useRef<number[]>([]);

  useEffect(() => {
    return () => {
      for (const t of timersRef.current) window.clearTimeout(t);
    };
  }, []);

  const push = useCallback((text: string, tone: ToastItem["tone"] = "info") => {
    const id = Date.now() + Math.random();
    setItems((prev) => [...prev.slice(-3), { id, text, tone, leaving: false }]);
    const tLeave = window.setTimeout(() => {
      setItems((prev) =>
        prev.map((item) => (item.id === id ? { ...item, leaving: true } : item))
      );
    }, 2650);
    const tRemove = window.setTimeout(() => {
      setItems((prev) => prev.filter((item) => item.id !== id));
    }, 2850);
    timersRef.current.push(tLeave, tRemove);
  }, []);

  const toastNode = (
    <div className="nx-toast-stack" aria-live="polite">
      {items.map((item) => (
        <div
          key={item.id}
          className={`nx-toast ${item.tone === "error" ? "is-error" : ""} ${item.leaving ? "is-leaving" : ""}`.trim()}
        >
          <span
            className="nx-status__dot"
            style={{
              background:
                item.tone === "error"
                  ? "#ffffff"
                  : "var(--nx-cyan-bright, #06b6d4)",
            }}
          />
          <span>{item.text}</span>
        </div>
      ))}
    </div>
  );

  return (
    <ToastCtx.Provider value={push}>
      {children}
      {typeof document !== "undefined" ? createPortal(toastNode, document.body) : toastNode}
    </ToastCtx.Provider>
  );
}

export function useToast() {
  return useContext(ToastCtx);
}

export function CopyButton({
  text,
  label = "复制",
  copiedLabel = "已复制",
  variant = "standard",
  size = "sm",
  disabled = false,
  quiet = false,
  className = "",
}: {
  text: string;
  label?: string;
  copiedLabel?: string;
  variant?: "standard" | "tonal" | "ghost";
  size?: "xs" | "sm";
  disabled?: boolean;
  quiet?: boolean;
  className?: string;
}) {
  const toast = useToast();
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (timerRef.current) window.clearTimeout(timerRef.current);
    };
  }, []);

  const handleCopy = async () => {
    if (!text) return;
    try {
      await navigator.clipboard.writeText(text);
      setCopied(true);
      if (!quiet) toast("已复制到剪贴板", "success");
      if (timerRef.current) window.clearTimeout(timerRef.current);
      timerRef.current = window.setTimeout(() => setCopied(false), 1500);
    } catch {
      toast("复制失败，请手动复制", "error");
    }
  };

  return (
    <Button
      size={size}
      variant={variant}
      disabled={disabled || !text}
      className={`nx-copy-btn ${copied ? "is-copied" : ""} ${className}`.trim()}
      onClick={handleCopy}
    >
      <span className="nx-copy-btn__stack">
        <span className="nx-copy-btn__sizer" aria-hidden="true">
          <IconCopy size={14} />
          <span>{label.length >= copiedLabel.length ? label : copiedLabel}</span>
        </span>
        <span className="nx-copy-btn__live">
          {copied ? <IconCheck size={14} /> : <IconCopy size={14} />}
          <span>{copied ? copiedLabel : label}</span>
        </span>
      </span>
    </Button>
  );
}

/**
 * Portaled Modal dialog rendered at `document.body` so ancestor transforms/animations
 * never hijack `position: fixed` or clip tall dialogs against sub-containers.
 */
export function Modal({
  open,
  title,
  onClose,
  children,
  footer,
  width = 520,
  closeOnBackdrop = true,
  closeOnEscape = true,
  onEscape,
  headerExtra,
  hideCloseButton = false,
  zIndex,
  instant = false,
  className = "",
}: {
  open: boolean;
  title: React.ReactNode;
  onClose: () => void;
  children: React.ReactNode;
  footer?: React.ReactNode;
  width?: number;
  closeOnBackdrop?: boolean;
  closeOnEscape?: boolean;
  onEscape?: () => void;
  headerExtra?: React.ReactNode;
  hideCloseButton?: boolean;
  zIndex?: number;
  instant?: boolean;
  className?: string;
}) {
  const presence = usePresence(open, instant ? 0 : 150);
  const mounted = instant ? open : presence.mounted;
  const state = instant ? (open ? "open" : "closing") : presence.state;
  const mouseDownOnBackdropRef = useRef(false);
  const prevFocusRef = useRef<HTMLElement | null>(null);
  const dialogRef = useRef<HTMLDivElement>(null);

  useEscapeLayer(open && closeOnEscape, onEscape ?? onClose);

  useEffect(() => {
    if (open) {
      prevFocusRef.current =
        document.activeElement instanceof HTMLElement ? document.activeElement : null;
      return;
    }
    const prev = prevFocusRef.current;
    if (prev && prev.isConnected) {
      prevFocusRef.current = null;
      window.requestAnimationFrame(() => {
        if (prev.isConnected) prev.focus({ preventScroll: true });
      });
    }
  }, [open]);

  if (!mounted || typeof document === "undefined") return null;

  return createPortal(
    <div
      data-state={state}
      className={instant ? "nx-modal-backdrop is-instant" : "nx-modal-backdrop"}
      style={zIndex !== undefined ? { zIndex } : undefined}
      onMouseDown={(e) => {
        mouseDownOnBackdropRef.current = e.target === e.currentTarget;
      }}
      onClick={(e) => {
        const endedOnBackdrop = e.target === e.currentTarget;
        if (closeOnBackdrop && mouseDownOnBackdropRef.current && endedOnBackdrop) {
          onClose();
        }
        mouseDownOnBackdropRef.current = false;
      }}
    >
      <div
        ref={dialogRef}
        data-state={state}
        className={`app-dialog ${instant ? 'is-instant' : ''} ${className}`.trim()}
        style={{ maxWidth: width }}
        role="dialog"
        aria-modal="true"
      >
        <div className="app-dialog__header">
          <h3 className="app-dialog__title">{title}</h3>
          <div className="nx-row" style={{ gap: 8 }}>
            {headerExtra}
            {!hideCloseButton && (
              <button
                type="button"
                className="app-dialog__close"
                aria-label="关闭"
                onClick={onClose}
              >
                <IconX size={16} />
              </button>
            )}
          </div>
        </div>
        <div className="app-dialog__body">{children}</div>
        {footer && <div className="app-dialog__footer">{footer}</div>}
      </div>
    </div>,
    document.body
  );
}

export function ConfirmDialog({
  open,
  title,
  message,
  confirmLabel = "确认",
  cancelLabel = "取消",
  danger = false,
  onConfirm,
  onCancel,
}: {
  open: boolean;
  title: string;
  message: string;
  confirmLabel?: string;
  cancelLabel?: string;
  danger?: boolean;
  onConfirm: () => void;
  onCancel: () => void;
}) {
  const confirmBtnRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (!open) return;
    const raf = window.requestAnimationFrame(() => {
      confirmBtnRef.current?.focus({ preventScroll: true });
    });
    return () => window.cancelAnimationFrame(raf);
  }, [open]);

  return (
    <Modal
      open={open}
      title={title}
      width={440}
      onClose={onCancel}
      footer={
        <>
          <Button size="sm" onClick={onCancel}>
            {cancelLabel}
          </Button>
          <Button
            ref={confirmBtnRef}
            size="sm"
            variant={danger ? "danger" : "primary"}
            onClick={onConfirm}
          >
            {confirmLabel}
          </Button>
        </>
      }
    >
      <p className="app-dialog__message">{message}</p>
    </Modal>
  );
}

/**
 * Progressive-disclosure monochrome popover tip (? icon beside a setting label).
 * Keeps the page spotless at rest; hover, focus, or click reveals structured guidance.
 */
export function InfoTip({
  label,
  summary,
  items,
  children,
}: {
  label: string;
  summary?: string;
  items?: ReadonlyArray<{ label: string; desc: string }>;
  children?: React.ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const [pinned, setPinned] = useState(false);
  const { mounted, state } = usePresence(open, 140);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const popoverRef = useRef<HTMLDivElement>(null);
  const openTimerRef = useRef<number | null>(null);
  const closeTimerRef = useRef<number | null>(null);
  const [pos, setPos] = useState<{ top: number; left: number; upward: boolean }>({
    top: -9999,
    left: -9999,
    upward: false,
  });

  const clearTimers = useCallback(() => {
    if (openTimerRef.current) {
      window.clearTimeout(openTimerRef.current);
      openTimerRef.current = null;
    }
    if (closeTimerRef.current) {
      window.clearTimeout(closeTimerRef.current);
      closeTimerRef.current = null;
    }
  }, []);

  const closeAll = useCallback(() => {
    clearTimers();
    setPinned(false);
    setOpen(false);
  }, [clearTimers]);

  useEscapeLayer(open, closeAll);

  useEffect(() => clearTimers, [clearTimers]);

  const updatePos = useCallback(() => {
    const btn = triggerRef.current;
    const pop = popoverRef.current;
    if (!btn || !pop) return;
    const rect = btn.getBoundingClientRect();
    const popRect = pop.getBoundingClientRect();
    const popW = popRect.width || 300;
    const popH = popRect.height || 120;
    const gap = 8;
    const spaceBelow = window.innerHeight - rect.bottom;
    const upward = spaceBelow < popH + gap + 12 && rect.top > popH + gap + 12;
    const top = upward ? rect.top - popH - gap : rect.bottom + gap;
    const idealLeft = rect.left - 12;
    const left = Math.max(12, Math.min(idealLeft, window.innerWidth - popW - 12));
    setPos({ top, left, upward });
  }, []);

  useLayoutEffect(() => {
    if (!mounted) return;
    updatePos();
    const onReflow = () => updatePos();
    window.addEventListener("resize", onReflow);
    window.addEventListener("scroll", onReflow, true);
    return () => {
      window.removeEventListener("resize", onReflow);
      window.removeEventListener("scroll", onReflow, true);
    };
  }, [mounted, updatePos]);

  useEffect(() => {
    if (!open) return;
    const onDocDown = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (triggerRef.current?.contains(target) || popoverRef.current?.contains(target)) {
        return;
      }
      closeAll();
    };
    document.addEventListener("mousedown", onDocDown, true);
    return () => document.removeEventListener("mousedown", onDocDown, true);
  }, [open, closeAll]);

  const handleEnter = () => {
    if (closeTimerRef.current) {
      window.clearTimeout(closeTimerRef.current);
      closeTimerRef.current = null;
    }
    if (open) return;
    openTimerRef.current = window.setTimeout(() => {
      openTimerRef.current = null;
      setOpen(true);
    }, 80);
  };

  const handleLeave = () => {
    if (openTimerRef.current) {
      window.clearTimeout(openTimerRef.current);
      openTimerRef.current = null;
    }
    if (pinned) return;
    closeTimerRef.current = window.setTimeout(() => {
      closeTimerRef.current = null;
      setOpen(false);
    }, 150);
  };

  return (
    <>
      <button
        ref={triggerRef}
        type="button"
        className={`nx-infotip__trigger ${open ? "is-open" : ""}`.trim()}
        aria-label={`${label}说明`}
        aria-expanded={open}
        onMouseEnter={handleEnter}
        onMouseLeave={handleLeave}
        onFocus={() => setOpen(true)}
        onBlur={(e) => {
          if (pinned) return;
          const next = e.relatedTarget as Node | null;
          if (next && popoverRef.current?.contains(next)) return;
          setOpen(false);
        }}
        onClick={(e) => {
          e.stopPropagation();
          clearTimers();
          if (pinned) {
            setPinned(false);
            setOpen(false);
          } else {
            setPinned(true);
            setOpen(true);
          }
        }}
      >
        <IconHelpCircle size={14} />
      </button>

      {mounted &&
        typeof document !== "undefined" &&
        createPortal(
          <div
            ref={popoverRef}
            role="tooltip"
            data-state={state}
            className={`nx-infotip__popover ${pos.upward ? "is-up" : ""}`.trim()}
            style={{ top: pos.top, left: pos.left }}
            onMouseEnter={handleEnter}
            onMouseLeave={handleLeave}
          >
            {summary && <div className="nx-infotip__summary">{summary}</div>}
            {items && items.length > 0 && (
              <dl className={`nx-infotip__list ${summary ? "has-summary" : ""}`.trim()}>
                {items.map((item) => (
                  <div key={item.label} className="nx-infotip__row">
                    <dt className="nx-infotip__key">{item.label}</dt>
                    <dd className="nx-infotip__desc">{item.desc}</dd>
                  </div>
                ))}
              </dl>
            )}
            {children}
          </div>,
          document.body
        )}
    </>
  );
}
