import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { apiGet } from "../../lib/api";
import {
  applyLogCursorResponse,
  buildLogsQueryUrl,
  createLogCursorState,
  isSameLogFilter,
  resetLogCursorForFilter,
  type LogCursorState,
  type LogsApiPayload,
} from "../../lib/logCursor.mjs";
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
  serverInstanceKey?: string;
}) {
  const { toast, serverInstanceKey = "" } = opts;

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
  const reqSeqRef = useRef(0);
  const inspectorSeqRef = useRef(0);
  const logCursorRef = useRef<LogCursorState>(createLogCursorState());
  const lastInstanceKeyRef = useRef(serverInstanceKey);

  useEffect(() => {
    if (
      serverInstanceKey &&
      lastInstanceKeyRef.current &&
      serverInstanceKey !== lastInstanceKeyRef.current
    ) {
      inspectorSeqRef.current += 1;
      logCursorRef.current = resetLogCursorForFilter(logCursorRef.current, {
        sidsKey: logCursorRef.current.sidsKey,
      });
      setLogsText("");
    }
    if (serverInstanceKey) {
      lastInstanceKeyRef.current = serverInstanceKey;
    }
  }, [serverInstanceKey]);

  const loadAll = useCallback(
    async (silent = false) => {
      const seq = ++reqSeqRef.current;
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
        if (seq !== reqSeqRef.current) return;
        const now = Date.now();
        setTargets(Array.isArray(tRes?.targets) ? tRes.targets : []);
        setDefaultRoot(typeof tRes?.defaultRoot === "string" ? tRes.defaultRoot : "");
        setRawSessions(Array.isArray(sRes?.sessions) ? sRes.sessions : []);
        setRemoteNodes(Array.isArray(nRes?.nodes) ? nRes.nodes : []);
        setPendingKnocksCount(Array.isArray(nRes?.knocks) ? nRes.knocks.length : 0);
        setBgJobs(Array.isArray(jRes?.jobs) ? jRes.jobs : []);
        setJobsFetchedAt(now);
        setNowTick(now);
      } catch (err) {
        if (seq !== reqSeqRef.current) return;
        if (!silent) toast((err as Error).message, "error");
      } finally {
        if (seq === reqSeqRef.current) {
          setLoading(false);
        }
      }
    },
    [toast]
  );

  const loadInspectorData = useCallback(async (sids: string[], silent = false) => {
    const seq = ++inspectorSeqRef.current;
    const sidsKey = sids.join(",");
    if (!isSameLogFilter(logCursorRef.current, { sidsKey })) {
      logCursorRef.current = resetLogCursorForFilter(logCursorRef.current, { sidsKey });
      setLogsText("");
    }
    const logGen = logCursorRef.current.generation;
    const logsUrl = buildLogsQueryUrl(logCursorRef.current, 800);
    if (!silent) setLogBusy(true);
    try {
      const sidsParam = sids.length > 0 ? `&sids=${encodeURIComponent(sidsKey)}` : "";
      const [logsRes, callsRes] = await Promise.all([
        apiGet<LogsApiPayload>(logsUrl),
        apiGet<{ calls?: ToolCallRecord[] }>(`/api/tool-calls?limit=1200${sidsParam}`).catch(
          () => ({ calls: [] })
        ),
      ]);
      if (seq !== inspectorSeqRef.current) return;
      const nextCursor = applyLogCursorResponse(logCursorRef.current, logGen, logsRes, 2000);
      if (nextCursor !== logCursorRef.current) {
        logCursorRef.current = nextCursor;
        setLogsText(nextCursor.lines.join("\n"));
      }
      setToolCalls(callsRes.calls ?? []);
    } catch {
      // ignore transient polling failure
    } finally {
      if (!silent && seq === inspectorSeqRef.current) setLogBusy(false);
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
  pollInspector?: boolean;
  runningJobCount: number;
  hasActiveSubagents: boolean;
  setNowTick: (ms: number) => void;
  mouseEngagedRef: React.MutableRefObject<boolean>;
  loadAll: (silent?: boolean) => Promise<void>;
  loadInspectorData: (sids: string[], silent?: boolean) => Promise<void>;
}) {
  const {
    selectedSidsKey,
    pollInspector = true,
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
    if (pollInspector) {
      void loadInspectorData(sids, true);
    }
    const pollMs = runningJobCount > 0 ? 2200 : 3500;
    const timer = window.setInterval(() => {
      void loadAll(true);
      if (pollInspector && !mouseEngagedRef.current) {
        void loadInspectorData(sids, true);
      }
    }, pollMs);
    return () => window.clearInterval(timer);
  }, [loadAll, loadInspectorData, selectedSidsKey, pollInspector, runningJobCount, mouseEngagedRef]);
}
