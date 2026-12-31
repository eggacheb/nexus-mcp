import React, {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { parseAnsiLines, type AnsiSegment } from "../../components/AnsiText";
import { IconChevronDown } from "../../components/Icons";

const ESTIMATED_ROW_HEIGHT = 21;
const OVERSCAN_ROWS = 16;
const BOTTOM_PIN_THRESHOLD = 28;
const HEAD_SAMPLE_CHARS = 512;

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

export interface JobConsoleStreamProps {
  jobId: string;
  text: string;
  loading: boolean;
  isRunning: boolean;
  spillCapped?: boolean;
  totalBytes?: number;
  nextOffset?: number;
  onUserInteractionRef?: React.MutableRefObject<() => boolean>;
  onPullLatest?: () => void;
}

export function JobConsoleStream({
  jobId,
  text,
  loading,
  isRunning,
  spillCapped = false,
  totalBytes,
  nextOffset,
  onUserInteractionRef,
  onPullLatest,
}: JobConsoleStreamProps) {
  const [pinnedToBottom, setPinnedToBottom] = useState(true);
  const [hasUnseenOutput, setHasUnseenOutput] = useState(false);
  const [scrollTop, setScrollTop] = useState(0);
  const [viewportHeight, setViewportHeight] = useState(480);
  const [measureVersion, setMeasureVersion] = useState(0);

  const viewportRef = useRef<HTMLDivElement | null>(null);
  const rowNodesRef = useRef<Map<number, HTMLDivElement>>(new Map());
  const heightCacheRef = useRef<Map<number, number>>(new Map());
  const lastViewportWidthRef = useRef(0);
  const scrollRafRef = useRef<number | null>(null);
  const lastScrollTopRef = useRef(0);

  const mouseInsideRef = useRef(false);
  const pointerDownRef = useRef(false);
  const pinnedRef = useRef(true);
  pinnedRef.current = pinnedToBottom;
  const forceScrollBottomRef = useRef(true);
  const programmaticScrollRef = useRef(false);
  const programmaticTimerRef = useRef<number | null>(null);
  const prevJobIdRef = useRef(jobId);
  const prevTextRef = useRef(text);
  const prevTextLenRef = useRef(text.length);
  const prevHeadSampleRef = useRef(text.slice(0, HEAD_SAMPLE_CHARS));
  const prevTotalBytesRef = useRef(totalBytes ?? 0);
  const prevNextOffsetRef = useRef(nextOffset ?? 0);

  const isUserInteracting = useCallback(() => {
    return (
      mouseInsideRef.current ||
      pointerDownRef.current ||
      hasActiveSelectionIn(viewportRef.current)
    );
  }, []);

  if (onUserInteractionRef) {
    onUserInteractionRef.current = isUserInteracting;
  }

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

  // Reset cleanly whenever switching to another job
  useLayoutEffect(() => {
    if (prevJobIdRef.current === jobId) return;
    prevJobIdRef.current = jobId;
    prevTextRef.current = text;
    prevTextLenRef.current = text.length;
    prevHeadSampleRef.current = text.slice(0, HEAD_SAMPLE_CHARS);
    prevTotalBytesRef.current = totalBytes ?? 0;
    prevNextOffsetRef.current = nextOffset ?? 0;
    heightCacheRef.current.clear();
    rowNodesRef.current.clear();
    forceScrollBottomRef.current = true;
    setPinnedToBottom(true);
    setHasUnseenOutput(false);
    setScrollTop(0);
    lastScrollTopRef.current = 0;
    setMeasureVersion((v) => v + 1);
  }, [jobId, text, totalBytes, nextOffset]);

  // Detect head truncation (360 KB rolling window) and unseen new output via byte cursors / text changes
  useLayoutEffect(() => {
    if (prevJobIdRef.current !== jobId) return;
    const prevText = prevTextRef.current;
    const prevLen = prevTextLenRef.current;
    const prevHead = prevHeadSampleRef.current;
    const prevTotal = prevTotalBytesRef.current;
    const prevOffset = prevNextOffsetRef.current;

    const headTruncated =
      prevLen > 0 &&
      text !== prevText &&
      (text.length <= prevLen || !text.startsWith(prevHead));

    if (headTruncated) {
      heightCacheRef.current.clear();
      setMeasureVersion((v) => v + 1);
    }

    const hasByteCursor = totalBytes !== undefined || nextOffset !== undefined;
    const bytesAdvanced =
      (totalBytes !== undefined && totalBytes > prevTotal) ||
      (nextOffset !== undefined && nextOffset > prevOffset);
    const textAdvanced =
      text !== prevText &&
      (text.length > prevLen || (text.length > 0 && headTruncated));
    const hasNewOutput = hasByteCursor
      ? bytesAdvanced || textAdvanced
      : textAdvanced;

    prevTextRef.current = text;
    prevTextLenRef.current = text.length;
    prevHeadSampleRef.current = text.slice(0, HEAD_SAMPLE_CHARS);
    if (totalBytes !== undefined) prevTotalBytesRef.current = totalBytes;
    if (nextOffset !== undefined) prevNextOffsetRef.current = nextOffset;

    if (hasNewOutput && (!pinnedRef.current || isUserInteracting())) {
      setHasUnseenOutput(true);
    }
  }, [jobId, text, totalBytes, nextOffset, isUserInteracting]);

  const lines: AnsiSegment[][] = useMemo(() => parseAnsiLines(text), [text]);

  // Observe console dimensions (ignore hidden zero rects)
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

  useEffect(() => {
    const onPointerUp = () => {
      if (!pointerDownRef.current) return;
      pointerDownRef.current = false;
      if (pinnedRef.current && !isUserInteracting()) {
        onPullLatest?.();
      }
    };
    window.addEventListener("pointerup", onPointerUp);
    window.addEventListener("pointercancel", onPointerUp);
    return () => {
      window.removeEventListener("pointerup", onPointerUp);
      window.removeEventListener("pointercancel", onPointerUp);
    };
  }, [isUserInteracting, onPullLatest]);

  useEffect(() => {
    return () => {
      if (scrollRafRef.current !== null) window.cancelAnimationFrame(scrollRafRef.current);
      if (programmaticTimerRef.current !== null) window.clearTimeout(programmaticTimerRef.current);
    };
  }, []);

  const { offsets, totalHeight } = useMemo(() => {
    const n = lines.length;
    const arr = new Array<number>(n + 1);
    arr[0] = 0;
    const cache = heightCacheRef.current;
    for (let i = 0; i < n; i++) {
      arr[i + 1] = arr[i] + (cache.get(i) ?? ESTIMATED_ROW_HEIGHT);
    }
    return { offsets: arr, totalHeight: arr[n] };
    // measureVersion invalidates prefix-sum when measured line heights change
  }, [lines, measureVersion]);

  const startIdx =
    lines.length === 0
      ? 0
      : Math.max(0, findFirstVisibleIndex(offsets, lines.length, scrollTop) - OVERSCAN_ROWS);

  const endIdx = useMemo(() => {
    if (lines.length === 0) return -1;
    const maxY = scrollTop + viewportHeight;
    let idx = startIdx;
    while (idx < lines.length && offsets[idx] < maxY) idx++;
    return Math.min(lines.length - 1, idx + OVERSCAN_ROWS);
  }, [lines.length, offsets, scrollTop, viewportHeight, startIdx]);

  const scrollViewportToBottom = useCallback(
    (el: HTMLDivElement) => {
      const targetTop = Math.max(0, el.scrollHeight - el.clientHeight);
      markProgrammaticScroll(el, targetTop);
      setScrollTop((prev) => (Math.abs(prev - targetTop) > 0.5 ? targetTop : prev));
    },
    [markProgrammaticScroll]
  );

  useLayoutEffect(() => {
    const el = viewportRef.current;
    if (!el || lines.length === 0) return;

    const shouldFollowBottom =
      forceScrollBottomRef.current || (pinnedRef.current && !isUserInteracting());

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
      const node = rowNodesRef.current.get(i);
      if (!node) continue;
      const measured = node.getBoundingClientRect().height;
      if (measured <= 0) continue;
      const prevH = cache.get(i) ?? ESTIMATED_ROW_HEIGHT;
      if (Math.abs(measured - prevH) > 0.5) {
        cache.set(i, measured);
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
      setHasUnseenOutput(false);
    }
  }, [
    lines,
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
      if (nearBottom) setHasUnseenOutput(false);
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

  const handleMouseLeave = useCallback(() => {
    mouseInsideRef.current = false;
    if (
      pinnedRef.current &&
      !pointerDownRef.current &&
      !hasActiveSelectionIn(viewportRef.current)
    ) {
      if (viewportRef.current) scrollViewportToBottom(viewportRef.current);
      setHasUnseenOutput(false);
      onPullLatest?.();
    }
  }, [onPullLatest, scrollViewportToBottom]);

  const handleJumpToLatest = useCallback(() => {
    const el = viewportRef.current;
    forceScrollBottomRef.current = true;
    setPinnedToBottom(true);
    setHasUnseenOutput(false);
    if (el) scrollViewportToBottom(el);
    onPullLatest?.();
  }, [onPullLatest, scrollViewportToBottom]);

  const visibleSlice: Array<{ index: number; segments: AnsiSegment[]; top: number }> = [];
  if (lines.length > 0 && endIdx >= startIdx) {
    for (let i = startIdx; i <= endIdx; i++) {
      visibleSlice.push({ index: i, segments: lines[i], top: offsets[i] });
    }
  }

  return (
    <div className="jb-console-wrap">
      <div
        ref={viewportRef}
        className="jb-console-viewport"
        onScroll={handleScroll}
        onWheel={handleWheel}
        onMouseEnter={() => {
          mouseInsideRef.current = true;
        }}
        onMouseLeave={handleMouseLeave}
        onPointerDown={() => {
          pointerDownRef.current = true;
        }}
      >
        {lines.length === 0 ? (
          <div className="jb-console-empty">
            {loading
              ? "正在拉取输出…"
              : isRunning
                ? "等待进程输出…"
                : "无标准输出"}
          </div>
        ) : (
          <div className="jb-console-spacer" style={{ height: totalHeight }}>
            {visibleSlice.map(({ index, segments, top }) => (
              <div
                key={`${jobId}:${index}`}
                ref={(el) => {
                  if (el) rowNodesRef.current.set(index, el);
                  else rowNodesRef.current.delete(index);
                }}
                className="jb-console-row"
                style={{ transform: `translate3d(0, ${top}px, 0)` }}
              >
                {segments.length === 1 && !segments[0].className && !segments[0].style ? (
                  segments[0].text || "\u00a0"
                ) : (
                  segments.map((seg, sIdx) =>
                    seg.className || seg.style ? (
                      <span
                        key={sIdx}
                        className={seg.className || undefined}
                        style={seg.style}
                      >
                        {seg.text}
                      </span>
                    ) : (
                      <React.Fragment key={sIdx}>{seg.text}</React.Fragment>
                    )
                  )
                )}
              </div>
            ))}
          </div>
        )}
      </div>

      {spillCapped && (
        <div className="jb-console-cap">已达 10 MB 落盘上限</div>
      )}

      {lines.length > 0 && !pinnedToBottom && (
        <button type="button" className="st-vlog-jump" onClick={handleJumpToLatest}>
          {hasUnseenOutput && <span className="st-vlog-jump__dot" aria-hidden="true" />}
          <IconChevronDown size={13} />
          <span>最新</span>
        </button>
      )}
    </div>
  );
}
