import React, {
  createContext,
  forwardRef,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { createPortal } from "react-dom";
import { IconCheck, IconChevronDown, IconCopy, IconMinus, IconPlus, IconX } from "./Icons";

/* ============================================================================
 * Shared Motion & Top-of-Stack Escape Primitives
 * ============================================================================ */

export function usePresence(open: boolean, exitMs = 140): {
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
 * Unmounts children after closing when `unmountOnExit` is true so large feeds stay lightweight.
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
    const timer = window.setTimeout(() => setMounted(false), 210);
    return () => window.clearTimeout(timer);
  }, [open, unmountOnExit]);

  if (unmountOnExit && !mounted && !open) return null;

  return (
    <div className={`vgo-collapse ${expanded ? "is-open" : ""} ${className}`.trim()}>
      <div className={`vgo-collapse__inner ${innerClassName}`.trim()}>{children}</div>
    </div>
  );
}

/* ============================================================================
 * Toast Stack (with smooth enter & leaving transitions)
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
    }, 2830);
    timersRef.current.push(tLeave, tRemove);
  }, []);

  return (
    <ToastCtx.Provider value={push}>
      {children}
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
    </ToastCtx.Provider>
  );
}

export function useToast() {
  return useContext(ToastCtx);
}

/** Legacy compatibility wrapper (study 3.0 omits colored icon blocks in headers) */
export function AccentTile({
  accent = "var(--vgo-accent)",
  children,
}: {
  accent?: string;
  children: React.ReactNode;
}) {
  return (
    <span
      className="vgo-accent-tile"
      style={{
        color: accent,
        background: `color-mix(in srgb, ${accent} 12%, var(--vgo-surface))`,
      }}
    >
      {children}
    </span>
  );
}

/**
 * study feat/3.0 clean card header (.st-card-title):
 * Pure confident typography + optional subtle meta/badge + right-aligned actions.
 */
export function CardHead({
  title,
  meta,
  badge,
  trailing,
}: {
  icon?: React.ReactNode;
  accent?: string;
  title: React.ReactNode;
  meta?: React.ReactNode;
  badge?: React.ReactNode;
  trailing?: React.ReactNode;
}) {
  return (
    <div className="st-card-title vgo-card-head">
      <h2 className="st-card-title__text vgo-card-head__title">{title}</h2>
      {meta && <span className="st-card-title__meta">{meta}</span>}
      {badge}
      {trailing && <div className="st-card-title__tail vgo-card-head__trailing">{trailing}</div>}
    </div>
  );
}

/**
 * study feat/3.0 page toolbar card (.st-page-head):
 * Exact 64px single-row height so it locks horizontally to the 64px sidebar brand row.
 */
export function PageHead({
  meta,
  actions,
  children,
  fused = false,
  className = "",
}: {
  meta?: React.ReactNode;
  actions?: React.ReactNode;
  children?: React.ReactNode;
  fused?: boolean;
  className?: string;
}) {
  return (
    <header className={`st-page-head ${fused ? "is-fused" : ""} ${className}`.trim()}>
      {children ?? (
        <>
          <div className="st-page-head__meta">{meta}</div>
          {actions && <div className="st-page-head__actions">{actions}</div>}
        </>
      )}
    </header>
  );
}

/**
 * study feat/3.0 zero-padding data table / list card (.st-table-card)
 */
export function TableCard({
  barLeft,
  barRight,
  children,
  fusedTop = false,
  className = "",
}: {
  barLeft?: React.ReactNode;
  barRight?: React.ReactNode;
  children: React.ReactNode;
  fusedTop?: boolean;
  className?: string;
}) {
  return (
    <section className={`st-table-card ${fusedTop ? "is-fused-top" : ""} ${className}`.trim()}>
      {(barLeft || barRight) && (
        <div className="st-table-card__bar">
          <div className="st-table-card__bar-left">{barLeft}</div>
          {barRight && <div className="st-table-card__bar-right">{barRight}</div>}
        </div>
      )}
      {children}
    </section>
  );
}

/**
 * study feat/3.0 unified metric strip (.st-stat-strip)
 */
export function StatStrip({
  children,
  className = "",
}: {
  children: React.ReactNode;
  className?: string;
}) {
  return <section className={`st-stat-strip ${className}`.trim()}>{children}</section>;
}

export function StatItem({
  label,
  value,
  unit,
  note,
  tone = "default",
  liveDot = false,
  onClick,
}: {
  label: string;
  value: React.ReactNode;
  unit?: string;
  note?: React.ReactNode;
  tone?: "default" | "primary" | "success" | "warning" | "danger";
  liveDot?: boolean;
  onClick?: () => void;
}) {
  const toneCls = tone === "default" ? "" : `is-${tone}`;
  const content = (
    <>
      <span className="st-stat__label">{label}</span>
      <strong className="st-stat__value">
        {value}
        {unit && <small>{unit}</small>}
      </strong>
      {note !== undefined && (
        <span className={`st-stat__note ${liveDot ? "is-live" : ""}`.trim()}>{note}</span>
      )}
    </>
  );

  if (onClick) {
    return (
      <button
        type="button"
        className={`st-stat is-interactive ${toneCls}`.trim()}
        onClick={onClick}
      >
        {content}
      </button>
    );
  }
  return <div className={`st-stat ${toneCls}`.trim()}>{content}</div>;
}

/**
 * study feat/3.0 key-value list (.st-kv-list & .st-kv-row)
 */
export function KvList({
  children,
  className = "",
}: {
  children: React.ReactNode;
  className?: string;
}) {
  return <div className={`st-kv-list ${className}`.trim()}>{children}</div>;
}

export function KvRow({
  label,
  children,
  actions,
}: {
  label: React.ReactNode;
  children: React.ReactNode;
  actions?: React.ReactNode;
}) {
  return (
    <div className="st-kv-row">
      <span className="st-kv-k">{label}</span>
      <div className="st-kv-v">{children}</div>
      {actions && <div className="st-kv-act">{actions}</div>}
    </div>
  );
}

/**
 * study feat/3.0 setting row (.st-setting-row)
 */
export function SettingRow({
  title,
  desc,
  children,
}: {
  title: React.ReactNode;
  desc?: React.ReactNode;
  children: React.ReactNode;
}) {
  return (
    <div className="st-setting-row">
      <div className="st-setting-row__info">
        <div className="st-setting-row__title">{title}</div>
        {desc && <div className="st-setting-row__desc">{desc}</div>}
      </div>
      <div className="st-setting-row__ctrl">{children}</div>
    </div>
  );
}

/**
 * study feat/3.0 inline machine identifier / path tag (.st-code-tag)
 */
export function CodeTag({
  children,
  title,
  onClick,
  className = "",
}: {
  children: React.ReactNode;
  title?: string;
  onClick?: () => void;
  className?: string;
}) {
  const [flash, setFlash] = useState(false);
  const timerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (timerRef.current) window.clearTimeout(timerRef.current);
    };
  }, []);

  if (onClick) {
    return (
      <button
        type="button"
        title={title}
        onClick={() => {
          onClick();
          setFlash(true);
          if (timerRef.current) window.clearTimeout(timerRef.current);
          timerRef.current = window.setTimeout(() => setFlash(false), 900);
        }}
        className={`st-code-tag is-clickable ${flash ? "is-copied" : ""} ${className}`.trim()}
      >
        {children}
      </button>
    );
  }
  return (
    <span title={title} className={`st-code-tag ${className}`.trim()}>
      {children}
    </span>
  );
}

export function StatusIndicator({
  tone,
  label,
}: {
  tone: "success" | "warning" | "error" | "neutral";
  label: string;
}) {
  const dotColor =
    tone === "success"
      ? "var(--vgo-status-success)"
      : tone === "warning"
        ? "var(--vgo-status-warning)"
        : tone === "error"
          ? "var(--vgo-status-error)"
          : "var(--vgo-status-neutral)";
  const textColor =
    tone === "warning"
      ? "var(--vgo-warning)"
      : tone === "error"
        ? "var(--vgo-danger)"
        : tone === "neutral"
          ? "var(--vgo-text3)"
          : "var(--vgo-text2)";
  return (
    <span className="vgo-status" style={{ color: textColor }}>
      <span
        className="vgo-status__dot"
        style={{
          background: dotColor,
          boxShadow:
            tone === "neutral"
              ? "none"
              : `0 0 0 3px color-mix(in srgb, ${dotColor} 18%, transparent)`,
        }}
      />
      {label}
    </span>
  );
}

export function Badge({
  children,
  tone = "neutral",
}: {
  children: React.ReactNode;
  tone?: "neutral" | "brand" | "success" | "warning" | "danger";
}) {
  return (
    <span className={tone === "neutral" ? "win-chip" : `win-chip win-chip--${tone}`}>
      {children}
    </span>
  );
}

export function BrandBadge({ name }: { name?: string }) {
  if (!name) return null;
  const lower = name.toLowerCase();
  const style: React.CSSProperties = lower.includes("claude")
    ? {
        color: "var(--vgo-brand-claude)",
        background: "color-mix(in srgb, var(--vgo-brand-claude) 14%, transparent)",
      }
    : lower.includes("gemini")
      ? {
          color: "var(--vgo-brand-gemini)",
          background: "color-mix(in srgb, var(--vgo-brand-gemini) 14%, transparent)",
        }
      : {};
  return (
    <span className="win-chip" style={style}>
      {name}
    </span>
  );
}

export const Button = forwardRef<
  HTMLButtonElement,
  React.ButtonHTMLAttributes<HTMLButtonElement> & {
    variant?: "primary" | "tonal" | "standard" | "danger" | "ghost";
    size?: "xs" | "sm" | "md";
  }
>(function Button(
  { children, variant = "standard", size = "md", className = "", type = "button", ...rest },
  ref
) {
  const vCls = variant === "standard" ? "" : `vgo-btn--${variant}`;
  const sCls = size === "sm" ? "vgo-btn--sm" : size === "xs" ? "vgo-btn--xs" : "";
  return (
    <button
      ref={ref}
      type={type}
      {...rest}
      className={`vgo-btn ${vCls} ${sCls} ${className}`.trim()}
    >
      {children}
    </button>
  );
});

export function Card({
  children,
  tile = false,
  noPad = false,
  className = "",
}: {
  children: React.ReactNode;
  tile?: boolean;
  noPad?: boolean;
  className?: string;
}) {
  return (
    <section
      className={`app-card ${tile ? "app-card--tile" : ""} ${noPad ? "app-card--nopad" : ""} ${className}`.trim()}
    >
      {children}
    </section>
  );
}

export function Switch({
  checked,
  onChange,
  disabled,
  busy = false,
  label,
}: {
  checked: boolean;
  onChange: (next: boolean) => void;
  disabled?: boolean;
  busy?: boolean;
  label?: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-busy={busy || undefined}
      aria-label={label}
      disabled={disabled || busy}
      className={`vgo-switch ${checked ? "is-on" : ""} ${busy ? "is-busy" : ""}`.trim()}
      onClick={() => onChange(!checked)}
    />
  );
}

export function Segmented<T extends string>({
  value,
  options,
  onChange,
  disabled = false,
  fullWidth = false,
  size = "md",
}: {
  value: T;
  options: { value: T; label: string; icon?: React.ReactNode }[];
  onChange: (next: T) => void;
  disabled?: boolean;
  fullWidth?: boolean;
  size?: "sm" | "md";
}) {
  const rootRef = useRef<HTMLDivElement>(null);
  const itemRefs = useRef<Map<T, HTMLButtonElement>>(new Map());
  const [thumb, setThumb] = useState<{ x: number; w: number; visible: boolean }>({
    x: 0,
    w: 0,
    visible: false,
  });
  const [ready, setReady] = useState(false);

  const measureThumb = useCallback(() => {
    const activeBtn = itemRefs.current.get(value);
    if (!activeBtn) {
      setThumb((prev) => (prev.visible ? { ...prev, visible: false } : prev));
      return;
    }
    const nextX = activeBtn.offsetLeft;
    const nextW = activeBtn.offsetWidth;
    setThumb((prev) =>
      prev.x === nextX && prev.w === nextW && prev.visible
        ? prev
        : { x: nextX, w: nextW, visible: nextW > 0 }
    );
  }, [value]);

  useLayoutEffect(() => {
    measureThumb();
    if (!ready) {
      const raf = window.requestAnimationFrame(() => setReady(true));
      return () => window.cancelAnimationFrame(raf);
    }
  }, [measureThumb, options, ready]);

  useEffect(() => {
    const root = rootRef.current;
    if (!root || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => measureThumb());
    ro.observe(root);
    for (const btn of itemRefs.current.values()) {
      ro.observe(btn);
    }
    return () => ro.disconnect();
  }, [measureThumb, options]);

  const activeIdx = Math.max(
    0,
    options.findIndex((opt) => opt.value === value)
  );

  const moveSelection = (nextIdx: number) => {
    if (disabled || options.length === 0) return;
    const wrapped = ((nextIdx % options.length) + options.length) % options.length;
    const target = options[wrapped];
    if (!target) return;
    if (target.value !== value) onChange(target.value);
    itemRefs.current.get(target.value)?.focus();
  };

  return (
    <div
      ref={rootRef}
      role="radiogroup"
      data-ready={ready ? "true" : "false"}
      className={`vgo-segmented ${fullWidth ? "vgo-segmented--full" : ""} ${size === "sm" ? "vgo-segmented--sm" : ""}`.trim()}
    >
      <span
        aria-hidden="true"
        className="vgo-segmented__thumb"
        style={{
          width: `${thumb.w}px`,
          transform: `translate3d(${thumb.x}px, 0, 0)`,
          opacity: thumb.visible ? 1 : 0,
        }}
      />
      {options.map((opt, idx) => {
        const isActive = value === opt.value;
        const tabIndex = isActive || (idx === 0 && activeIdx === -1) ? 0 : -1;
        return (
          <button
            key={opt.value}
            ref={(el) => {
              if (el) itemRefs.current.set(opt.value, el);
              else itemRefs.current.delete(opt.value);
            }}
            type="button"
            role="radio"
            tabIndex={disabled ? -1 : tabIndex}
            aria-checked={isActive}
            disabled={disabled}
            className={`vgo-segmented__item ${isActive ? "is-active" : ""}`.trim()}
            onClick={() => {
              if (!disabled && opt.value !== value) onChange(opt.value);
            }}
            onKeyDown={(e) => {
              if (e.key === "ArrowRight" || e.key === "ArrowDown") {
                e.preventDefault();
                moveSelection(idx + 1);
              } else if (e.key === "ArrowLeft" || e.key === "ArrowUp") {
                e.preventDefault();
                moveSelection(idx - 1);
              } else if (e.key === "Home") {
                e.preventDefault();
                moveSelection(0);
              } else if (e.key === "End") {
                e.preventDefault();
                moveSelection(options.length - 1);
              }
            }}
          >
            {opt.icon}
            <span>{opt.label}</span>
          </button>
        );
      })}
    </div>
  );
}

export function Select({
  value,
  options,
  onChange,
  placeholder = "请选择",
  disabled = false,
  size = "md",
  minWidth,
}: {
  value: string;
  options: { value: string; label: string; hint?: string }[];
  onChange: (next: string) => void;
  placeholder?: string;
  disabled?: boolean;
  size?: "sm" | "md";
  minWidth?: number;
}) {
  const [open, setOpen] = useState(false);
  const [highlightIdx, setHighlightIdx] = useState<number>(-1);
  const [coords, setCoords] = useState<{
    top?: number;
    bottom?: number;
    left?: number;
    right?: number;
    minWidth: number;
    openUp: boolean;
  } | null>(null);

  const rootRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const optionRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const selectedIdx = options.findIndex((opt) => opt.value === value);
  const selected = selectedIdx >= 0 ? options[selectedIdx] : undefined;

  const { mounted, state } = usePresence(open, 120);

  const updatePosition = useCallback(() => {
    const trigger = triggerRef.current;
    if (!trigger || typeof window === "undefined") return;
    const rect = trigger.getBoundingClientRect();
    const alignEnd = rect.left + rect.width / 2 > window.innerWidth / 2;
    const spaceBelow = window.innerHeight - rect.bottom;
    const openUp = spaceBelow < 230 && rect.top > spaceBelow;
    setCoords({
      top: openUp ? undefined : Math.round(rect.bottom + 6),
      bottom: openUp ? Math.round(window.innerHeight - rect.top + 6) : undefined,
      left: alignEnd ? undefined : Math.max(8, Math.round(rect.left)),
      right: alignEnd ? Math.max(8, Math.round(window.innerWidth - rect.right)) : undefined,
      minWidth: Math.round(rect.width),
      openUp,
    });
  }, []);

  useEscapeLayer(open, () => {
    setOpen(false);
    triggerRef.current?.focus();
  });

  useLayoutEffect(() => {
    if (!open) return;
    updatePosition();
    setHighlightIdx(selectedIdx >= 0 ? selectedIdx : 0);
  }, [open, selectedIdx, updatePosition]);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target;
      if (!(target instanceof Node)) return;
      if (rootRef.current?.contains(target)) return;
      if (menuRef.current?.contains(target)) return;
      setOpen(false);
    };
    const onViewportChange = () => updatePosition();
    const onBlur = () => setOpen(false);

    document.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("scroll", onViewportChange, true);
    window.addEventListener("resize", onViewportChange);
    window.addEventListener("blur", onBlur);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("scroll", onViewportChange, true);
      window.removeEventListener("resize", onViewportChange);
      window.removeEventListener("blur", onBlur);
    };
  }, [open, updatePosition]);

  useEffect(() => {
    if (!open || highlightIdx < 0) return;
    optionRefs.current[highlightIdx]?.scrollIntoView({ block: "nearest" });
  }, [open, highlightIdx]);

  const handleToggle = () => {
    if (disabled) return;
    if (!open) updatePosition();
    setOpen((prev) => !prev);
  };

  const handleTriggerKeyDown = (e: React.KeyboardEvent<HTMLButtonElement>) => {
    if (disabled || options.length === 0) return;
    if (!open) {
      if (e.key === "ArrowDown" || e.key === "ArrowUp" || e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        updatePosition();
        setOpen(true);
      }
      return;
    }
    if (e.key === "ArrowDown") {
      e.preventDefault();
      setHighlightIdx((prev) => (prev + 1) % options.length);
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      setHighlightIdx((prev) => (prev - 1 + options.length) % options.length);
    } else if (e.key === "Home") {
      e.preventDefault();
      setHighlightIdx(0);
    } else if (e.key === "End") {
      e.preventDefault();
      setHighlightIdx(options.length - 1);
    } else if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      const picked = options[highlightIdx >= 0 ? highlightIdx : 0];
      if (picked) {
        onChange(picked.value);
        setOpen(false);
      }
    } else if (e.key === "Tab") {
      setOpen(false);
    }
  };

  return (
    <div
      ref={rootRef}
      className={`vgo-dropdown ${open ? "is-open" : ""}`.trim()}
      style={minWidth ? { minWidth } : undefined}
    >
      <button
        ref={triggerRef}
        type="button"
        disabled={disabled}
        aria-haspopup="listbox"
        aria-expanded={open}
        className={`vgo-dropdown__trigger ${size === "sm" ? "vgo-dropdown__trigger--sm" : ""} ${open ? "is-open" : ""}`.trim()}
        onClick={handleToggle}
        onKeyDown={handleTriggerKeyDown}
      >
        <span className={`vgo-dropdown__value ${selected ? "" : "is-placeholder"}`.trim()}>
          {selected ? selected.label : placeholder}
        </span>
        <span className={`vgo-dropdown__chevron ${open ? "is-open" : ""}`.trim()}>
          <IconChevronDown size={15} />
        </span>
      </button>

      {mounted &&
        coords &&
        typeof document !== "undefined" &&
        createPortal(
          <div
            ref={menuRef}
            role="listbox"
            data-state={state}
            className={`vgo-dropdown__menu is-portal ${coords.openUp ? "is-up" : ""}`.trim()}
            style={{
              top: coords.top,
              bottom: coords.bottom,
              left: coords.left,
              right: coords.right,
              minWidth: coords.minWidth,
            }}
          >
            {options.map((opt, idx) => {
              const active = opt.value === value;
              const highlighted = idx === highlightIdx;
              return (
                <button
                  key={opt.value}
                  ref={(el) => {
                    optionRefs.current[idx] = el;
                  }}
                  type="button"
                  role="option"
                  tabIndex={-1}
                  aria-selected={active}
                  className={`vgo-dropdown__item ${active ? "is-selected" : ""} ${highlighted ? "is-highlighted" : ""}`.trim()}
                  onMouseEnter={() => setHighlightIdx(idx)}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => {
                    onChange(opt.value);
                    setOpen(false);
                    triggerRef.current?.focus();
                  }}
                >
                  <span className="vgo-dropdown__item-text">
                    <span>{opt.label}</span>
                    {opt.hint && <span className="vgo-dropdown__hint">{opt.hint}</span>}
                  </span>
                  {active && (
                    <span className="vgo-dropdown__check">
                      <IconCheck size={15} />
                    </span>
                  )}
                </button>
              );
            })}
          </div>,
          document.body
        )}
    </div>
  );
}

export interface TextInputProps {
  value: string;
  onChange: (next: string) => void;
  placeholder?: string;
  mono?: boolean;
  disabled?: boolean;
  autoFocus?: boolean;
  selectOnFocus?: boolean;
  id?: string;
  name?: string;
  prefix?: React.ReactNode;
  suffix?: React.ReactNode;
  size?: "sm" | "md";
  onKeyDown?: React.KeyboardEventHandler<HTMLInputElement>;
  className?: string;
}

export const TextInput = forwardRef<HTMLInputElement, TextInputProps>(function TextInput(
  {
    value,
    onChange,
    placeholder,
    mono = false,
    disabled = false,
    autoFocus = false,
    selectOnFocus = false,
    id,
    name,
    prefix,
    suffix,
    size = "md",
    onKeyDown,
    className = "",
  },
  forwardedRef
) {
  const innerRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (!autoFocus || disabled) return;
    const raf = window.requestAnimationFrame(() => {
      const el = innerRef.current;
      if (!el) return;
      el.focus({ preventScroll: true });
      if (selectOnFocus) el.select();
    });
    return () => window.cancelAnimationFrame(raf);
  }, [autoFocus, disabled, selectOnFocus]);

  return (
    <div
      className={`vgo-input-wrap ${size === "sm" ? "vgo-input-wrap--sm" : ""} ${disabled ? "is-disabled" : ""} ${className}`.trim()}
    >
      {prefix && <span className="vgo-input-affix">{prefix}</span>}
      <input
        ref={(el) => {
          innerRef.current = el;
          if (typeof forwardedRef === "function") forwardedRef(el);
          else if (forwardedRef) forwardedRef.current = el;
        }}
        id={id}
        name={name}
        type="text"
        className={`vgo-input-field ${mono ? "is-mono" : ""}`.trim()}
        value={value}
        disabled={disabled}
        placeholder={placeholder}
        onChange={(e) => onChange(e.target.value)}
        onKeyDown={onKeyDown}
      />
      {suffix && <span className="vgo-input-affix">{suffix}</span>}
    </div>
  );
});

export function NumberStepper({
  value,
  onChange,
  step = 1000,
  min = 0,
  max = 600000,
  unit,
  disabled = false,
}: {
  value: number;
  onChange: (next: number) => void;
  step?: number;
  min?: number;
  max?: number;
  unit?: string;
  disabled?: boolean;
}) {
  const [draft, setDraft] = useState(String(value));
  useEffect(() => {
    setDraft(String(value));
  }, [value]);

  const clamp = (n: number) => Math.min(max, Math.max(min, n));
  const commit = (raw: string) => {
    const parsed = Number(raw.trim());
    if (!Number.isFinite(parsed) || raw.trim() === "") {
      setDraft(String(value));
      return;
    }
    const next = clamp(Math.round(parsed));
    setDraft(String(next));
    if (next !== value) onChange(next);
  };

  return (
    <div className="vgo-stepper">
      <button
        type="button"
        className="vgo-stepper__btn"
        disabled={disabled || value <= min}
        aria-label="减少"
        onClick={() => onChange(clamp(value - step))}
      >
        <IconMinus size={14} />
      </button>
      <input
        type="text"
        inputMode="numeric"
        className="vgo-stepper__input"
        value={draft}
        disabled={disabled}
        onChange={(e) => {
          if (/^\d*$/.test(e.target.value)) setDraft(e.target.value);
        }}
        onBlur={() => commit(draft)}
        onKeyDown={(e) => {
          if (e.key === "Enter" && !e.nativeEvent.isComposing) commit(draft);
          if (e.key === "ArrowUp") {
            e.preventDefault();
            onChange(clamp(value + step));
          }
          if (e.key === "ArrowDown") {
            e.preventDefault();
            onChange(clamp(value - step));
          }
        }}
      />
      {unit && <span className="vgo-stepper__unit">{unit}</span>}
      <button
        type="button"
        className="vgo-stepper__btn"
        disabled={disabled || value >= max}
        aria-label="增加"
        onClick={() => onChange(clamp(value + step))}
      >
        <IconPlus size={14} />
      </button>
    </div>
  );
}

export function EmptyState({
  icon,
  title,
  desc,
  action,
}: {
  icon?: React.ReactNode;
  title: string;
  desc?: string;
  action?: React.ReactNode;
}) {
  return (
    <div className="vgo-empty">
      {icon && <div className="app-empty-orb">{icon}</div>}
      <div className="vgo-empty__title">{title}</div>
      {desc && <div className="vgo-empty__desc">{desc}</div>}
      {action && <div className="vgo-empty__action">{action}</div>}
    </div>
  );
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

export function Modal({
  open,
  title,
  onClose,
  children,
  footer,
  width = 520,
}: {
  open: boolean;
  title: string;
  onClose: () => void;
  children: React.ReactNode;
  footer?: React.ReactNode;
  width?: number;
}) {
  const { mounted, state } = usePresence(open, 140);
  const mouseDownOnBackdropRef = useRef(false);
  const prevFocusRef = useRef<HTMLElement | null>(null);
  const dialogRef = useRef<HTMLDivElement>(null);

  useEscapeLayer(open, onClose);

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

  if (!mounted) return null;

  return (
    <div
      data-state={state}
      className="vgo-modal-backdrop"
      onMouseDown={(e) => {
        mouseDownOnBackdropRef.current = e.target === e.currentTarget;
      }}
      onClick={(e) => {
        const endedOnBackdrop = e.target === e.currentTarget;
        if (mouseDownOnBackdropRef.current && endedOnBackdrop) {
          onClose();
        }
        mouseDownOnBackdropRef.current = false;
      }}
    >
      <div
        ref={dialogRef}
        data-state={state}
        className="app-dialog"
        style={{ maxWidth: width }}
        role="dialog"
        aria-modal="true"
      >
        <div className="app-dialog__header">
          <h3 className="app-dialog__title">{title}</h3>
          <button
            type="button"
            className="app-dialog__close"
            aria-label="关闭"
            onClick={onClose}
          >
            <IconX size={16} />
          </button>
        </div>
        <div className="app-dialog__body">{children}</div>
        {footer && <div className="app-dialog__footer">{footer}</div>}
      </div>
    </div>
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
