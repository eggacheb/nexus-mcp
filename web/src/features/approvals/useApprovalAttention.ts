import { useCallback, useEffect, useRef, useState } from "react";
import {
  decideApproval,
  fetchApprovals,
  type ApprovalDecisionKind,
  type PendingApprovalItem,
  type StatusPayload,
} from "../../lib/api";

export interface ApprovalAttentionController {
  pending: PendingApprovalItem[];
  activeGrants: number;
  approvalsOk: boolean;
  approvalsError: string | null;
  minimized: boolean;
  setMinimized: (v: boolean) => void;
  decidingId: string | null;
  nowMs: number;
  handleDecide: (
    id: string,
    decision: ApprovalDecisionKind,
    note?: string
  ) => Promise<void>;
  refreshApprovals: () => Promise<void>;
}

export function useApprovalAttention({
  status,
  toast,
  onAfterDecision,
}: {
  status: StatusPayload | null;
  toast: (msg: string, tone?: "info" | "success" | "error") => void;
  onAfterDecision?: () => void;
}): ApprovalAttentionController {
  const [pending, setPending] = useState<PendingApprovalItem[]>([]);
  const [activeGrants, setActiveGrants] = useState(0);
  const [approvalsOk, setApprovalsOk] = useState(false);
  const [approvalsError, setApprovalsError] = useState<string | null>(null);
  const [minimized, setMinimized] = useState(false);
  const [decidingId, setDecidingId] = useState<string | null>(null);
  const [nowMs, setNowMs] = useState<number>(() => Date.now());

  const lastSeenSeqRef = useRef<number>(0);
  const lastInstanceKeyRef = useRef<string>("");
  const savedTitleRef = useRef<string>("");

  // 服务端原地热更新或重启后内存序号从 1 重新递增，检测到实例变更立即归零游标
  const serverInstanceKey = status ? `${status.pid ?? 0}:${status.startedAt ?? ""}` : "";
  useEffect(() => {
    if (!serverInstanceKey) return;
    if (
      lastInstanceKeyRef.current &&
      lastInstanceKeyRef.current !== serverInstanceKey
    ) {
      lastSeenSeqRef.current = 0;
    }
    lastInstanceKeyRef.current = serverInstanceKey;
  }, [serverInstanceKey]);

  const refreshSeqRef = useRef(0);
  const refreshApprovals = useCallback(async () => {
    const seq = ++refreshSeqRef.current;
    try {
      const snap = await fetchApprovals();
      if (seq !== refreshSeqRef.current) return;
      const nextPending = snap.pending ?? [];
      setPending(nextPending);
      setActiveGrants(snap.activeGrants ?? 0);
      setApprovalsOk(true);
      setApprovalsError(null);
      setNowMs(Date.now());

      if (nextPending.length === 0) {
        setMinimized(false);
        return;
      }

      const maxSeq = Math.max(...nextPending.map((p) => p.seq));
      if (maxSeq > lastSeenSeqRef.current) {
        const newest = nextPending.find((p) => p.seq === maxSeq) ?? nextPending[0];
        lastSeenSeqRef.current = maxSeq;
        setMinimized(false);

        if (
          typeof window !== "undefined" &&
          typeof document !== "undefined" &&
          document.hidden &&
          "Notification" in window &&
          Notification.permission === "granted" &&
          newest
        ) {
          try {
            const n = new Notification("Nexus MCP 高危命令待授权", {
              body: `${newest.commandSummary}（${newest.matchedRule}）`,
              tag: `nexus-approval-${newest.seq}`,
            });
            n.onclick = () => {
              window.focus();
              n.close();
            };
          } catch {
            // ignore notification errors
          }
        }
      }
    } catch (err) {
      if (seq !== refreshSeqRef.current) return;
      setApprovalsOk(false);
      setApprovalsError(err instanceof Error ? err.message : String(err || "连接失败"));
    }
  }, []);

  const statusSeq = status?.pendingApprovalLatestSeq ?? 0;
  const statusCount = status?.pendingApprovalsCount ?? 0;
  useEffect(() => {
    if (statusCount > 0 || statusSeq > lastSeenSeqRef.current) {
      void refreshApprovals();
    }
  }, [statusCount, statusSeq, refreshApprovals]);

  useEffect(() => {
    void refreshApprovals();
    const intervalMs = pending.length > 0 ? 1500 : 2400;
    const timer = window.setInterval(() => {
      void refreshApprovals();
    }, intervalMs);
    return () => window.clearInterval(timer);
  }, [pending.length, refreshApprovals]);

  useEffect(() => {
    if (pending.length === 0) {
      if (
        savedTitleRef.current &&
        (document.title.startsWith("【待授权") || document.title.startsWith("⚠️"))
      ) {
        document.title = savedTitleRef.current;
      }
      savedTitleRef.current = "";
      return;
    }

    setNowMs(Date.now());
    if (
      !savedTitleRef.current &&
      !document.title.startsWith("【待授权") &&
      !document.title.startsWith("⚠️")
    ) {
      savedTitleRef.current = document.title;
    }

    let tick = 0;
    const timer = window.setInterval(() => {
      setNowMs(Date.now());
      tick += 1;
      const base = savedTitleRef.current || "Nexus MCP 面板";
      document.title =
        tick % 8 < 4
          ? `【待授权 · ${pending.length}】${base}`
          : `⚠️ 请确认高危命令 · ${base}`;
    }, 250);

    return () => {
      window.clearInterval(timer);
      if (
        savedTitleRef.current &&
        (document.title.startsWith("【待授权") || document.title.startsWith("⚠️"))
      ) {
        document.title = savedTitleRef.current;
      }
    };
  }, [pending.length]);

  const handleDecide = useCallback(
    async (id: string, decision: ApprovalDecisionKind, note?: string) => {
      setDecidingId(id);
      try {
        const snap = await decideApproval(id, decision, note);
        setPending(snap.pending ?? []);
        setActiveGrants(snap.activeGrants ?? 0);
        setNowMs(Date.now());
        const msg =
          decision === "allow_once"
            ? "已批准本次命令执行"
            : decision === "allow_session"
              ? "已批准，并在当前工作区 30 分钟内放行同类规则"
              : "已拒绝执行该高危命令";
        toast(msg, decision === "deny" ? "info" : "success");
        onAfterDecision?.();
      } catch (err) {
        toast((err as Error).message, "error");
        await refreshApprovals();
      } finally {
        setDecidingId(null);
      }
    },
    [onAfterDecision, refreshApprovals, toast]
  );

  return {
    pending,
    activeGrants,
    approvalsOk,
    approvalsError,
    minimized,
    setMinimized,
    decidingId,
    nowMs,
    handleDecide,
    refreshApprovals,
  };
}
