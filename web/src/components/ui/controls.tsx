import React, {
  forwardRef,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { IconMinus, IconPlus } from "../Icons";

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
  const vCls = variant === "standard" ? "" : `nx-btn--${variant}`;
  const sCls = size === "sm" ? "nx-btn--sm" : size === "xs" ? "nx-btn--xs" : "";
  return (
    <button
      ref={ref}
      type={type}
      {...rest}
      className={`nx-btn ${vCls} ${sCls} ${className}`.trim()}
    >
      {children}
    </button>
  );
});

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
      className={`nx-switch ${checked ? "is-on" : ""} ${busy ? "is-busy" : ""}`.trim()}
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
  equalWidth = false,
  size = "md",
}: {
  value: T;
  options: { value: T; label: string; icon?: React.ReactNode }[];
  onChange: (next: T) => void;
  disabled?: boolean;
  fullWidth?: boolean;
  equalWidth?: boolean;
  size?: "sm" | "md";
}) {
  const rootRef = useRef<HTMLDivElement>(null);
  const itemRefs = useRef<Map<T, HTMLButtonElement>>(new Map());
  const initializedRef = useRef(false);
  const wasHiddenRef = useRef(false);
  const prevValueRef = useRef<T>(value);
  const [thumb, setThumb] = useState<{
    x: number;
    w: number;
    visible: boolean;
    animate: boolean;
  }>({
    x: 0,
    w: 0,
    visible: false,
    animate: false,
  });

  const optionsKey = options.map((o) => `${o.value}\0${o.label}`).join("\n");

  const measureThumb = useCallback(
    (allowAnimate: boolean) => {
      const root = rootRef.current;
      const activeBtn = itemRefs.current.get(value);
      if (!root || !activeBtn) {
        setThumb((prev) => (prev.visible ? { ...prev, visible: false, animate: false } : prev));
        return;
      }
      const rootRect = root.getBoundingClientRect();
      const btnRect = activeBtn.getBoundingClientRect();
      // Ignore hidden subtrees (e.g. display: none kept-alive tabs) so the thumb never resets to x=0
      if (rootRect.width <= 0 || btnRect.width <= 0) {
        wasHiddenRef.current = true;
        return;
      }
      const nextX = btnRect.left - rootRect.left;
      const nextW = btnRect.width;
      const shouldAnimate =
        allowAnimate && initializedRef.current && !wasHiddenRef.current;
      initializedRef.current = true;
      wasHiddenRef.current = false;
      setThumb((prev) => {
        if (
          Math.abs(prev.x - nextX) < 0.15 &&
          Math.abs(prev.w - nextW) < 0.15 &&
          prev.visible &&
          prev.animate === shouldAnimate
        ) {
          return prev;
        }
        return { x: nextX, w: nextW, visible: true, animate: shouldAnimate };
      });
    },
    [value]
  );

  useLayoutEffect(() => {
    const valueChanged = prevValueRef.current !== value;
    prevValueRef.current = value;
    measureThumb(valueChanged);
  }, [value, optionsKey, measureThumb]);

  useEffect(() => {
    const root = rootRef.current;
    if (!root || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => measureThumb(false));
    ro.observe(root);
    for (const btn of itemRefs.current.values()) {
      ro.observe(btn);
    }
    return () => ro.disconnect();
  }, [measureThumb, optionsKey]);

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
      data-ready={thumb.animate && thumb.visible ? "true" : "false"}
      className={`nx-segmented ${fullWidth ? "nx-segmented--full" : ""} ${equalWidth ? "nx-segmented--equal" : ""} ${size === "sm" ? "nx-segmented--sm" : ""}`.trim()}
    >
      <span
        aria-hidden="true"
        className="nx-segmented__thumb"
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
            className={`nx-segmented__item ${isActive ? "is-active" : ""}`.trim()}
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
  onBlur?: React.FocusEventHandler<HTMLInputElement>;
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
    onBlur,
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
      className={`nx-input-wrap ${size === "sm" ? "nx-input-wrap--sm" : ""} ${disabled ? "is-disabled" : ""} ${className}`.trim()}
    >
      {prefix && <span className="nx-input-affix">{prefix}</span>}
      <input
        ref={(el) => {
          innerRef.current = el;
          if (typeof forwardedRef === "function") forwardedRef(el);
          else if (forwardedRef) forwardedRef.current = el;
        }}
        id={id}
        name={name}
        type="text"
        className={`nx-input-field ${mono ? "is-mono" : ""}`.trim()}
        value={value}
        disabled={disabled}
        placeholder={placeholder}
        onChange={(e) => onChange(e.target.value)}
        onKeyDown={onKeyDown}
        onBlur={onBlur}
      />
      {suffix && <span className="nx-input-affix">{suffix}</span>}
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
    <div className="nx-stepper">
      <button
        type="button"
        className="nx-stepper__btn"
        disabled={disabled || value <= min}
        aria-label="减少"
        onClick={() => onChange(clamp(value - step))}
      >
        <IconMinus size={14} />
      </button>
      <input
        type="text"
        inputMode="numeric"
        className="nx-stepper__input"
        value={draft}
        disabled={disabled}
        onChange={(e) => {
          const raw = e.target.value;
          if (!/^\d*$/.test(raw)) return;
          setDraft(raw);
          if (raw !== "") {
            const parsed = Number(raw);
            if (Number.isFinite(parsed) && parsed >= min && parsed <= max && parsed !== value) {
              onChange(Math.round(parsed));
            }
          }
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
      {unit && <span className="nx-stepper__unit">{unit}</span>}
      <button
        type="button"
        className="nx-stepper__btn"
        disabled={disabled || value >= max}
        aria-label="增加"
        onClick={() => onChange(clamp(value + step))}
      >
        <IconPlus size={14} />
      </button>
    </div>
  );
}
