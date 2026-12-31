import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { apiGet, apiPost } from "../../lib/api";
import type {
  BackgroundJobItem,
  JobKillResponse,
  JobOutputResponse,
} from "../../lib/api";
import { MAX_CLIENT_JOB_STREAM_CHARS, type JobStreamState } from "./workspaceTypes";

export interface JobStreamsController {
  expandedJobs: Record<string, boolean>;
  focusedJobId: string | null;
  jobStreams: Record<string, JobStreamState>;
  killingJobs: Record<string, boolean>;
  jobPreRefs: React.MutableRefObject<Record<string, HTMLPreElement | null>>;
  pullJobOutput: (jobId: string, fromOffset?: number) => Promise<void>;
  selectJob: (jobId: string | null) => void;
  expandJobAndPull: (jobId: string) => void;
  toggleJobExpand: (job: BackgroundJobItem) => void;
  handleKillJob: (job: BackgroundJobItem, e?: React.MouseEvent) => Promise<void>;
  setJobFollowBottom: (jobId: string, followBottom: boolean, scrollNow?: boolean) => void;
}

export function useJobStreams({
  bgJobs,
  onAfterKill,
  toast,
}: {
  bgJobs: BackgroundJobItem[];
  onAfterKill: () => Promise<void>;
  toast: (text: string, tone?: "info" | "success" | "error") => void;
}): JobStreamsController {
  const [expandedJobs, setExpandedJobs] = useState<Record<string, boolean>>({});
  const [focusedJobId, setFocusedJobId] = useState<string | null>(null);
  const [jobStreams, setJobStreams] = useState<Record<string, JobStreamState>>({});
  const [killingJobs, setKillingJobs] = useState<Record<string, boolean>>({});
  const jobStreamsRef = useRef<Record<string, JobStreamState>>({});
  jobStreamsRef.current = jobStreams;
  const bgJobsRef = useRef<BackgroundJobItem[]>(bgJobs);
  bgJobsRef.current = bgJobs;
  const jobPreRefs = useRef<Record<string, HTMLPreElement | null>>({});

  const pullJobOutput = useCallback(async (jobId: string, fromOffset?: number) => {
    const cur = jobStreamsRef.current[jobId];
    if (cur?.loading) return;
    const reqOffset = fromOffset !== undefined ? fromOffset : (cur?.nextOffset ?? 0);
    const meta = bgJobsRef.current.find((j) => j.jobId === jobId);
    const initialStatus: "running" | "exited" = meta?.status === "running" ? "running" : "exited";

    setJobStreams((prev) => ({
      ...prev,
      [jobId]: prev[jobId]
        ? { ...prev[jobId], loading: true }
        : {
            text: "",
            command: meta?.command,
            nextOffset: 0,
            totalBytes: meta?.totalBytes ?? 0,
            status: initialStatus,
            exitCode: meta?.exitCode,
            terminatedReason: meta?.terminatedReason,
            spillCapped: false,
            loading: true,
            followBottom: true,
          },
    }));

    try {
      const res = await apiGet<JobOutputResponse>(
        `/api/jobs/${encodeURIComponent(jobId)}/output?offset=${reqOffset}&maxBytes=65536`
      );
      setJobStreams((prev) => {
        const existing = prev[jobId];
        const baseText = reqOffset === 0 ? "" : (existing?.text ?? "");
        let combined = baseText + (res.output ?? "");
        if (combined.length > MAX_CLIENT_JOB_STREAM_CHARS) {
          combined =
            "[…前端仅保留最新 360 KB 实时输出缓冲，完整输出已落盘…]\n" +
            combined.slice(combined.length - MAX_CLIENT_JOB_STREAM_CHARS);
        }
        const follow = existing?.followBottom ?? true;
        if (follow && res.output) {
          window.requestAnimationFrame(() => {
            const pre = jobPreRefs.current[jobId];
            if (pre) pre.scrollTop = pre.scrollHeight;
          });
        }
        const nextOffset = res.nextOffset ?? reqOffset;
        const resolvedStatus = res.status ?? "exited";
        const noMoreExitedData =
          resolvedStatus !== "running" && nextOffset === reqOffset && !(res.output ?? "");
        const resolvedTotalBytes = noMoreExitedData
          ? nextOffset
          : (res.totalBytes ?? nextOffset);
        return {
          ...prev,
          [jobId]: {
            text: combined,
            command: res.command || existing?.command || meta?.command,
            nextOffset,
            totalBytes: resolvedTotalBytes,
            status: resolvedStatus,
            exitCode: res.exitCode,
            terminatedReason: res.terminatedReason,
            spillCapped: Boolean(res.spillCapped),
            loading: false,
            followBottom: follow,
          },
        };
      });
    } catch {
      // 进程已被回收或节点离线（404/502）时立即收敛为 exited，彻底消除 1.2s 无限轮询风暴
      setJobStreams((prev) => {
        const existing = prev[jobId];
        if (!existing) return prev;
        return {
          ...prev,
          [jobId]: {
            ...existing,
            status: "exited",
            totalBytes: existing.nextOffset,
            loading: false,
          },
        };
      });
    }
  }, []);

  const selectJob = useCallback((jobId: string | null) => {
    setFocusedJobId(jobId);
  }, []);

  const expandJobAndPull = useCallback(
    (jobId: string) => {
      setFocusedJobId(jobId);
      setExpandedJobs((prev) => ({ ...prev, [jobId]: true }));
      const existing = jobStreamsRef.current[jobId];
      void pullJobOutput(jobId, existing ? existing.nextOffset : 0);
    },
    [pullJobOutput]
  );

  const toggleJobExpand = useCallback(
    (job: BackgroundJobItem) => {
      setExpandedJobs((prev) => {
        const nextOpen = !prev[job.jobId];
        if (nextOpen) {
          const existing = jobStreamsRef.current[job.jobId];
          void pullJobOutput(job.jobId, existing ? existing.nextOffset : 0);
        }
        return { ...prev, [job.jobId]: nextOpen };
      });
    },
    [pullJobOutput]
  );

  const handleKillJob = useCallback(
    async (job: BackgroundJobItem, e?: React.MouseEvent) => {
      if (e) e.stopPropagation();
      setKillingJobs((prev) => ({ ...prev, [job.jobId]: true }));
      try {
        const res = await apiPost<JobKillResponse>(
          `/api/jobs/${encodeURIComponent(job.jobId)}/kill`,
          {}
        );
        toast(
          res.killed ? `已终止进程树 ${job.jobId}` : `进程 ${job.jobId} 已经结束`,
          "info"
        );
        await onAfterKill();
        if (expandedJobs[job.jobId] || focusedJobId === job.jobId) {
          const existing = jobStreamsRef.current[job.jobId];
          void pullJobOutput(job.jobId, existing ? existing.nextOffset : 0);
        }
      } catch (err) {
        toast((err as Error).message, "error");
      } finally {
        setKillingJobs((prev) => {
          const next = { ...prev };
          delete next[job.jobId];
          return next;
        });
      }
    },
    [expandedJobs, focusedJobId, onAfterKill, pullJobOutput, toast]
  );

  const setJobFollowBottom = useCallback(
    (jobId: string, followBottom: boolean, scrollNow = false) => {
      setJobStreams((prev) => {
        const cur = prev[jobId];
        if (!cur || cur.followBottom === followBottom) return prev;
        return {
          ...prev,
          [jobId]: { ...cur, followBottom },
        };
      });
      if (scrollNow) {
        const pre = jobPreRefs.current[jobId];
        if (pre) pre.scrollTop = pre.scrollHeight;
      }
    },
    []
  );

  const expandedJobIdsKey = useMemo(
    () =>
      Object.entries(expandedJobs)
        .filter(([, open]) => open)
        .map(([jid]) => jid)
        .sort()
        .join("|"),
    [expandedJobs]
  );

  useEffect(() => {
    if (!expandedJobIdsKey) return;
    const openIds = expandedJobIdsKey.split("|").filter(Boolean);
    const timer = window.setInterval(() => {
      for (const jid of openIds) {
        const st = jobStreamsRef.current[jid];
        if (!st) {
          void pullJobOutput(jid, 0);
        } else if (
          !st.loading &&
          (st.status === "running" || st.nextOffset < st.totalBytes)
        ) {
          void pullJobOutput(jid, st.nextOffset);
        }
      }
    }, 1200);
    return () => window.clearInterval(timer);
  }, [expandedJobIdsKey, pullJobOutput]);

  return {
    expandedJobs,
    focusedJobId,
    jobStreams,
    killingJobs,
    jobPreRefs,
    pullJobOutput,
    selectJob,
    expandJobAndPull,
    toggleJobExpand,
    handleKillJob,
    setJobFollowBottom,
  };
}
