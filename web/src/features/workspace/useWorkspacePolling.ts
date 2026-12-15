import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { apiGet } from "../../lib/api";
import type {
  BackgroundJobItem,
  JobsListResponse,
  NodeItem,
  NodesSnapshot,
  SessionItem,
  TargetItem,
  TargetsResponse,
  ToolCallRecord,
} from "../../lib/api";

export function useWorkspacePolling(opts: {
  toast: (msg: string, tone?: "info" | "success" | "error") => void;
}) {
  const { toast } = opts;

  const [targets, setTargets] = useState<TargetItem[]>([]);
  const [defaultRoot, setDefaultRoot] = useState("");
  const [rawSessions, setRawSessions] = useState<SessionItem[]>([]);
  const [logsText, setLogsText] = useState("");
  const [toolCalls, setToolCalls] = useState<ToolCallRecord[]>([]);
  const [loading, setLoading] = useState(true);
  const [bgJobs, setBgJobs] = useState<BackgroundJobItem[]>([]);
  const [jobsFetchedAt, setJobsFetchedAt] = useState<number>(() => Date.now());
  const [nowTick, setNowTick] = useState<number>(() => Date.now());
  const [logBusy, setLogBusy] = useState(false);
  const [remoteNodes, setRemoteNodes] = useState<NodeItem[]>([]);
  const [pendingKnocksCount, setPendingKnocksCount] = useState(0);
  const mouseEngagedRef = useRef(false);

  const loadAll = useCallback(
    async (silent = false) => {
      try {
        const [tRes, sRes, nRes, jRes] = await Promise.all([
          apiGet<TargetsResponse>("/api/targets"),
          apiGet<{ sessions: SessionItem[] }>("/api/sessions"),
          apiGet<NodesSnapshot>("/api/nodes").catch(() => ({
            nodes: [],
            knocks: [],
            hubUrl: "",
            lanUrls: [],
          })),
          apiGet<JobsListResponse>("/api/jobs").catch(() => ({
            runningCount: 0,
            jobs: [],
          })),
        ]);
        const now = Date.now();
        setTargets(tRes.targets ?? []);
        setDefaultRoot(tRes.defaultRoot ?? "");
        setRawSessions(sRes.sessions ?? []);
        setRemoteNodes(nRes.nodes ?? []);
        setPendingKnocksCount((nRes.knocks ?? []).length);
        setBgJobs(jRes.jobs ?? []);
        setJobsFetchedAt(now);
        setNowTick(now);
      } catch (err) {
        if (!silent) toast((err as Error).message, "error");
      } finally {
        setLoading(false);
      }
    },
    [toast]
  );

  const loadInspectorData = useCallback(async (sids: string[], silent = false) => {
    if (!silent) setLogBusy(true);
    try {
      const sidsParam = sids.length > 0 ? `&sids=${encodeURIComponent(sids.join(","))}` : "";
      const [logsRes, callsRes] = await Promise.all([
        apiGet<{ lines?: string[]; text?: string }>(`/api/logs?limit=800${sidsParam}`),
        apiGet<{ calls?: ToolCallRecord[] }>(`/api/tool-calls?limit=500${sidsParam}`).catch(
          () => ({ calls: [] })
        ),
      ]);
      setLogsText(logsRes.lines ? logsRes.lines.join("\n") : (logsRes.text ?? ""));
      setToolCalls(callsRes.calls ?? []);
    } catch {
      // ignore transient polling failure
    } finally {
      if (!silent) setLogBusy(false);
    }
  }, []);

  const globalRunningJobs = useMemo(
    () => bgJobs.filter((j) => j.status === "running"),
    [bgJobs]
  );

  return {
    targets,
    defaultRoot,
    rawSessions,
    logsText,
    toolCalls,
    loading,
    bgJobs,
    jobsFetchedAt,
    nowTick,
    setNowTick,
    logBusy,
    remoteNodes,
    pendingKnocksCount,
    mouseEngagedRef,
    globalRunningJobs,
    loadAll,
    loadInspectorData,
  };
}

export function useWorkspaceAutoSync(opts: {
  selectedSidsKey: string;
  runningJobCount: number;
  hasActiveSubagents: boolean;
  setNowTick: (ms: number) => void;
  mouseEngagedRef: React.MutableRefObject<boolean>;
  loadAll: (silent?: boolean) => Promise<void>;
  loadInspectorData: (sids: string[], silent?: boolean) => Promise<void>;
}) {
  const {
    selectedSidsKey,
    runningJobCount,
    hasActiveSubagents,
    setNowTick,
    mouseEngagedRef,
    loadAll,
    loadInspectorData,
  } = opts;

  useEffect(() => {
    if (runningJobCount === 0 && !hasActiveSubagents) return;
    const t = window.setInterval(() => setNowTick(Date.now()), 1000);
    return () => window.clearInterval(t);
  }, [runningJobCount, hasActiveSubagents, setNowTick]);

  useEffect(() => {
    const sids = selectedSidsKey ? selectedSidsKey.split(",") : [];
    void loadAll();
    void loadInspectorData(sids, true);
    const pollMs = runningJobCount > 0 ? 2200 : 3500;
    const timer = window.setInterval(() => {
      void loadAll(true);
      if (!mouseEngagedRef.current) {
        void loadInspectorData(sids, true);
      }
    }, pollMs);
    return () => window.clearInterval(timer);
  }, [loadAll, loadInspectorData, selectedSidsKey, runningJobCount, mouseEngagedRef]);
}
