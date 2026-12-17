import { useCallback, useEffect, useRef, useState } from "react";
import { fetchPagedToolCalls, type ToolCallRecord } from "../../lib/api";

export type ToolCategoryFilter = "all" | "shell" | "write" | "read" | "upstream";
export type ToolStatusFilter = "all" | "error" | "ok";

const PAGE_SIZE = 80;

export function useHistoryToolsQuery() {
  const [search, setSearch] = useState("");
  const [debouncedSearch, setDebouncedSearch] = useState("");
  const [category, setCategory] = useState<ToolCategoryFilter>("all");
  const [status, setStatus] = useState<ToolStatusFilter>("all");
  const [targetFilter, setTargetFilter] = useState<string>("all");

  const [calls, setCalls] = useState<ToolCallRecord[]>([]);
  const [hasMore, setHasMore] = useState(false);
  const [nextBeforeSeq, setNextBeforeSeq] = useState<number | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const reqSeqRef = useRef(0);

  useEffect(() => {
    const timer = window.setTimeout(() => {
      setDebouncedSearch(search.trim());
    }, 250);
    return () => window.clearTimeout(timer);
  }, [search]);

  // 服务端 SQL 原生支持 targetId=__default__ (DEFAULT_WORKSPACE_ID) 分页过滤，直接透传避免前端截断首屏为空
  const apiTargetParam = targetFilter === "all" ? undefined : targetFilter;

  const loadFirstPage = useCallback(async () => {
    const seq = ++reqSeqRef.current;
    setLoading(true);
    setError(null);
    try {
      const res = await fetchPagedToolCalls({
        limit: PAGE_SIZE,
        category,
        status,
        targetId: apiTargetParam,
        q: debouncedSearch || undefined,
      });
      if (seq !== reqSeqRef.current) return;
      setCalls(res.calls ?? []);
      setHasMore(Boolean(res.hasMore));
      setNextBeforeSeq(res.nextBeforeSeq ?? null);
    } catch (err) {
      if (seq !== reqSeqRef.current) return;
      setError((err as Error).message);
    } finally {
      if (seq === reqSeqRef.current) setLoading(false);
    }
  }, [apiTargetParam, category, debouncedSearch, status]);

  useEffect(() => {
    void loadFirstPage();
  }, [loadFirstPage]);

  const loadMore = useCallback(async () => {
    if (loading || loadingMore || !hasMore || !nextBeforeSeq) return;
    const seq = reqSeqRef.current;
    setLoadingMore(true);
    try {
      const res = await fetchPagedToolCalls({
        limit: PAGE_SIZE,
        beforeSeq: nextBeforeSeq,
        category,
        status,
        targetId: apiTargetParam,
        q: debouncedSearch || undefined,
      });
      if (seq !== reqSeqRef.current) return;
      setCalls((prev) => {
        const seen = new Set(prev.map((c) => c.id));
        const extra = (res.calls ?? []).filter((c) => !seen.has(c.id));
        return [...prev, ...extra];
      });
      setHasMore(Boolean(res.hasMore));
      setNextBeforeSeq(res.nextBeforeSeq ?? null);
    } catch (err) {
      if (seq === reqSeqRef.current) setError((err as Error).message);
    } finally {
      if (seq === reqSeqRef.current) setLoadingMore(false);
    }
  }, [apiTargetParam, category, debouncedSearch, hasMore, loading, loadingMore, nextBeforeSeq, status]);

  return {
    search,
    setSearch,
    category,
    setCategory,
    status,
    setStatus,
    targetFilter,
    setTargetFilter,
    calls,
    hasMore,
    loading,
    loadingMore,
    error,
    reload: loadFirstPage,
    loadMore,
  };
}
