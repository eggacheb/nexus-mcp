/**
 * Nexus MCP — Auri Minimalist Design System Palette (aligned with sso/mobile)
 * - Light: Pure white canvas (#FFFFFF) + borderless shadowless matte islands (#F8F8F8)
 *   + warm obsidian ink (#17151A) + alpha-derived secondary/muted grays.
 * - Dark: Deep obsidian canvas (#0B0B0D) + borderless matte charcoal islands (#141518)
 *   + crisp chalk white (#F5F5F7).
 * - Cyan (#0891B2 / #22D3EE) is strictly a delicate accent for interactive text,
 *   fine focus hairlines, copy confirmations, and tiny live dots.
 */
export const lightPalette = {
  bg: "#ffffff",
  surface: "#f8f8f8",
  surface2: "#f4f4f6",
  surface3: "#f1f1f3",
  surfaceSubtle: "#f8f8f8",
  surfaceElevated: "#ffffff",
  text: "#17151a",
  text2: "rgba(23, 21, 26, 0.62)",
  text3: "rgba(23, 21, 26, 0.44)",
  ink: "#17151a",
  inverse: "#ffffff",
  knob: "#ffffff",
  glass: "#ffffff",
  glassStrong: "#ffffff",
  glassSolid: "#ffffff",
  glassTile: "#f8f8f8",
  glassBorder: "rgba(23, 21, 26, 0.07)",
  blur: "none",
  hover: "rgba(23, 21, 26, 0.036)",
  press: "rgba(23, 21, 26, 0.068)",
  scrim: "rgba(23, 21, 26, 0.34)",
  border: "rgba(23, 21, 26, 0.07)",
  borderStrong: "rgba(23, 21, 26, 0.14)",
  borderControl: "rgba(23, 21, 26, 0.10)",
  borderHover: "rgba(23, 21, 26, 0.22)",
  navActiveBg: "#ffffff",
  navActiveShadow: "0 1px 2px rgba(23, 21, 26, 0.04)",
  accent: "#17151a",
  accentStrong: "#0b0a0d",
  accentInk: "#17151a",
  primaryFill: "#17151a",
  primaryFillHover: "#2a2730",
  primaryFillActive: "#0e0d10",
  accentSoft: "rgba(23, 21, 26, 0.055)",
  accentSoftHover: "rgba(23, 21, 26, 0.095)",
  accentLine: "rgba(23, 21, 26, 0.16)",
  ring: "rgba(6, 182, 212, 0.34)",
  cyan: "#0891b2",
  cyanBright: "#06b6d4",
  cyanSoft: "rgba(6, 182, 212, 0.08)",
  cyanBorder: "rgba(6, 182, 212, 0.34)",
  danger: "#dc2626",
  dangerSoft: "rgba(220, 38, 38, 0.07)",
  dangerSoftHover: "rgba(220, 38, 38, 0.13)",
  success: "#15803d",
  successIndicator: "#15803d",
  successSoft: "rgba(21, 128, 61, 0.08)",
  warning: "#b45309",
  warningSoft: "rgba(180, 83, 9, 0.08)",
  statusSuccess: "#15803d",
  statusError: "#dc2626",
  statusWarning: "#b45309",
  statusInfo: "#06b6d4",
  statusNeutral: "rgba(23, 21, 26, 0.34)",
  selection: "rgba(6, 182, 212, 0.16)",
  dot: "rgba(23, 21, 26, 0.12)",
  glow: "transparent",
  aurora1: "transparent",
  aurora2: "transparent",
  wash1: "transparent",
  wash2: "transparent",
  shadowSm: "0 1px 2px rgba(23, 21, 26, 0.04)",
  shadow: "none",
  shadowLg: "0 18px 48px rgba(23, 21, 26, 0.12)",
};

export type Palette = typeof lightPalette;

export const darkPalette: Palette = {
  bg: "#0b0b0d",
  surface: "#141518",
  surface2: "#1b1c20",
  surface3: "#22242a",
  surfaceSubtle: "#141518",
  surfaceElevated: "#1b1c20",
  text: "#f5f5f7",
  text2: "rgba(245, 245, 247, 0.58)",
  text3: "rgba(245, 245, 247, 0.38)",
  ink: "#f5f5f7",
  inverse: "#0b0b0d",
  knob: "#f5f5f7",
  glass: "#141518",
  glassStrong: "#1b1c20",
  glassSolid: "#141518",
  glassTile: "#141518",
  glassBorder: "rgba(255, 255, 255, 0.07)",
  blur: "none",
  hover: "rgba(255, 255, 255, 0.042)",
  press: "rgba(255, 255, 255, 0.075)",
  scrim: "rgba(0, 0, 0, 0.68)",
  border: "rgba(255, 255, 255, 0.07)",
  borderStrong: "rgba(255, 255, 255, 0.14)",
  borderControl: "rgba(255, 255, 255, 0.11)",
  borderHover: "rgba(255, 255, 255, 0.22)",
  navActiveBg: "#1e2026",
  navActiveShadow: "none",
  accent: "#f5f5f7",
  accentStrong: "#ffffff",
  accentInk: "#f5f5f7",
  primaryFill: "#f5f5f7",
  primaryFillHover: "#ffffff",
  primaryFillActive: "#e2e2e7",
  accentSoft: "rgba(255, 255, 255, 0.07)",
  accentSoftHover: "rgba(255, 255, 255, 0.115)",
  accentLine: "rgba(255, 255, 255, 0.18)",
  ring: "rgba(34, 211, 238, 0.34)",
  cyan: "#22d3ee",
  cyanBright: "#67e8f9",
  cyanSoft: "rgba(34, 211, 238, 0.10)",
  cyanBorder: "rgba(34, 211, 238, 0.32)",
  danger: "#f87171",
  dangerSoft: "rgba(248, 113, 113, 0.10)",
  dangerSoftHover: "rgba(248, 113, 113, 0.18)",
  success: "#4ade80",
  successIndicator: "#4ade80",
  successSoft: "rgba(74, 222, 128, 0.10)",
  warning: "#fbbf24",
  warningSoft: "rgba(251, 191, 36, 0.10)",
  statusSuccess: "#4ade80",
  statusError: "#f87171",
  statusWarning: "#fbbf24",
  statusInfo: "#22d3ee",
  statusNeutral: "rgba(245, 245, 247, 0.32)",
  selection: "rgba(34, 211, 238, 0.20)",
  dot: "rgba(255, 255, 255, 0.10)",
  glow: "transparent",
  aurora1: "transparent",
  aurora2: "transparent",
  wash1: "transparent",
  wash2: "transparent",
  shadowSm: "none",
  shadow: "none",
  shadowLg: "0 22px 54px rgba(0, 0, 0, 0.56)",
};

export const railHues = {
  light: {
    blue: "#17151a",
    teal: "#0891b2",
    violet: "rgba(23, 21, 26, 0.62)",
    amber: "#b45309",
    slate: "rgba(23, 21, 26, 0.62)",
    green: "#15803d",
    orange: "#b45309",
    rose: "#dc2626",
  },
  dark: {
    blue: "#f5f5f7",
    teal: "#22d3ee",
    violet: "rgba(245, 245, 247, 0.58)",
    amber: "#fbbf24",
    slate: "rgba(245, 245, 247, 0.58)",
    green: "#4ade80",
    orange: "#fbbf24",
    rose: "#f87171",
  },
};

function toKebab(key: string): string {
  return key.replace(/([a-z0-9])([A-Z])/g, "$1-$2").toLowerCase();
}

export function applyPaletteToRoot(resolved: "light" | "dark"): void {
  const palette = resolved === "dark" ? darkPalette : lightPalette;
  const hues = resolved === "dark" ? railHues.dark : railHues.light;
  const root = document.documentElement;
  root.setAttribute("data-theme", resolved);
  root.style.colorScheme = resolved;
  for (const [k, v] of Object.entries(palette)) {
    root.style.setProperty(`--nx-${toKebab(k)}`, v);
  }
  for (const [k, v] of Object.entries(hues)) {
    root.style.setProperty(`--rail-${k}`, v);
  }
  root.style.setProperty("--nx-brand-claude", resolved === "dark" ? "rgba(245, 245, 247, 0.68)" : "rgba(23, 21, 26, 0.68)");
  root.style.setProperty("--nx-brand-gemini", resolved === "dark" ? "#f5f5f7" : "#17151a");
  root.style.setProperty("--nx-brand-chatgpt", resolved === "dark" ? "rgba(245, 245, 247, 0.68)" : "rgba(23, 21, 26, 0.68)");
}
