import React, { useEffect, useRef, useState } from "react";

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
  return <div className={`st-kv-list ${className}`.trim()}>{children}</div >;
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
      : lower.includes("chatgpt") || lower.includes("openai")
        ? {
            color: "var(--vgo-brand-chatgpt)",
            background: "color-mix(in srgb, var(--vgo-brand-chatgpt) 14%, transparent)",
          }
        : {};
  return (
    <span className="win-chip" style={style}>
      {name}
    </span>
  );
}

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
