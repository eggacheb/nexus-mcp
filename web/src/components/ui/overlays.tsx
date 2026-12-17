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
import { IconCheck, IconCopy, IconX } from "../Icons";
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
    <div className={`vgo-collapse ${expanded ? "is-open" : ""} ${className}`.trim()}>
      <div className={`vgo-collapse__inner ${innerClassName}`.trim()}>{children}</div>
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
      className={`vgo-tab-stage ${className}`.trim()}
    >
      {children}
    </div>
  );
}

/**
 * Keep-alive tab stage for preserve-mounted panels (Settings nodes/access/advanced).
 * Re-triggers directional glide animation cleanly each time `active` becomes true.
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
  const panelRef = useRef<HTMLDivElement>(null);
  const wasActiveRef = useRef(active);

  useLayoutEffect(() => {
    if (active && !wasActiveRef.current && panelRef.current) {
      const el = panelRef.current;
      el.classList.remove("vgo-tab-stage");
      void el.offsetWidth;
      el.classList.add("vgo-tab-stage");
    }
    wasActiveRef.current = active;
  }, [active]);

  return (
    <div
      ref={panelRef}
      data-tab-dir={dir}
      aria-hidden={!active || undefined}
      className={`vgo-tab-stage ${className}`.trim()}
      style={active ? undefined : { display: "none" }}
    >
      {children}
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
    <div className="vgo-toast-stack" aria-live="polite">
      {items.map((item) => (
        <div
          key={item.id}
          className={`vgo-toast ${item.leaving ? "is-leaving" : ""}`.trim()}
        >
          <span
            className="vgo-status__dot"
            style={{
              background:
                item.tone === "error"
                  ? "var(--vgo-status-error)"
                  : item.tone === "success"
                    ? "var(--vgo-status-success)"
                    : "var(--vgo-status-info)",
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
      className={`vgo-copy-btn ${copied ? "is-copied" : ""} ${className}`.trim()}
      onClick={handleCopy}
    >
      <span className="vgo-copy-btn__stack">
        <span className="vgo-copy-btn__sizer" aria-hidden="true">
          <IconCopy size={14} />
          <span>{label.length >= copiedLabel.length ? label : copiedLabel}</span>
        </span>
        <span className="vgo-copy-btn__live">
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
  onEscape,
  headerExtra,
  hideCloseButton = false,
  zIndex,
  className = "",
}: {
  open: boolean;
  title: React.ReactNode;
  onClose: () => void;
  children: React.ReactNode;
  footer?: React.ReactNode;
  width?: number;
  closeOnBackdrop?: boolean;
  onEscape?: () => void;
  headerExtra?: React.ReactNode;
  hideCloseButton?: boolean;
  zIndex?: number;
  className?: string;
}) {
  const { mounted, state } = usePresence(open, 150);
  const mouseDownOnBackdropRef = useRef(false);
  const prevFocusRef = useRef<HTMLElement | null>(null);
  const dialogRef = useRef<HTMLDivElement>(null);

  useEscapeLayer(open, onEscape ?? onClose);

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
      className="vgo-modal-backdrop"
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
        className={`app-dialog ${className}`.trim()}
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
