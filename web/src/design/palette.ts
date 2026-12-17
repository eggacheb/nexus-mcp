/**
 * 1:1 对齐 study (feat/3.0) `apps/sso/webui-admin/src/styles/_tokens.scss` 与 `_element.scss`：
 * 珠光灰底 (#f3f4f8)、极淡固定光晕、藏青墨色 (#1a2440)、低饱和雾霭品牌蓝 (#5165c2 / 深色 #93a3e8 + #5f72cf)。
 */
export const lightPalette = {
  bg: "#f3f4f8",
  surface: "#ffffff",
  surface2: "#f8f9fc",
  surface3: "#eef0f5",
  surfaceSubtle: "#f8f9fc",
  surfaceElevated: "#ffffff",
  text: "#1a2440",
  text2: "#5d6680",
  text3: "#8e95a8",
  ink: "#1a2440",
  inverse: "#ffffff",
  knob: "#ffffff",
  glass: "rgba(255, 255, 255, 0.62)",
  glassStrong: "rgba(255, 255, 255, 0.90)",
  glassSolid: "rgba(255, 255, 255, 0.96)",
  glassTile: "#ffffff",
  glassBorder: "rgba(20, 28, 56, 0.07)",
  blur: "blur(22px) saturate(160%)",
  hover: "rgba(26, 36, 64, 0.045)",
  press: "rgba(26, 36, 64, 0.08)",
  scrim: "rgba(18, 24, 44, 0.30)",
  border: "#e8eaf1",
  borderStrong: "#d7dbe6",
  borderControl: "#d7dbe6",
  borderHover: "#bfc5d6",
  navActiveBg: "#ffffff",
  navActiveShadow: "0 0 0 1px rgba(20, 28, 56, 0.07)",
  accent: "#5165c2",
  accentStrong: "#4558b4",
  accentInk: "#4558b4",
  primaryFill: "#5165c2",
  primaryFillHover: "#4558b4",
  primaryFillActive: "#3c4ea3",
  accentSoft: "#eef0fb",
  accentSoftHover: "#dde1f6",
  accentLine: "#cdd3f1",
  ring: "rgba(81, 101, 194, 0.18)",
  cyan: "#2f8f9e",
  cyanSoft: "#e6f2f4",
  danger: "#d4493f",
  dangerSoft: "#fcebe9",
  dangerSoftHover: "#f8d9d6",
  success: "#1f9d63",
  successIndicator: "#1f9d63",
  successSoft: "#e6f6ee",
  warning: "#c97f14",
  warningSoft: "#fcf2e0",
  statusSuccess: "#1f9d63",
  statusError: "#d4493f",
  statusWarning: "#c97f14",
  statusInfo: "#5165c2",
  statusNeutral: "#66708a",
  selection: "rgba(81, 101, 194, 0.16)",
  dot: "rgba(26, 36, 64, 0.10)",
  glow: "rgba(255, 255, 255, 0.85)",
  aurora1: "rgba(150, 170, 224, 0.36)",
  aurora2: "rgba(208, 213, 232, 0.60)",
  wash1: "rgba(150, 170, 224, 0.30)",
  wash2: "rgba(208, 213, 232, 0.48)",
  shadowSm: "0 1px 2px rgba(22, 30, 60, 0.05)",
  shadow: "0 1px 2px rgba(22, 30, 60, 0.04), 0 18px 40px -28px rgba(22, 30, 60, 0.20)",
  shadowLg: "0 28px 64px -28px rgba(22, 30, 60, 0.34), 0 2px 10px -2px rgba(22, 30, 60, 0.08)",
};

export type Palette = typeof lightPalette;

export const darkPalette: Palette = {
  bg: "#090c15",
  surface: "#131826",
  surface2: "#171d2c",
  surface3: "#1a2031",
  surfaceSubtle: "#171d2c",
  surfaceElevated: "#232b3e",
  text: "#eef1f8",
  text2: "#a3acc2",
  text3: "#79839e",
  ink: "#eef1f8",
  inverse: "#ffffff",
  knob: "#eef1f8",
  glass: "rgba(22, 27, 40, 0.58)",
  glassStrong: "rgba(22, 27, 40, 0.92)",
  glassSolid: "rgba(22, 27, 40, 0.96)",
  glassTile: "#131826",
  glassBorder: "rgba(255, 255, 255, 0.08)",
  blur: "blur(24px) saturate(160%)",
  hover: "rgba(255, 255, 255, 0.05)",
  press: "rgba(255, 255, 255, 0.09)",
  scrim: "rgba(0, 0, 0, 0.58)",
  border: "#222a3c",
  borderStrong: "#323b52",
  borderControl: "#323b52",
  borderHover: "#46516c",
  navActiveBg: "rgba(255, 255, 255, 0.09)",
  navActiveShadow: "none",
  accent: "#93a3e8",
  accentStrong: "#a5b3ef",
  accentInk: "#a5b3ef",
  primaryFill: "#5f72cf",
  primaryFillHover: "#6b7ed9",
  primaryFillActive: "#5567c4",
  accentSoft: "rgba(147, 163, 232, 0.16)",
  accentSoftHover: "rgba(147, 163, 232, 0.24)",
  accentLine: "rgba(147, 163, 232, 0.36)",
  ring: "rgba(147, 163, 232, 0.24)",
  cyan: "#4fb3c2",
  cyanSoft: "rgba(79, 179, 194, 0.15)",
  danger: "#f0867c",
  dangerSoft: "rgba(240, 134, 124, 0.15)",
  dangerSoftHover: "rgba(240, 134, 124, 0.24)",
  success: "#4cc68a",
  successIndicator: "#4cc68a",
  successSoft: "rgba(76, 198, 138, 0.15)",
  warning: "#e7ab55",
  warningSoft: "rgba(231, 171, 85, 0.15)",
  statusSuccess: "#4cc68a",
  statusError: "#f0867c",
  statusWarning: "#e7ab55",
  statusInfo: "#93a3e8",
  statusNeutral: "#97a1b8",
  selection: "rgba(147, 163, 232, 0.24)",
  dot: "rgba(255, 255, 255, 0.08)",
  glow: "rgba(147, 163, 232, 0.08)",
  aurora1: "rgba(62, 82, 150, 0.34)",
  aurora2: "rgba(40, 56, 98, 0.30)",
  wash1: "rgba(62, 82, 150, 0.28)",
  wash2: "rgba(40, 56, 98, 0.24)",
  shadowSm: "0 1px 2px rgba(0, 0, 0, 0.30)",
  shadow: "0 1px 2px rgba(0, 0, 0, 0.30), 0 18px 40px -28px rgba(0, 0, 0, 0.70)",
  shadowLg: "0 28px 64px -28px rgba(0, 0, 0, 0.80), 0 2px 10px -2px rgba(0, 0, 0, 0.40)",
};

export const railHues = {
  light: {
    blue: "#5165c2",
    teal: "#1f9d63",
    violet: "#2f8f9e",
    amber: "#c97f14",
    slate: "#5d6680",
    green: "#1f9d63",
    orange: "#c97f14",
    rose: "#d4493f",
  },
  dark: {
    blue: "#93a3e8",
    teal: "#4cc68a",
    violet: "#4fb3c2",
    amber: "#e7ab55",
    slate: "#a3acc2",
    green: "#4cc68a",
    orange: "#e7ab55",
    rose: "#f0867c",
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
    root.style.setProperty(`--vgo-${toKebab(k)}`, v);
  }
  for (const [k, v] of Object.entries(hues)) {
    root.style.setProperty(`--rail-${k}`, v);
  }
  root.style.setProperty("--vgo-brand-claude", resolved === "dark" ? "#eb9578" : "#d97757");
  root.style.setProperty("--vgo-brand-gemini", resolved === "dark" ? "#93a3e8" : "#5165c2");
  root.style.setProperty("--vgo-brand-chatgpt", resolved === "dark" ? "#4cc68a" : "#1f9d63");
}
