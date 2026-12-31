import React, {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { Button } from "./controls";

function findStartIndex(offsets: number[], count: number, scrollTop: number): number {
  let lo = 0;
  let hi = count;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (offsets[mid + 1] <= scrollTop) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

export interface VirtualListProps<T> {
  items: readonly T[];
  getKey: (item: T, index: number) => string | number;
  renderItem: (item: T, index: number) => React.ReactNode;
  estimateHeight?: number;
  overscan?: number;
  className?: string;
  maxHeight?: number | string;
  fillHeight?: boolean;
  resetKey?: string | number;
  footer?: React.ReactNode;
  onReachEnd?: () => void;
  viewportRef?: React.RefObject<HTMLDivElement | null>;
  onScroll?: React.UIEventHandler<HTMLDivElement>;
  onWheel?: React.WheelEventHandler<HTMLDivElement>;
}

interface VirtualListRowProps {
  rowKey: string | number;
  top: number;
  isLast: boolean;
  onMountNode: (key: string | number, node: HTMLDivElement | null) => void;
  children: React.ReactNode;
}

const VirtualListRow = React.memo(function VirtualListRow({
  rowKey,
  top,
  isLast,
  onMountNode,
  children,
}: VirtualListRowProps) {
  const refCb = useCallback(
    (el: HTMLDivElement | null) => {
      onMountNode(rowKey, el);
    },
    [onMountNode, rowKey]
  );

  return (
    <div
      ref={refCb}
      className={`nx-vlist__row ${isLast ? "is-last-row" : ""}`.trim()}
      style={{ transform: `translate3d(0, ${top}px, 0)` }}
    >
      {children}
    </div>
  );
});

/**
 * Dynamic-height zero-dependency virtual list.
 * Uses one shared ResizeObserver over the ~10-20 mounted rows so expandable
 * accordion/collapse cards resize seamlessly without overlap or clipping.
 */
export function VirtualList<T>({
  items,
  getKey,
  renderItem,
  estimateHeight = 76,
  overscan = 6,
  className = "",
  maxHeight = "min(660px, calc(100vh - 224px))",
  fillHeight = false,
  resetKey,
  footer,
  onReachEnd,
  viewportRef: externalViewportRef,
  onScroll: onScrollProp,
  onWheel,
}: VirtualListProps<T>) {
  const internalViewportRef = useRef<HTMLDivElement | null>(null);
  const heightMapRef = useRef<Map<string | number, number>>(new Map());
  const nodeKeyMapRef = useRef<Map<Element, string | number>>(new Map());
  const keyNodeMapRef = useRef<Map<string | number, Element>>(new Map());
  const roRef = useRef<ResizeObserver | null>(null);
  const scrollRafRef = useRef<number | null>(null);
  const latestScrollTopRef = useRef(0);
  const reachEndLockRef = useRef(false);
  const prevResetKeyRef = useRef(resetKey);
  const onReachEndRef = useRef(onReachEnd);
  onReachEndRef.current = onReachEnd;
  const onScrollPropRef = useRef(onScrollProp);
  onScrollPropRef.current = onScrollProp;

  const setViewportEl = useCallback(
    (node: HTMLDivElement | null) => {
      internalViewportRef.current = node;
      if (externalViewportRef) {
        (externalViewportRef as React.MutableRefObject<HTMLDivElement | null>).current = node;
      }
    },
    [externalViewportRef]
  );

  const [scrollTop, setScrollTop] = useState(0);
  const [viewportHeight, setViewportHeight] = useState(520);
  const [version, setVersion] = useState(0);

  // Reset scroll and height cache synchronously before initial/subsequent layout measurement
  useLayoutEffect(() => {
    if (resetKey === undefined) return;
    if (prevResetKeyRef.current === resetKey) return;
    prevResetKeyRef.current = resetKey;
    const el = internalViewportRef.current;
    if (el) el.scrollTop = 0;
    latestScrollTopRef.current = 0;
    setScrollTop(0);
    reachEndLockRef.current = false;
    heightMapRef.current.clear();
    setVersion((v) => v + 1);
  }, [resetKey]);

  // Reset reachEnd lock whenever item count grows
  useEffect(() => {
    reachEndLockRef.current = false;
  }, [items.length]);

  // Shared ResizeObserver for visible rows + viewport container
  useEffect(() => {
    if (typeof ResizeObserver === "undefined") return;
    let wasHidden = false;
    const ro = new ResizeObserver((entries) => {
      let changed = false;
      for (const entry of entries) {
        if (entry.target === internalViewportRef.current) {
          const h = entry.contentRect.height;
          if (h <= 0) {
            wasHidden = true;
            continue;
          }
          if (wasHidden) {
            wasHidden = false;
            const el = internalViewportRef.current;
            if (el) {
              if (latestScrollTopRef.current > 0 && Math.abs(el.scrollTop - latestScrollTopRef.current) > 1) {
                el.scrollTop = latestScrollTopRef.current;
              }
              const restored = el.scrollTop;
              latestScrollTopRef.current = restored;
              setScrollTop(restored);
            }
          }
          setViewportHeight((prev) => (Math.abs(prev - h) > 0.5 ? h : prev));
          continue;
        }
        const key = nodeKeyMapRef.current.get(entry.target);
        if (key === undefined) continue;
        const measured = entry.target.getBoundingClientRect().height;
        if (measured <= 0) continue;
        const prev = heightMapRef.current.get(key) ?? estimateHeight;
        if (Math.abs(measured - prev) > 0.5) {
          heightMapRef.current.set(key, measured);
          changed = true;
        }
      }
      if (changed) setVersion((v) => v + 1);
    });
    roRef.current = ro;
    if (internalViewportRef.current) {
      const h = internalViewportRef.current.clientHeight;
      if (h > 0) setViewportHeight(h);
      ro.observe(internalViewportRef.current);
    }
    for (const [key, node] of keyNodeMapRef.current.entries()) {
      nodeKeyMapRef.current.set(node, key);
      ro.observe(node);
    }
    return () => {
      ro.disconnect();
      roRef.current = null;
    };
  }, [estimateHeight]);

  const handleRowNode = useCallback(
    (key: string | number, el: HTMLDivElement | null) => {
      const ro = roRef.current;
      const prevNode = keyNodeMapRef.current.get(key);
      if (prevNode && prevNode !== el) {
        ro?.unobserve(prevNode);
        nodeKeyMapRef.current.delete(prevNode);
        keyNodeMapRef.current.delete(key);
      }
      if (el && prevNode !== el) {
        keyNodeMapRef.current.set(key, el);
        nodeKeyMapRef.current.set(el, key);
        ro?.observe(el);
      }
    },
    []
  );

  useEffect(() => {
    return () => {
      if (scrollRafRef.current !== null) window.cancelAnimationFrame(scrollRafRef.current);
    };
  }, []);

  const keys = useMemo(
    () => items.map((item, idx) => getKey(item, idx)),
    [items, getKey]
  );

  const { offsets, totalHeight } = useMemo(() => {
    const n = items.length;
    const arr = new Array<number>(n + 1);
    arr[0] = 0;
    const map = heightMapRef.current;
    for (let i = 0; i < n; i++) {
      arr[i + 1] = arr[i] + (map.get(keys[i]) ?? estimateHeight);
    }
    return { offsets: arr, totalHeight: arr[n] };
    // version intentionally invalidates prefix sums on dynamic row resize
  }, [items.length, keys, estimateHeight, version]);

  const effectiveScrollTop = Math.min(
    scrollTop,
    Math.max(0, totalHeight - viewportHeight)
  );

  const startIdx =
    items.length === 0
      ? 0
      : Math.max(0, findStartIndex(offsets, items.length, effectiveScrollTop) - overscan);

  const endIdx = useMemo(() => {
    if (items.length === 0) return -1;
    const maxY = effectiveScrollTop + viewportHeight;
    let idx = startIdx;
    while (idx < items.length && offsets[idx] < maxY) idx++;
    return Math.min(items.length - 1, idx + overscan);
  }, [items.length, offsets, effectiveScrollTop, viewportHeight, startIdx, overscan]);

  // Synchronous initial measure before first paint for smooth positioning
  useLayoutEffect(() => {
    let changed = false;
    const map = heightMapRef.current;
    for (const [el, key] of nodeKeyMapRef.current.entries()) {
      const measured = el.getBoundingClientRect().height;
      if (measured <= 0) continue;
      const prev = map.get(key) ?? estimateHeight;
      if (Math.abs(measured - prev) > 0.5) {
        map.set(key, measured);
        changed = true;
      }
    }
    if (changed) setVersion((v) => v + 1);
  }, [startIdx, endIdx, estimateHeight, resetKey]);

  const handleScroll = useCallback((e: React.UIEvent<HTMLDivElement>) => {
    const el = e.currentTarget;
    latestScrollTopRef.current = el.scrollTop;
    onScrollPropRef.current?.(e);

    if (
      onReachEndRef.current &&
      !reachEndLockRef.current &&
      el.scrollHeight - el.scrollTop - el.clientHeight < 220
    ) {
      reachEndLockRef.current = true;
      onReachEndRef.current();
    }

    if (scrollRafRef.current === null) {
      scrollRafRef.current = window.requestAnimationFrame(() => {
        scrollRafRef.current = null;
        setScrollTop(latestScrollTopRef.current);
      });
    }
  }, []);

  const visibleRows: Array<{ item: T; index: number; key: string | number; top: number }> = [];
  if (items.length > 0 && endIdx >= startIdx) {
    for (let i = startIdx; i <= endIdx; i++) {
      visibleRows.push({ item: items[i], index: i, key: keys[i], top: offsets[i] });
    }
  }

  return (
    <div
      ref={setViewportEl}
      className={`nx-vlist ${fillHeight ? "is-fill" : ""} ${className}`.trim()}
      style={fillHeight ? undefined : { maxHeight }}
      onScroll={handleScroll}
      onWheel={onWheel}
    >
      <div className="nx-vlist__spacer" style={{ height: totalHeight }}>
        {visibleRows.map(({ item, index, key, top }) => (
          <VirtualListRow
            key={key}
            rowKey={key}
            top={top}
            isLast={index === items.length - 1}
            onMountNode={handleRowNode}
          >
            {renderItem(item, index)}
          </VirtualListRow>
        ))}
      </div>
      {footer}
    </div>
  );
}

export function PaginationBar({
  page,
  totalPages,
  totalItems,
  onPageChange,
  extra,
}: {
  page: number;
  totalPages: number;
  totalItems: number;
  onPageChange: (nextPage: number) => void;
  extra?: React.ReactNode;
}) {
  if (totalPages <= 1 && !extra) return null;

  return (
    <div className="nx-pager">
      <span className="nx-pager__info">
        共 {totalItems} 条{totalPages > 1 ? ` · 第 ${page} / ${totalPages} 页` : ""}
      </span>
      <div className="nx-pager__acts">
        {extra}
        {totalPages > 1 && (
          <>
            <Button
              size="xs"
              variant="ghost"
              disabled={page <= 1}
              onClick={() => onPageChange(Math.max(1, page - 1))}
            >
              上一页
            </Button>
            <Button
              size="xs"
              variant="ghost"
              disabled={page >= totalPages}
              onClick={() => onPageChange(Math.min(totalPages, page + 1))}
            >
              下一页
            </Button>
          </>
        )}
      </div>
    </div>
  );
}
