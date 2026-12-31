import React, {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { apiGet, type StatusPayload } from "../lib/api";
import {
  applyLogCursorResponse,
  buildLogsQueryUrl,
  createLogCursorState,
  isSameLogFilter,
  resetLogCursorForFilter,
  type LogCursorState,
  type LogsApiPayload,
} from "../lib/logCursor.mjs";
import { IconChevronDown, IconRefresh, IconSearch } from "../components/Icons";
import { Button, Select, TableCard, TextInput, useToast } from "../components/ui";

type LogLevelTag = "DEBUG" | "INFO" | "WARN" | "ERROR";

interface ParsedLogSegment {
  text: string;
  key?: string;
  valCls?: string;
}

interface LogEntry {
  id: number;
  text: string;
  tone: "normal" | "warn" | "error";
  structured: boolean;
  timeText: string;
  fullTime: string;
  level: LogLevelTag;
  event: string;
  eventCls: string;
  segments: ParsedLogSegment[];
}

const ESTIMATED_ROW_HEIGHT = 26;
const OVERSCAN_ROWS = 14;
const BOTTOM_PIN_THRESHOLD = 28;
const POLL_INTERVAL_MS = 2500;

const STRUCTURED_LOG_RE =
  /^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2}))\s+\[(DEBUG|INFO|WARN|WARNING|ERROR|FATAL)\]\s+\[([^\]]+)\](?:\s+(.*))?$/i;
const KV_PAIR_RE = /([a-zA-Z0-9_.-]+)=("(?:\\.|[^"\\])*"|\S+)/g;

function pad2(n: number): string {
  return n < 10 ? `0${n}` : String(n);
}

function formatLocalLogTime(iso: string): { display: string; full: string } {
  const ms = Date.parse(iso);
  if (Number.isNaN(ms)) {
    return {
      display: iso.slice(5, 19).replace("T", " "),
      full: iso,
    };
  }
  const d = new Date(ms);
  const display = `${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`;
  const full = `${d.getFullYear()}-${display}.${String(d.getMilliseconds()).padStart(3, "0")} (${iso})`;
  return { display, full };
}

function classifyEvent(event: string): string {
  const lower = event.toLowerCase();
  if (lower.includes("err") || lower.includes("fail") || lower.includes("deny")) return "is-err";
  if (lower.endsWith(".ok") || lower.includes("ready") || lower.includes("approve")) return "is-ok";
  if (
    lower.startsWith("session.") ||
    lower.startsWith("node.") ||
    lower.startsWith("sse.") ||
    lower.startsWith("tenant.")
  ) {
    return "is-sess";
  }
  if (
    lower.startsWith("panel.") ||
    lower.startsWith("mcp.") ||
    lower.startsWith("oauth.") ||
    lower.startsWith("tool.") ||
    lower.startsWith("tunnel.")
  ) {
    return "is-net";
  }
  return "";
}

function parseKvSegments(body: string): ParsedLogSegment[] {
  if (!body) return [];
  const out: ParsedLogSegment[] = [];
  let lastIdx = 0;
  let match: RegExpExecArray | null;
  KV_PAIR_RE.lastIndex = 0;

  while ((match = KV_PAIR_RE.exec(body)) !== null) {
    if (match.index > lastIdx) {
      out.push({ text: body.slice(lastIdx, match.index) });
    }
    const [, k, v] = match;
    const kl = k.toLowerCase();
    let valCls = "st-vlog-v";
    if (kl === "err" || kl === "error" || kl === "reason") {
      valCls += " is-err";
    } else if (kl === "tool" || kl === "action" || kl === "method" || kl === "cmd") {
      valCls += " is-key-op";
    } else if (
      kl === "path" ||
      kl === "cwd" ||
      kl === "url" ||
      kl === "to" ||
      kl === "from" ||
      kl === "target" ||
      kl === "target_id" ||
      kl === "route"
    ) {
      valCls += " is-path";
    } else if (kl === "sid" || kl === "id" || kl === "client" || kl === "node") {
      valCls += " is-muted";
    } else if (/^\d+(?:\.\d+)?(?:ms|s|b|kb|mb)?$/i.test(v) || kl === "ms" || kl === "status" || kl === "port" || kl === "pid") {
      valCls += " is-num";
    } else if (v.startsWith('"') && v.endsWith('"')) {
      valCls += " is-str";
    }
    out.push({ key: k, valCls, text: v });
    lastIdx = KV_PAIR_RE.lastIndex;
  }

  if (lastIdx < body.length) {
    out.push({ text: body.slice(lastIdx) });
  }
  return out;
}

function buildLogEntry(id: number, raw: string): LogEntry {
  const m = STRUCTURED_LOG_RE.exec(raw);
  if (m) {
    const [, iso, rawLvl, evt, rest = ""] = m;
    const upper = rawLvl.toUpperCase();
    const level: LogLevelTag =
      upper === "FATAL" || upper === "ERROR"
        ? "ERROR"
        : upper === "WARNING" || upper === "WARN"
          ? "WARN"
          : upper === "DEBUG"
            ? "DEBUG"
            : "INFO";
    const tone: LogEntry["tone"] =
      level === "ERROR" ? "error" : level === "WARN" ? "warn" : "normal";
    const { display, full } = formatLocalLogTime(iso);
    return {
      id,
      text: raw,
      tone,
      structured: true,
      timeText: display,
      fullTime: full,
      level,
      event: evt,
      eventCls: classifyEvent(evt),
      segments: parseKvSegments(rest),
    };
  }

  let tone: LogEntry["tone"] = "normal";
  let level: LogLevelTag = "INFO";
  if (/\[(ERROR|FATAL)\]|level=(?:error|fatal)\b/i.test(raw)) {
    tone = "error";
    level = "ERROR";
  } else if (/\[(WARN|WARNING)\]|level=(?:warn|warning)\b/i.test(raw)) {
    tone = "warn";
    level = "WARN";
  } else if (/\[DEBUG\]|level=debug\b/i.test(raw)) {
    level = "DEBUG";
  }

  return {
    id,
    text: raw,
    tone,
    structured: false,
    timeText: "",
    fullTime: "",
    level,
    event: "",
    eventCls: "",
    segments: parseKvSegments(raw),
  };
}

function renderHighlightedText(text: string, queryLower: string): React.ReactNode {
  if (!queryLower || !text) return text;
  const lower = text.toLowerCase();
  if (!lower.includes(queryLower)) return text;
  const parts: React.ReactNode[] = [];
  let cursor = 0;
  let hit = lower.indexOf(queryLower, cursor);
  let keyIdx = 0;
  while (hit !== -1) {
    if (hit > cursor) parts.push(text.slice(cursor, hit));
    parts.push(
      <mark key={keyIdx++} className="st-vlog-mark">
        {text.slice(hit, hit + queryLower.length)}
      </mark>
    );
    cursor = hit + queryLower.length;
    hit = lower.indexOf(queryLower, cursor);
  }
  if (cursor < text.length) parts.push(text.slice(cursor));
  return parts;
}

function findFirstVisibleIndex(offsets: number[], count: number, scrollTop: number): number {
  let lo = 0;
  let hi = count;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (offsets[mid + 1] <= scrollTop) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

function hasActiveSelectionIn(container: HTMLElement | null): boolean {
  if (!container || typeof window === "undefined") return false;
  const sel = window.getSelection();
  if (!sel || sel.isCollapsed || !sel.toString()) return false;
  const anchor = sel.anchorNode;
  const focus = sel.focusNode;
  return Boolean(
    (anchor && container.contains(anchor)) || (focus && container.contains(focus))
  );
}

export function ServiceLogsPage({
  active = true,
  status,
}: {
  active?: boolean;
  status?: StatusPayload | null;
}) {
  const toast = useToast();
  const [entries, setEntries] = useState<LogEntry[]>([]);
  const [logQuery, setLogQuery] = useState("");
  const [logLevelFilter, setLogLevelFilter] = useState("");
  const [refreshingLogs, setRefreshingLogs] = useState(false);

  const [pinnedToBottom, setPinnedToBottom] = useState(true);
  const [hasUnseenLogs, setHasUnseenLogs] = useState(false);
  const [scrollTop, setScrollTop] = useState(0);
  const [viewportHeight, setViewportHeight] = useState(520);
  const [measureVersion, setMeasureVersion] = useState(0);

  const logCursorRef = useRef<LogCursorState>(createLogCursorState());
  const nextEntryIdRef = useRef(1);
  const entriesRef = useRef<LogEntry[]>([]);
  const viewportRef = useRef<HTMLDivElement | null>(null);
  const rowNodesRef = useRef<Map<number, HTMLDivElement>>(new Map());
  const heightCacheRef = useRef<Map<number, number>>(new Map());
  const lastViewportWidthRef = useRef(0);
  const scrollRafRef = useRef<number | null>(null);
  const lastScrollTopRef = useRef(0);

  // Mouse & scroll-lock state refs (avoid unnecessary re-renders on hover)
  const mouseInsideRef = useRef(false);
  const pointerDownRef = useRef(false);
  const pinnedRef = useRef(true);
  pinnedRef.current = pinnedToBottom;
  const forceScrollBottomRef = useRef(true);
  const programmaticScrollRef = useRef(false);
  const programmaticTimerRef = useRef<number | null>(null);
  const activeRef = useRef(active);
  activeRef.current = active;

  const markProgrammaticScroll = useCallback((el: HTMLDivElement, targetTop: number) => {
    programmaticScrollRef.current = true;
    el.scrollTop = targetTop;
    lastScrollTopRef.current = el.scrollTop;
    if (programmaticTimerRef.current !== null) {
      window.clearTimeout(programmaticTimerRef.current);
    }
    programmaticTimerRef.current = window.setTimeout(() => {
      programmaticTimerRef.current = null;
      programmaticScrollRef.current = false;
    }, 60);
  }, []);

  const isUserInteracting = useCallback(() => {
    return (
      mouseInsideRef.current ||
      pointerDownRef.current ||
      hasActiveSelectionIn(viewportRef.current)
    );
  }, []);

  const syncEntriesFromCursor = useCallback(
    (nextLines: string[], reset: boolean): number => {
      const prev = entriesRef.current;
      if (reset || prev.length === 0) {
        heightCacheRef.current.clear();
        const fresh: LogEntry[] = [];
        for (const raw of nextLines) {
          if (!raw) continue;
          fresh.push(buildLogEntry(nextEntryIdRef.current++, raw));
        }
        entriesRef.current = fresh;
        setEntries(fresh);
        return fresh.length;
      }

      const filtered = nextLines.filter(Boolean);
      if (filtered.length === 0) {
        heightCacheRef.current.clear();
        entriesRef.current = [];
        setEntries([]);
        return 0;
      }

      const prevLen = prev.length;
      const maxOverlap = Math.min(prevLen, filtered.length);
      let overlap = 0;
      for (let k = maxOverlap; k >= 1; k--) {
        if (
          prev[prevLen - k]?.text === filtered[0] &&
          prev[prevLen - 1]?.text === filtered[k - 1]
        ) {
          overlap = k;
          break;
        }
      }

      if (overlap === prevLen && filtered.length === prevLen) {
        return 0;
      }

      if (overlap > 0) {
        const dropped = prevLen - overlap;
        for (let i = 0; i < dropped; i++) {
          heightCacheRef.current.delete(prev[i].id);
        }
        const kept = dropped > 0 ? prev.slice(dropped) : prev;
        const appended: LogEntry[] = [];
        for (let i = overlap; i < filtered.length; i++) {
          appended.push(buildLogEntry(nextEntryIdRef.current++, filtered[i]));
        }
        const merged = appended.length > 0 ? kept.concat(appended) : kept;
        entriesRef.current = merged;
        setEntries(merged);
        return appended.length;
      }

      heightCacheRef.current.clear();
      const fresh: LogEntry[] = filtered.map((raw) =>
        buildLogEntry(nextEntryIdRef.current++, raw)
      );
      entriesRef.current = fresh;
      setEntries(fresh);
      return fresh.length;
    },
    []
  );

  const loadLogs = useCallback(
    async (filter: { q: string; level: string }, manual = false) => {
      if (manual) setRefreshingLogs(true);
      const nextFilter = { sidsKey: "", q: filter.q.trim(), level: filter.level.trim() };
      const filterChanged = !isSameLogFilter(logCursorRef.current, nextFilter);
      if (filterChanged) {
        logCursorRef.current = resetLogCursorForFilter(logCursorRef.current, nextFilter);
        heightCacheRef.current.clear();
        entriesRef.current = [];
        setEntries([]);
        setScrollTop(0);
        lastScrollTopRef.current = 0;
        forceScrollBottomRef.current = true;
        setPinnedToBottom(true);
        setHasUnseenLogs(false);
        if (!manual) setRefreshingLogs(false);
      }
      const gen = logCursorRef.current.generation;
      const url = buildLogsQueryUrl(logCursorRef.current, 800);
      try {
        const lg = await apiGet<LogsApiPayload>(url);
        const nextCursor = applyLogCursorResponse(logCursorRef.current, gen, lg, 2000);
        if (nextCursor !== logCursorRef.current) {
          const isReset =
            filterChanged || Boolean(lg?.cursorReset) || logCursorRef.current.afterSeq === 0;
          logCursorRef.current = nextCursor;
          const added = syncEntriesFromCursor(nextCursor.lines, isReset);
          if (isReset) {
            forceScrollBottomRef.current = true;
          } else if (added > 0 && (!pinnedRef.current || isUserInteracting())) {
            setHasUnseenLogs(true);
          }
        }
      } catch (err) {
        if (manual && gen === logCursorRef.current.generation) {
          toast((err as Error).message, "error");
        }
      } finally {
        if (manual) setRefreshingLogs(false);
      }
    },
    [toast, syncEntriesFromCursor, isUserInteracting]
  );

  const serverInstanceKey = status ? `${status.pid}:${status.startedAt}` : "";
  const lastInstanceKeyRef = useRef(serverInstanceKey);

  useEffect(() => {
    if (
      serverInstanceKey &&
      lastInstanceKeyRef.current &&
      serverInstanceKey !== lastInstanceKeyRef.current
    ) {
      logCursorRef.current = resetLogCursorForFilter(logCursorRef.current, {
        sidsKey: "",
        q: logQuery.trim(),
        level: logLevelFilter.trim(),
      });
      heightCacheRef.current.clear();
      entriesRef.current = [];
      setEntries([]);
      forceScrollBottomRef.current = true;
      setPinnedToBottom(true);
      void loadLogs({ q: logQuery, level: logLevelFilter }, false);
    }
    if (serverInstanceKey) {
      lastInstanceKeyRef.current = serverInstanceKey;
    }
  }, [serverInstanceKey, loadLogs, logQuery, logLevelFilter]);

  useEffect(() => {
    void loadLogs({ q: logQuery, level: logLevelFilter }, false);
  }, [loadLogs, logQuery, logLevelFilter]);

  // Incremental live polling only while tab is active and user is not hovering/selecting
  useEffect(() => {
    if (!active) return;
    const timer = window.setInterval(() => {
      if (!activeRef.current || isUserInteracting()) return;
      void loadLogs({ q: logQuery, level: logLevelFilter }, false);
    }, POLL_INTERVAL_MS);
    return () => window.clearInterval(timer);
  }, [active, loadLogs, logQuery, logLevelFilter, isUserInteracting]);

  // Re-sync viewport metrics and restore scroll before paint when returning to this keep-alive tab
  const wasActiveRef = useRef(active);
  useLayoutEffect(() => {
    const prevActive = wasActiveRef.current;
    wasActiveRef.current = active;
    if (active && !prevActive) {
      const el = viewportRef.current;
      if (el) {
        if (el.clientHeight > 0) setViewportHeight(el.clientHeight);
        if (pinnedRef.current) {
          forceScrollBottomRef.current = true;
          const targetTop = Math.max(0, el.scrollHeight - el.clientHeight);
          markProgrammaticScroll(el, targetTop);
          setScrollTop(targetTop);
        } else {
          markProgrammaticScroll(el, lastScrollTopRef.current);
          setScrollTop(lastScrollTopRef.current);
        }
      }
      void loadLogs({ q: logQuery, level: logLevelFilter }, false);
    }
  }, [active, loadLogs, logQuery, logLevelFilter, markProgrammaticScroll]);

  // Observe viewport size (ignore hidden display:none zero dimensions)
  useEffect(() => {
    const el = viewportRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const updateSize = () => {
      const w = el.clientWidth;
      const h = el.clientHeight;
      if (w <= 0 || h <= 0) return;
      setViewportHeight((prev) => (Math.abs(prev - h) > 0.5 ? h : prev));
      if (lastViewportWidthRef.current > 0 && Math.abs(lastViewportWidthRef.current - w) > 2) {
        heightCacheRef.current.clear();
        setMeasureVersion((v) => v + 1);
      }
      lastViewportWidthRef.current = w;
    };
    updateSize();
    const ro = new ResizeObserver(updateSize);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  // Global pointerup cleanup so dragging scrollbar / selecting outside never sticks
  useEffect(() => {
    const onPointerUp = () => {
      if (!pointerDownRef.current) return;
      pointerDownRef.current = false;
      if (activeRef.current && pinnedRef.current && !isUserInteracting()) {
        void loadLogs({ q: logQuery, level: logLevelFilter }, false);
      }
    };
    window.addEventListener("pointerup", onPointerUp);
    window.addEventListener("pointercancel", onPointerUp);
    return () => {
      window.removeEventListener("pointerup", onPointerUp);
      window.removeEventListener("pointercancel", onPointerUp);
    };
  }, [isUserInteracting, loadLogs, logQuery, logLevelFilter]);

  useEffect(() => {
    return () => {
      if (scrollRafRef.current !== null) {
        window.cancelAnimationFrame(scrollRafRef.current);
      }
      if (programmaticTimerRef.current !== null) {
        window.clearTimeout(programmaticTimerRef.current);
      }
    };
  }, []);

  // Prefix-sum vertical layout (O(n) < 0.03ms for 2000 lines)
  const { offsets, totalHeight } = useMemo(() => {
    const n = entries.length;
    const arr = new Array<number>(n + 1);
    arr[0] = 0;
    const cache = heightCacheRef.current;
    for (let i = 0; i < n; i++) {
      arr[i + 1] = arr[i] + (cache.get(entries[i].id) ?? ESTIMATED_ROW_HEIGHT);
    }
    return { offsets: arr, totalHeight: arr[n] };
    // measureVersion intentionally invalidates prefix-sum when measured heights change
  }, [entries, measureVersion]);

  const startIdx =
    entries.length === 0
      ? 0
      : Math.max(0, findFirstVisibleIndex(offsets, entries.length, scrollTop) - OVERSCAN_ROWS);

  const endIdx = useMemo(() => {
    if (entries.length === 0) return -1;
    const maxY = scrollTop + viewportHeight;
    let idx = startIdx;
    while (idx < entries.length && offsets[idx] < maxY) {
      idx++;
    }
    return Math.min(entries.length - 1, idx + OVERSCAN_ROWS);
  }, [entries.length, offsets, scrollTop, viewportHeight, startIdx]);

  const scrollViewportToBottom = useCallback(
    (el: HTMLDivElement) => {
      const targetTop = Math.max(0, el.scrollHeight - el.clientHeight);
      markProgrammaticScroll(el, targetTop);
      setScrollTop((prev) => (Math.abs(prev - targetTop) > 0.5 ? targetTop : prev));
    },
    [markProgrammaticScroll]
  );

  // Measure rendered rows & maintain exact scroll anchor / sticky bottom
  useLayoutEffect(() => {
    const el = viewportRef.current;
    if (!el || entries.length === 0) return;

    const shouldFollowBottom =
      forceScrollBottomRef.current || (pinnedRef.current && !isUserInteracting());

    // Jump straight to bottom before measuring when forcing bottom from far above
    if (forceScrollBottomRef.current) {
      const maxTop = Math.max(0, el.scrollHeight - el.clientHeight);
      if (maxTop - el.scrollTop > el.clientHeight) {
        scrollViewportToBottom(el);
        return;
      }
    }

    let changed = false;
    let aboveDelta = 0;
    const curTop = el.scrollTop;
    const cache = heightCacheRef.current;

    for (let i = startIdx; i <= endIdx; i++) {
      const entry = entries[i];
      if (!entry) continue;
      const node = rowNodesRef.current.get(entry.id);
      if (!node) continue;
      const measured = node.getBoundingClientRect().height;
      if (measured <= 0) continue;
      const prevH = cache.get(entry.id) ?? ESTIMATED_ROW_HEIGHT;
      if (Math.abs(measured - prevH) > 0.5) {
        cache.set(entry.id, measured);
        changed = true;
        if (!shouldFollowBottom && offsets[i] < curTop) {
          aboveDelta += measured - prevH;
        }
      }
    }

    if (changed) {
      if (aboveDelta !== 0 && !shouldFollowBottom) {
        markProgrammaticScroll(el, curTop + aboveDelta);
      }
      setMeasureVersion((v) => v + 1);
      return;
    }

    if (shouldFollowBottom) {
      const maxTop = Math.max(0, el.scrollHeight - el.clientHeight);
      if (Math.abs(maxTop - el.scrollTop) > 1) {
        scrollViewportToBottom(el);
      } else {
        forceScrollBottomRef.current = false;
      }
      setHasUnseenLogs(false);
    }
  }, [
    entries,
    startIdx,
    endIdx,
    offsets,
    totalHeight,
    scrollViewportToBottom,
    markProgrammaticScroll,
    isUserInteracting,
  ]);

  const handleScroll = useCallback((e: React.UIEvent<HTMLDivElement>) => {
    const el = e.currentTarget;
    const nextTop = el.scrollTop;
    lastScrollTopRef.current = nextTop;

    if (!programmaticScrollRef.current) {
      const distBottom = el.scrollHeight - nextTop - el.clientHeight;
      const nearBottom = distBottom <= BOTTOM_PIN_THRESHOLD;
      setPinnedToBottom((prev) => (prev === nearBottom ? prev : nearBottom));
      if (nearBottom) setHasUnseenLogs(false);
    }

    if (scrollRafRef.current === null) {
      scrollRafRef.current = window.requestAnimationFrame(() => {
        scrollRafRef.current = null;
        setScrollTop(lastScrollTopRef.current);
      });
    }
  }, []);

  const handleWheel = useCallback((e: React.WheelEvent<HTMLDivElement>) => {
    if (e.deltaY < 0) {
      forceScrollBottomRef.current = false;
      setPinnedToBottom(false);
    }
  }, []);

  const handleMouseEnter = useCallback(() => {
    mouseInsideRef.current = true;
  }, []);

  const handleMouseLeave = useCallback(() => {
    mouseInsideRef.current = false;
    if (activeRef.current && pinnedRef.current && !pointerDownRef.current && !hasActiveSelectionIn(viewportRef.current)) {
      if (viewportRef.current) scrollViewportToBottom(viewportRef.current);
      setHasUnseenLogs(false);
      void loadLogs({ q: logQuery, level: logLevelFilter }, false);
    }
  }, [loadLogs, logQuery, logLevelFilter, scrollViewportToBottom]);

  const handleJumpToLatest = useCallback(() => {
    const el = viewportRef.current;
    forceScrollBottomRef.current = true;
    setPinnedToBottom(true);
    setHasUnseenLogs(false);
    if (el) {
      scrollViewportToBottom(el);
    }
    void loadLogs({ q: logQuery, level: logLevelFilter }, false);
  }, [loadLogs, logQuery, logLevelFilter, scrollViewportToBottom]);

  const barLeft = (
    <span className="nx-muted" style={{ fontVariantNumeric: "tabular-nums" }}>
      {entries.length > 0 ? `${entries.length} 行` : "暂无日志"}
    </span>
  );

  const barRight = (
    <div className="nx-row" style={{ gap: 8 }}>
      <Select
        size="sm"
        minWidth={92}
        value={logLevelFilter}
        options={[
          { value: "", label: "全部" },
          { value: "debug", label: "debug" },
          { value: "info", label: "info" },
          { value: "warn", label: "warn" },
          { value: "error", label: "error" },
        ]}
        onChange={setLogLevelFilter}
      />
      <div style={{ width: 180 }}>
        <TextInput
          size="sm"
          prefix={<IconSearch size={14} />}
          placeholder="筛选…"
          value={logQuery}
          onChange={setLogQuery}
        />
      </div>
      <Button
        size="sm"
        variant="ghost"
        title="刷新日志"
        aria-label="刷新日志"
        disabled={refreshingLogs}
        onClick={() => {
          if (pinnedRef.current) forceScrollBottomRef.current = true;
          void loadLogs({ q: logQuery, level: logLevelFilter }, true);
        }}
      >
        <IconRefresh size={14} className={refreshingLogs ? "is-spinning" : ""} />
      </Button>
    </div>
  );

  const queryLower = logQuery.trim().toLowerCase();

  const visibleSlice: Array<{ entry: LogEntry; top: number }> = [];
  if (entries.length > 0 && endIdx >= startIdx) {
    for (let i = startIdx; i <= endIdx; i++) {
      visibleSlice.push({ entry: entries[i], top: offsets[i] });
    }
  }

  return (
    <div className="st-stage-body">
      <TableCard barLeft={barLeft} barRight={barRight}>
        <div className="st-vlog-wrap">
          <div
            ref={viewportRef}
            className="st-vlog-viewport"
            onScroll={handleScroll}
            onWheel={handleWheel}
            onMouseEnter={handleMouseEnter}
            onMouseLeave={handleMouseLeave}
            onPointerDown={() => {
              pointerDownRef.current = true;
            }}
          >
            {entries.length === 0 ? (
              <div className="st-vlog-empty">暂无日志输出</div>
            ) : (
              <div className="st-vlog-spacer" style={{ height: totalHeight }}>
                {visibleSlice.map(({ entry, top }) => {
                  const lvlCls = `is-${entry.level.toLowerCase()}`;
                  return (
                    <div
                      key={entry.id}
                      ref={(el) => {
                        if (el) rowNodesRef.current.set(entry.id, el);
                        else rowNodesRef.current.delete(entry.id);
                      }}
                      className={`st-vlog-row ${entry.structured ? "st-vlog-row--grid" : ""} ${entry.tone === "warn" ? "is-warn" : entry.tone === "error" ? "is-error" : ""}`.trim()}
                      style={{ transform: `translate3d(0, ${top}px, 0)` }}
                    >
                      {entry.structured ? (
                        <>
                          <span className="st-vlog-time" title={entry.fullTime}>
                            {entry.timeText}
                          </span>
                          <span>
                            <span className={`st-vlog-lvl ${lvlCls}`}>{entry.level}</span>
                          </span>
                          <span
                            className={`st-vlog-evt ${entry.eventCls}`.trim()}
                            title={entry.event}
                          >
                            {renderHighlightedText(entry.event, queryLower)}
                          </span>
                          <span className="st-vlog-msg">
                            {entry.segments.map((seg, idx) =>
                              seg.key ? (
                                <React.Fragment key={idx}>
                                  <span className="st-vlog-k">
                                    {renderHighlightedText(seg.key, queryLower)}=
                                  </span>
                                  <span className={seg.valCls}>
                                    {renderHighlightedText(seg.text, queryLower)}
                                  </span>
                                </React.Fragment>
                              ) : (
                                <React.Fragment key={idx}>
                                  {renderHighlightedText(seg.text, queryLower)}
                                </React.Fragment>
                              )
                            )}
                          </span>
                        </>
                      ) : (
                        <span className="st-vlog-msg">
                          {entry.segments.map((seg, idx) =>
                            seg.key ? (
                              <React.Fragment key={idx}>
                                <span className="st-vlog-k">
                                  {renderHighlightedText(seg.key, queryLower)}=
                                </span>
                                <span className={seg.valCls}>
                                  {renderHighlightedText(seg.text, queryLower)}
                                </span>
                              </React.Fragment>
                            ) : (
                              <React.Fragment key={idx}>
                                {renderHighlightedText(seg.text, queryLower)}
                              </React.Fragment>
                            )
                          )}
                        </span>
                      )}
                    </div>
                  );
                })}
              </div>
            )}
          </div>

          {entries.length > 0 && !pinnedToBottom && (
            <button
              type="button"
              className="st-vlog-jump"
              onClick={handleJumpToLatest}
            >
              {hasUnseenLogs && <span className="st-vlog-jump__dot" aria-hidden="true" />}
              <IconChevronDown size={13} />
              <span>最新</span>
            </button>
          )}
        </div>
      </TableCard>
    </div>
  );
}
