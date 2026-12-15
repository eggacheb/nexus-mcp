import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  fetchHistorySessions,
  sessionCreatedAtMs,
  type BackgroundJobItem,
  type SessionItem,
  type TargetItem,
} from "../../lib/api";
import {
  buildLogicalSessions,
  buildSubagentLookup,
  normalizeLaneForSession,
} from "./sessionClustering";
import type { JobStreamsController } from "./useJobStreams";
import {
  DEFAULT_WORKSPACE_ID,
  type AgentLaneFilter,
  type InspectorTab,
  type JobsScopeMode,
  type LogicalSession,
  type MainView,
  type Selection,
} from "./workspaceTypes";
import { computeJobLiveElapsed, formatPath, shortSid } from "./workspaceUtils";

export function useWorkspaceDerived(opts: {
  loading: boolean;
  targets: TargetItem[];
  defaultRoot: string;
  rawSessions: SessionItem[];
  bgJobs: BackgroundJobItem[];
  globalRunningJobs: BackgroundJobItem[];
  nowTick: number;
  jobsFetchedAt: number;
  customTitles: Record<string, string>;
  pinnedIds: string[];
  isSessionPinned: (s: LogicalSession) => boolean;
  focusActive: boolean;
  selection: Selection;
  setSelection: (s: Selection) => void;
  agentFilter: AgentLaneFilter;
  setMainView: (v: MainView) => void;
  setJobsScope: (s: JobsScopeMode) => void;
  setInspectorTab: (t: InspectorTab) => void;
  jobController: JobStreamsController;
  historyRefreshEpoch: number;
}) {
  const {
    loading, targets, defaultRoot, rawSessions, bgJobs, globalRunningJobs,
    nowTick, jobsFetchedAt, customTitles, pinnedIds, isSessionPinned,
    focusActive, selection, setSelection, agentFilter, setMainView,
    setJobsScope, setInspectorTab, jobController, historyRefreshEpoch,
  } = opts;

  const [archivedSessionsCount, setArchivedSessionsCount] = useState(0);
  const targetMap = useMemo(() => new Map(targets.map((t) => [t.id, t])), [targets]);
  const validTargetIds = useMemo(() => new Set(targets.map((t) => t.id)), [targets]);
  const pinnedSet = useMemo(() => new Set(pinnedIds), [pinnedIds]);
  const firstSeenAtRef = useRef<Map<string, number>>(new Map());

  useEffect(() => {
    let cancelled = false;
    void fetchHistorySessions({ state: "archived", limit: 600 })
      .then((res) => {
        if (cancelled) return;
        const clustered = buildLogicalSessions(
          res.sessions ?? [],
          validTargetIds,
          customTitles,
          pinnedSet,
          firstSeenAtRef.current,
          { preserveHistoricalTargets: true }
        );
        setArchivedSessionsCount(clustered.filter((s) => s.archived).length);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [historyRefreshEpoch, validTargetIds, customTitles, pinnedSet]);

  const logicalSessions = useMemo(() => {
    const map = firstSeenAtRef.current;
    for (const s of rawSessions) {
      const ts = sessionCreatedAtMs(s);
      if (ts > 0) {
        const prev = map.get(s.sessionId);
        if (!prev || ts < prev) map.set(s.sessionId, ts);
      }
    }
    return buildLogicalSessions(rawSessions, validTargetIds, customTitles, pinnedSet, map);
  }, [rawSessions, validTargetIds, customTitles, pinnedSet]);

  const activeLogicalCount = useMemo(
    () => logicalSessions.filter((s) => s.active).length,
    [logicalSessions]
  );

  const selectedSession = useMemo(
    () =>
      selection?.kind === "session"
        ? logicalSessions.find(
            (s) =>
              s.id === selection.id ||
              s.sids.includes(selection.id) ||
              shortSid(s.id) === selection.id ||
              s.sids.some((sid) => shortSid(sid) === selection.id)
          ) ?? null
        : null,
    [selection, logicalSessions]
  );

  useEffect(() => {
    if (loading) return;
    if (selection) {
      if (selection.kind === "compose") {
        if (
          selection.targetId !== null &&
          selection.targetId !== DEFAULT_WORKSPACE_ID &&
          !targets.some((t) => t.id === selection.targetId)
        ) {
          setSelection({ kind: "compose", targetId: null });
        }
        return;
      }
      if (
        selection.kind === "workspace" &&
        (selection.id === DEFAULT_WORKSPACE_ID || targets.some((t) => t.id === selection.id))
      ) {
        return;
      }
      if (selection.kind === "session") {
        const matched = logicalSessions.find(
          (s) =>
            s.id === selection.id ||
            s.sids.includes(selection.id) ||
            shortSid(s.id) === selection.id ||
            s.sids.some((sid) => shortSid(sid) === selection.id)
        );
        if (matched) {
          if (matched.id !== selection.id) setSelection({ kind: "session", id: matched.id });
          return;
        }
      }
    }
    if (logicalSessions.length > 0) {
      setSelection({ kind: "session", id: logicalSessions[0].id });
    } else {
      setSelection({ kind: "workspace", id: DEFAULT_WORKSPACE_ID });
    }
  }, [loading, targets, logicalSessions, selection, setSelection]);

  const selectedWorkspaceProject = useMemo(() => {
    if (selection?.kind === "workspace") {
      return selection.id === DEFAULT_WORKSPACE_ID ? null : targetMap.get(selection.id) ?? null;
    }
    if (selection?.kind === "compose") {
      return selection.targetId && selection.targetId !== DEFAULT_WORKSPACE_ID
        ? targetMap.get(selection.targetId) ?? null
        : null;
    }
    return selectedSession?.targetId ? targetMap.get(selectedSession.targetId) ?? null : null;
  }, [selection, selectedSession, targetMap]);

  const effectiveAgentFilter: AgentLaneFilter = useMemo(
    () => normalizeLaneForSession(selectedSession, agentFilter),
    [selectedSession, agentFilter]
  );

  const subagentLookup = useMemo(() => buildSubagentLookup(logicalSessions), [logicalSessions]);

  const longestGlobalRunningMs = useMemo(() => {
    if (globalRunningJobs.length === 0) return 0;
    return Math.max(
      ...globalRunningJobs.map((j) => computeJobLiveElapsed(j, nowTick, jobsFetchedAt))
    );
  }, [globalRunningJobs, nowTick, jobsFetchedAt]);

  const sessionAllJobs = useMemo(() => {
    if (!selectedSession) return [];
    const sidSet = new Set(selectedSession.sids);
    const shortSet = new Set(selectedSession.sids.map(shortSid));
    return bgJobs.filter((j) => {
      if (j.sessionId) return sidSet.has(j.sessionId) || shortSet.has(shortSid(j.sessionId));
      if (selectedSession.targetId) {
        return j.targetId === selectedSession.targetId || j.scope === selectedSession.targetId;
      }
      return !j.targetId;
    });
  }, [bgJobs, selectedSession]);

  const sessionRunningJobs = useMemo(
    () => sessionAllJobs.filter((j) => j.status === "running"),
    [sessionAllJobs]
  );

  const jumpToRunningJobs = useCallback(
    (preferGlobalStage = false) => {
      const targetJob = sessionRunningJobs[0] ?? globalRunningJobs[0] ?? bgJobs[0];
      if (targetJob) jobController.expandJobAndPull(targetJob.jobId);
      if (preferGlobalStage || !selectedSession) {
        if (targetJob?.sessionId && !preferGlobalStage) {
          const owner = logicalSessions.find((s) =>
            s.sids.some(
              (sid) =>
                sid === targetJob.sessionId ||
                shortSid(sid) === shortSid(targetJob.sessionId ?? "")
            )
          );
          if (owner) {
            setMainView("workspace");
            setSelection({ kind: "session", id: owner.id });
            setJobsScope("session");
            setInspectorTab("jobs");
            return;
          }
        }
        setMainView("jobs");
        return;
      }
      setMainView("workspace");
      setJobsScope(
        sessionRunningJobs.length === 0 && globalRunningJobs.length > 0 ? "global" : "session"
      );
      setInspectorTab("jobs");
    },
    [
      sessionRunningJobs, globalRunningJobs, bgJobs, selectedSession, logicalSessions,
      jobController, setMainView, setSelection, setJobsScope, setInspectorTab,
    ]
  );

  const resolveSessionWorkspacePath = useCallback(
    (s: LogicalSession): string => {
      const proj = s.targetId ? targetMap.get(s.targetId) : null;
      return formatPath(proj ? proj.path : defaultRoot);
    },
    [targetMap, defaultRoot]
  );

  const dormantUnpinnedSessions = useMemo(
    () => logicalSessions.filter((s) => !s.active && !isSessionPinned(s)),
    [logicalSessions, isSessionPinned]
  );

  const activeWorkspaceFolderId = selection?.kind === "workspace" ? selection.id : null;
  const activeWorkspaceChildren = useMemo(() => {
    if (!activeWorkspaceFolderId) return [];
    return logicalSessions.filter((s) => {
      if (focusActive && !s.active) return false;
      const folderKey =
        s.targetId && targetMap.has(s.targetId) ? s.targetId : DEFAULT_WORKSPACE_ID;
      return folderKey === activeWorkspaceFolderId;
    });
  }, [activeWorkspaceFolderId, logicalSessions, focusActive, targetMap]);

  return {
    archivedSessionsCount,
    setArchivedSessionsCount,
    targetMap,
    validTargetIds,
    pinnedSet,
    logicalSessions,
    activeLogicalCount,
    selectedSession,
    selectedWorkspaceProject,
    effectiveAgentFilter,
    subagentLookup,
    longestGlobalRunningMs,
    sessionAllJobs,
    sessionRunningJobs,
    jumpToRunningJobs,
    resolveSessionWorkspacePath,
    dormantUnpinnedSessions,
    activeWorkspaceFolderId,
    activeWorkspaceChildren,
  };
}
