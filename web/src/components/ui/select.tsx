import React, { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { IconCheck, IconChevronDown } from "../Icons";
import { useEscapeLayer, usePresence } from "./overlays";

export interface SelectOption {
  value: string;
  label: string;
  hint?: string;
}

export interface SelectProps {
  value: string;
  options: SelectOption[];
  onChange: (next: string) => void;
  placeholder?: string;
  disabled?: boolean;
  size?: "sm" | "md";
  minWidth?: number;
}

export function Select({
  value,
  options,
  onChange,
  placeholder = "请选择",
  disabled = false,
  size = "md",
  minWidth,
}: SelectProps) {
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

  const { mounted, state } = usePresence(open, 130);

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
