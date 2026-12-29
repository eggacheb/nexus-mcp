import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  fetchHistoryStats,
  fetchPagedToolCalls,
  type GlobalToolCallCounts,
  type ToolCallRecord,
} from "../../lib/api";

export type ToolCategoryFilter = "all" | "shell" | "write" | "read" | "upstream";
export type ToolStatusFilter = "all" | "error" | "ok";

const PAGE_SIZE = 50;

function classifyToolCategory(tc: ToolCallRecord): Exclude<ToolCategoryFilter, "all"> | null {
  if (tc.source === "upstream" || tc.tool.includes("__")) return "upstream";
  if (
    tc.tool === "bash" ||
    tc.tool === "job_start" ||
    tc.tool === "job_output" ||
    tc.tool === "job_kill"
  ) {
    return "shell";
  }
  if (tc.tool === "write" || tc.tool === "edit" || tc.tool === "file_transfer") {
    return "write";
  }
  if (
    tc.tool === "read" ||
    tc.tool === "glob" ||
    tc.tool === "grep" ||
    tc.tool === "target_bind"
  ) {
    return "read";
  }
  return null;
}

export interface ToolTabCounts {
  serverExact: boolean;
  hasMore: boolean;
  all?: number;
  shell?: number;
  write?: number;
  read?: number;
  upstream?: number;
  statusAll?: number;
  error?: number;
  ok?: number;
}

export function useHistoryToolsQuery() {
  const [search, setSearch] = useState("");
  const [debouncedSearch, setDebouncedSearch] = useState("");
  const [category, setCategory] = useState<ToolCategoryFilter>("all");
  const [status, setStatus] = useState<ToolStatusFilter>("all");
  const [targetFilter, setTargetFilter] = useState<string>("all");

  const [calls, setCalls] = useState<ToolCallRecord[]>([]);
  const [serverCounts, setServerCounts] = useState<GlobalToolCallCounts | null>(null);
  const [totalStatsCount, setTotalStatsCount] = useState<number | null>(null);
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
      const [res, statsRes] = await Promise.all([
        fetchPagedToolCalls({
          limit: PAGE_SIZE,
          category,
          status,
          targetId: apiTargetParam,
          q: debouncedSearch || undefined,
        }),
        fetchHistoryStats().catch(() => null),
      ]);
      if (seq !== reqSeqRef.current) return;
      setCalls(res.calls ?? []);
      setServerCounts(res.counts ?? null);
      if (statsRes?.stats && typeof statsRes.stats.toolCallsCount === "number") {
        setTotalStatsCount(statsRes.stats.toolCallsCount);
      }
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

  const counts = useMemo<ToolTabCounts>(() => {
    if (serverCounts) {
      return {
        serverExact: true,
        hasMore,
        all: serverCounts.all,
        shell: serverCounts.shell,
        write: serverCounts.write,
        read: serverCounts.read,
        upstream: serverCounts.upstream,
        statusAll: serverCounts.statusAll,
        error: serverCounts.error,
        ok: serverCounts.ok,
      };
    }

    // 兼容尚未重启的新/旧服务端：全量已加载时直接精确统计，分页时对无筛选态回落 /api/history/stats 总数
    let shell = 0;
    let write = 0;
    let read = 0;
    let upstream = 0;
    let errCnt = 0;
    let okCnt = 0;
    for (const tc of calls) {
      const cat = classifyToolCategory(tc);
      if (cat === "shell") shell++;
      else if (cat === "write") write++;
      else if (cat === "read") read++;
      else if (cat === "upstream") upstream++;
      if (tc.status === "error" || tc.isError) errCnt++;
      else if (tc.status === "ok") okCnt++;
    }

    const unfilteredGlobal =
      targetFilter === "all" && !debouncedSearch && status === "all" && category === "all";

    if (!hasMore && category === "all" && status === "all") {
      return {
        serverExact: true,
        hasMore: false,
        all: calls.length,
        shell,
        write,
        read,
        upstream,
        statusAll: calls.length,
        error: errCnt,
        ok: okCnt,
      };
    }

    const out: ToolTabCounts = { serverExact: false, hasMore };
    if (unfilteredGlobal && totalStatsCount !== null) {
      out.all = totalStatsCount;
      out.statusAll = totalStatsCount;
    } else if (category === "all") {
      out.all = calls.length;
    } else {
      out[category] = calls.length;
    }

    if (status === "all" && out.statusAll === undefined) {
      out.statusAll = calls.length;
    } else if (status === "error") {
      out.error = calls.length;
    } else if (status === "ok") {
      out.ok = calls.length;
    }
    return out;
  }, [serverCounts, hasMore, calls, targetFilter, debouncedSearch, status, category, totalStatsCount]);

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
    counts,
    hasMore,
    loading,
    loadingMore,
    error,
    reload: loadFirstPage,
    loadMore,
  };
}
