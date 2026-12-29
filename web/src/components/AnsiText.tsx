import React, { useMemo } from "react";

interface AnsiStyleState {
  bold: boolean;
  dim: boolean;
  italic: boolean;
  underline: boolean;
  strike: boolean;
  fgClass: string | null;
  fgColor: string | null;
  bgClass: string | null;
  bgColor: string | null;
}

export interface AnsiSegment {
  text: string;
  className: string;
  style?: React.CSSProperties;
}

const EMPTY_STYLE: AnsiStyleState = {
  bold: false,
  dim: false,
  italic: false,
  underline: false,
  strike: false,
  fgClass: null,
  fgColor: null,
  bgClass: null,
  bgColor: null,
};

const FG_STANDARD: Record<number, string> = {
  30: "ansi-fg-black",
  31: "ansi-fg-red",
  32: "ansi-fg-green",
  33: "ansi-fg-yellow",
  34: "ansi-fg-blue",
  35: "ansi-fg-magenta",
  36: "ansi-fg-cyan",
  37: "ansi-fg-white",
  90: "ansi-fg-bright-black",
  91: "ansi-fg-bright-red",
  92: "ansi-fg-bright-green",
  93: "ansi-fg-bright-yellow",
  94: "ansi-fg-bright-blue",
  95: "ansi-fg-bright-magenta",
  96: "ansi-fg-bright-cyan",
  97: "ansi-fg-bright-white",
};

const BG_STANDARD: Record<number, string> = {
  40: "ansi-bg-black",
  41: "ansi-bg-red",
  42: "ansi-bg-green",
  43: "ansi-bg-yellow",
  44: "ansi-bg-blue",
  45: "ansi-bg-magenta",
  46: "ansi-bg-cyan",
  47: "ansi-bg-white",
  100: "ansi-bg-bright-black",
  101: "ansi-bg-bright-red",
  102: "ansi-bg-bright-green",
  103: "ansi-bg-bright-yellow",
  104: "ansi-bg-bright-blue",
  105: "ansi-bg-bright-magenta",
  106: "ansi-bg-bright-cyan",
  107: "ansi-bg-bright-white",
};

const PALETTE_16_FG = [
  "ansi-fg-black",
  "ansi-fg-red",
  "ansi-fg-green",
  "ansi-fg-yellow",
  "ansi-fg-blue",
  "ansi-fg-magenta",
  "ansi-fg-cyan",
  "ansi-fg-white",
  "ansi-fg-bright-black",
  "ansi-fg-bright-red",
  "ansi-fg-bright-green",
  "ansi-fg-bright-yellow",
  "ansi-fg-bright-blue",
  "ansi-fg-bright-magenta",
  "ansi-fg-bright-cyan",
  "ansi-fg-bright-white",
];

const PALETTE_16_BG = [
  "ansi-bg-black",
  "ansi-bg-red",
  "ansi-bg-green",
  "ansi-bg-yellow",
  "ansi-bg-blue",
  "ansi-bg-magenta",
  "ansi-bg-cyan",
  "ansi-bg-white",
  "ansi-bg-bright-black",
  "ansi-bg-bright-red",
  "ansi-bg-bright-green",
  "ansi-bg-bright-yellow",
  "ansi-bg-bright-blue",
  "ansi-bg-bright-magenta",
  "ansi-bg-bright-cyan",
  "ansi-bg-bright-white",
];

function ansi256ToCssColor(index: number): string {
  const n = Math.max(0, Math.min(255, index));
  if (n >= 232) {
    const level = 8 + (n - 232) * 10;
    return `rgb(${level}, ${level}, ${level})`;
  }
  const c = n - 16;
  const rIdx = Math.floor(c / 36);
  const gIdx = Math.floor((c % 36) / 6);
  const bIdx = c % 6;
  const step = (v: number) => (v === 0 ? 0 : 55 + v * 40);
  return `rgb(${step(rIdx)}, ${step(gIdx)}, ${step(bIdx)})`;
}

function clampByte(n: number): number {
  if (!Number.isFinite(n)) return 0;
  return Math.max(0, Math.min(255, Math.round(n)));
}

function applySgrCodes(state: AnsiStyleState, rawParams: string): AnsiStyleState {
  const parts = rawParams.length === 0 ? [0] : rawParams.split(";").map((p) => (p === "" ? 0 : Number(p)));
  const next: AnsiStyleState = { ...state };

  for (let i = 0; i < parts.length; i++) {
    const code = parts[i];
    if (!Number.isFinite(code)) continue;

    if (code === 0) {
      Object.assign(next, EMPTY_STYLE);
    } else if (code === 1) {
      next.bold = true;
    } else if (code === 2) {
      next.dim = true;
    } else if (code === 3) {
      next.italic = true;
    } else if (code === 4) {
      next.underline = true;
    } else if (code === 9) {
      next.strike = true;
    } else if (code === 22) {
      next.bold = false;
      next.dim = false;
    } else if (code === 23) {
      next.italic = false;
    } else if (code === 24) {
      next.underline = false;
    } else if (code === 29) {
      next.strike = false;
    } else if (code === 39) {
      next.fgClass = null;
      next.fgColor = null;
    } else if (code === 49) {
      next.bgClass = null;
      next.bgColor = null;
    } else if (code in FG_STANDARD) {
      next.fgClass = FG_STANDARD[code];
      next.fgColor = null;
    } else if (code in BG_STANDARD) {
      next.bgClass = BG_STANDARD[code];
      next.bgColor = null;
    } else if (code === 38 || code === 48) {
      const isFg = code === 38;
      const mode = parts[i + 1];
      if (mode === 5 && i + 2 < parts.length) {
        const idx = parts[i + 2];
        if (idx >= 0 && idx < 16) {
          if (isFg) {
            next.fgClass = PALETTE_16_FG[idx];
            next.fgColor = null;
          } else {
            next.bgClass = PALETTE_16_BG[idx];
            next.bgColor = null;
          }
        } else if (idx >= 16 && idx <= 255) {
          const css = ansi256ToCssColor(idx);
          if (isFg) {
            next.fgClass = null;
            next.fgColor = css;
          } else {
            next.bgClass = null;
            next.bgColor = css;
          }
        }
        i += 2;
      } else if (mode === 2 && i + 4 < parts.length) {
        const css = `rgb(${clampByte(parts[i + 2])}, ${clampByte(parts[i + 3])}, ${clampByte(parts[i + 4])})`;
        if (isFg) {
          next.fgClass = null;
          next.fgColor = css;
        } else {
          next.bgClass = null;
          next.bgColor = css;
        }
        i += 4;
      }
    }
  }

  return next;
}

function buildSegmentMeta(state: AnsiStyleState): { className: string; style?: React.CSSProperties } {
  const classes: string[] = [];
  if (state.bold) classes.push("ansi-bold");
  if (state.dim) classes.push("ansi-dim");
  if (state.italic) classes.push("ansi-italic");
  if (state.underline) classes.push("ansi-underline");
  if (state.strike) classes.push("ansi-strike");
  if (state.fgClass) classes.push(state.fgClass);
  if (state.bgClass) classes.push(state.bgClass);

  let style: React.CSSProperties | undefined;
  if (state.fgColor || state.bgColor) {
    style = {};
    if (state.fgColor) style.color = state.fgColor;
    if (state.bgColor) style.backgroundColor = state.bgColor;
  }

  return { className: classes.join(" "), style };
}

// 匹配 OSC、非 SGR 的 CSI 控制序列（如光标移动 [1A / 擦行 [2K / 隐藏光标 [?25l）与单字节 ESC 序列
// eslint-disable-next-line no-control-regex
const NON_SGR_CONTROL_RE = /\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-9;?]*[A-LN-Za-z]|\x1b[@-Z\\-_]|[\x07\x08]/g;
// eslint-disable-next-line no-control-regex
const SGR_RE = /\x1b\[([0-9;]*)m/g;
// eslint-disable-next-line no-control-regex
const ANY_ANSI_RE = /\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-9;?]*[A-Za-z]|\x1b[@-Z\\-_]|[\x07\x08]/g;

function normalizeTerminalControl(input: string): string {
  // 1. 清除非色彩控制序列（光标移动、擦行、OSC 标题等），避免显示为 ▯[1A▯[2K
  const stripped = input.replace(NON_SGR_CONTROL_RE, "");
  // 2. 统一换行并处理行内 \r 进度条覆写
  const lines = stripped.replace(/\r\n/g, "\n").split("\n").map((line) => {
    const crIdx = line.lastIndexOf("\r");
    return crIdx >= 0 ? line.slice(crIdx + 1) : line;
  });
  // 3. 折叠因擦行序列残留的连续多余空行（最多保留 1 个空行）
  return lines.join("\n").replace(/^\n+/, "").replace(/\n{3,}/g, "\n\n");
}

export function hasAnsi(input: string): boolean {
  return Boolean(input) && input.includes("\x1b");
}

export function stripAnsi(input: string): string {
  if (!input) return "";
  return normalizeTerminalControl(input).replace(ANY_ANSI_RE, "");
}

function parseAnsiSegments(input: string): AnsiSegment[] {
  const cleaned = normalizeTerminalControl(input);
  if (!cleaned.includes("\x1b")) {
    return [{ text: cleaned, className: "" }];
  }

  const segments: AnsiSegment[] = [];
  let state: AnsiStyleState = { ...EMPTY_STYLE };
  let lastIndex = 0;
  SGR_RE.lastIndex = 0;

  let match: RegExpExecArray | null;
  while ((match = SGR_RE.exec(cleaned)) !== null) {
    if (match.index > lastIndex) {
      const chunk = cleaned.slice(lastIndex, match.index);
      const meta = buildSegmentMeta(state);
      segments.push({ text: chunk, className: meta.className, style: meta.style });
    }
    state = applySgrCodes(state, match[1] ?? "");
    lastIndex = SGR_RE.lastIndex;
  }

  if (lastIndex < cleaned.length) {
    const chunk = cleaned.slice(lastIndex);
    const meta = buildSegmentMeta(state);
    segments.push({ text: chunk, className: meta.className, style: meta.style });
  }

  return segments;
}

export function parseAnsiLines(input: string): AnsiSegment[][] {
  if (!input) return [];
  const cleaned = normalizeTerminalControl(input);
  if (!cleaned) return [];
  const rawLines = cleaned.split("\n");
  if (!cleaned.includes("\x1b")) {
    return rawLines.map((line) => [{ text: line, className: "" }]);
  }

  let state: AnsiStyleState = { ...EMPTY_STYLE };
  const result: AnsiSegment[][] = [];

  for (const line of rawLines) {
    if (!line) {
      result.push([{ text: "", className: "" }]);
      continue;
    }
    const segments: AnsiSegment[] = [];
    let lastIndex = 0;
    SGR_RE.lastIndex = 0;
    let match: RegExpExecArray | null;
    while ((match = SGR_RE.exec(line)) !== null) {
      if (match.index > lastIndex) {
        const chunk = line.slice(lastIndex, match.index);
        const meta = buildSegmentMeta(state);
        segments.push({ text: chunk, className: meta.className, style: meta.style });
      }
      state = applySgrCodes(state, match[1] ?? "");
      lastIndex = SGR_RE.lastIndex;
    }
    if (lastIndex < line.length) {
      const chunk = line.slice(lastIndex);
      const meta = buildSegmentMeta(state);
      segments.push({ text: chunk, className: meta.className, style: meta.style });
    }
    result.push(segments.length > 0 ? segments : [{ text: "", className: "" }]);
  }

  return result;
}

export const AnsiText: React.FC<{ text: string }> = React.memo(({ text }) => {
  const segments = useMemo(() => parseAnsiSegments(text), [text]);
  if (segments.length === 1 && !segments[0].className && !segments[0].style) {
    return <>{segments[0].text}</>;
  }
  return (
    <>
      {segments.map((seg, idx) =>
        seg.className || seg.style ? (
          <span key={idx} className={seg.className || undefined} style={seg.style}>
            {seg.text}
          </span>
        ) : (
          <React.Fragment key={idx}>{seg.text}</React.Fragment>
        ),
      )}
    </>
  );
});

AnsiText.displayName = "AnsiText";
