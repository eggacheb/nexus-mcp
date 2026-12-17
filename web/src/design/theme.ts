import { useEffect, useState } from "react";
import { flushSync } from "react-dom";
import { applyPaletteToRoot } from "./palette";

export type ThemeMode = "light" | "dark" | "system";
export interface ThemeTransitionOrigin {
  x: number;
  y: number;
}

const STORAGE_KEY = "nexus-theme";

interface ViewTransitionHandle {
  ready: Promise<void>;
  finished?: Promise<void>;
}

interface ViewTransitionDoc {
  startViewTransition?: (cb: () => void) => ViewTransitionHandle;
}

let activeTransition: Promise<void> | null = null;

function getSystemTheme(): "light" | "dark" {
  return typeof window !== "undefined" &&
    window.matchMedia?.("(prefers-color-scheme: dark)")?.matches
    ? "dark"
    : "light";
}

export function readStoredTheme(): ThemeMode {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (raw === "light" || raw === "dark" || raw === "system") return raw;
  } catch {
    // ignore
  }
  return "system";
}

export function resolveTheme(mode: ThemeMode): "light" | "dark" {
  return mode === "system" ? getSystemTheme() : mode;
}

export function initTheme(): void {
  applyPaletteToRoot(resolveTheme(readStoredTheme()));
}

async function playThemeTransition(
  apply: () => void,
  origin?: ThemeTransitionOrigin
): Promise<void> {
  const doc = document as unknown as ViewTransitionDoc;
  const reduceMotion = Boolean(
    window.matchMedia?.("(prefers-reduced-motion: reduce)")?.matches
  );
  if (!doc.startViewTransition || reduceMotion || activeTransition) {
    apply();
    return;
  }

  const x = origin?.x ?? window.innerWidth / 2;
  const y = origin?.y ?? window.innerHeight / 2;
  const radius = Math.hypot(
    Math.max(x, window.innerWidth - x),
    Math.max(y, window.innerHeight - y)
  );

  const run = (async () => {
    const transition = doc.startViewTransition!(() => {
      flushSync(apply);
    });
    await transition.ready;
    const anim = document.documentElement.animate(
      {
        clipPath: [
          `circle(0px at ${x}px ${y}px)`,
          `circle(${radius}px at ${x}px ${y}px)`,
        ],
      },
      {
        duration: 380,
        easing: "cubic-bezier(0.16, 1, 0.3, 1)",
        pseudoElement: "::view-transition-new(root)",
      }
    );
    await anim.finished;
  })()
    .catch(() => {
      // fallback silently if pseudo-element animation is unsupported
    })
    .finally(() => {
      activeTransition = null;
    });

  activeTransition = run;
  await run;
}

export function useTheme() {
  const [mode, setModeState] = useState<ThemeMode>(() => readStoredTheme());
  const [resolved, setResolved] = useState<"light" | "dark">(() => resolveTheme(mode));

  const setMode = (next: ThemeMode, origin?: ThemeTransitionOrigin): boolean => {
    const nextResolved = resolveTheme(next);
    const visualChanged = nextResolved !== resolved;
    const apply = () => {
      setModeState(next);
      try {
        localStorage.setItem(STORAGE_KEY, next);
      } catch {
        // ignore
      }
      setResolved(nextResolved);
      applyPaletteToRoot(nextResolved);
    };
    if (visualChanged) {
      void playThemeTransition(apply, origin);
    } else {
      apply();
    }
    return visualChanged;
  };

  useEffect(() => {
    if (mode !== "system" || typeof window === "undefined") return;
    const mq = window.matchMedia?.("(prefers-color-scheme: dark)");
    if (!mq) return;
    const onChange = () => {
      const nr = getSystemTheme();
      setResolved(nr);
      applyPaletteToRoot(nr);
    };
    if (typeof mq.addEventListener === "function") {
      mq.addEventListener("change", onChange);
      return () => mq.removeEventListener?.("change", onChange);
    }
    if (typeof mq.addListener === "function") {
      mq.addListener(onChange);
      return () => mq.removeListener?.(onChange);
    }
  }, [mode]);

  return { mode, resolved, setMode };
}
