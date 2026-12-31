import { useCallback, useEffect, useRef, useState } from "react";
import {
  decideApproval,
  fetchApprovals,
  type ApprovalDecisionKind,
  type PendingApprovalItem,
  type StatusPayload,
} from "../../lib/api";
import { resolveSandboxAccessLevel } from "./ApprovalPromptContent";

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

export type ApprovalPreviewMode = "1" | "urgent" | "sandbox" | "sensitive" | "single" | "all";

export function getApprovalPreviewMode(): ApprovalPreviewMode | null {
  if (!import.meta.env.DEV || typeof window === "undefined") return null;
  try {
    const val = new URLSearchParams(window.location.search).get("preview_approval");
    if (
      val === "1" ||
      val === "urgent" ||
      val === "sandbox" ||
      val === "sensitive" ||
      val === "single" ||
      val === "all"
    ) {
      return val;
    }
    return null;
  } catch {
    return null;
  }
}

export function isApprovalPreviewMode(): boolean {
  return getApprovalPreviewMode() !== null;
}

function createPreviewApprovals(): PendingApprovalItem[] {
  const now = Date.now();
  const mode = getApprovalPreviewMode() ?? "1";
  const urgent = mode === "urgent";
  const ttl1 = urgent ? 15_000 : 114_000;
  const ttl2 = urgent ? 18_000 : 96_000;

  const cmdLongSubagent: PendingApprovalItem = {
    id: "preview-appr-1",
    seq: 1,
    createdAtMs: now - 6_000,
    expiresAtMs: now + ttl1,
    remainingMs: ttl1,
    toolName: "bash",
    sessionId: "preview-session-1",
    sid: "8c316a0d",
    agentRole: "visual-mathml-css",
    isSubagent: true,
    nodeId: "local",
    nodeLabel: "本机主控",
    targetId: "prj_electron",
    targetLabel: "electron",
    cwd: "D:/Github/electron",
    shellKind: "git-bash",
    command:
      "python dist/cr161/src/third_party/blink/renderer/build/scripts/make_settings.py dist/cr161/src/third_party/blink/renderer/core/frame/settings.json5 --output_dir /tmp/wv3_ms_v && ls -l /tmp/wv3_ms_v && rm -rf /tmp/wv3_ms_v",
    commandSummary: "rm -rf /tmp/wv3_ms_v",
    matchedRule: "递归强制删除 (rm -rf)",
    reason: "递归强制删除 (rm -rf)（rm 同时携带递归与强制标记，将无确认删除目标目录树或文件。）",
    hits: [
      {
        rule: "递归强制删除 (rm -rf)",
        executable: "rm",
        why: "rm 同时携带递归与强制标记",
        segment: "rm -rf /tmp/wv3_ms_v",
      },
    ],
  };

  const cmdShortMain: PendingApprovalItem = {
    id: "preview-appr-2",
    seq: 2,
    createdAtMs: now - 2_000,
    expiresAtMs: now + ttl2,
    remainingMs: ttl2,
    toolName: "bash",
    sessionId: "preview-session-2",
    sid: "f4ed676e",
    isSubagent: false,
    nodeId: "local",
    nodeLabel: "本机主控",
    targetId: "prj_nexus",
    targetLabel: "nexus-mcp",
    cwd: "D:/Github/nexus-mcp",
    shellKind: "git-bash",
    command: "git reset --hard HEAD~2",
    commandSummary: "git reset --hard HEAD~2",
    matchedRule: "强制重置工作树 (git reset --hard)",
    reason: "强制重置工作树 (git reset --hard)（将永久丢弃未提交的本地修改。）",
    hits: [
      {
        rule: "强制重置工作树 (git reset --hard)",
        executable: "git",
        why: "丢弃未提交更改",
        segment: "git reset --hard HEAD~2",
      },
    ],
  };

  const sandboxReadShort: PendingApprovalItem = {
    id: "preview-sandbox-1",
    seq: 3,
    kind: "sandbox_access",
    createdAtMs: now - 4_000,
    expiresAtMs: now + ttl1,
    remainingMs: ttl1,
    toolName: "read",
    sessionId: "preview-session-sandbox",
    sid: "6040c26e",
    isSubagent: false,
    nodeId: "local",
    nodeLabel: "本机主控",
    targetId: "demo",
    targetLabel: "demo",
    cwd: "D:/workspace/demo",
    shellKind: "read",
    command: "read D:/projects/docs/README.md",
    commandSummary: "read D:/projects/docs/README.md",
    matchedRule: "跨目录读取授权",
    reason: "目标路径超出当前工作区沙箱",
    hits: [],
    targetPath: "D:/projects/docs/README.md",
    grantScope: "D:/projects/docs",
    writeRequired: false,
    execRequired: false,
    exactScopeOnly: false,
    canPersist: true,
    isSensitive: false,
    riskLevel: "normal",
  };

  const sandboxWriteLong: PendingApprovalItem = {
    id: "preview-sandbox-2",
    seq: 4,
    kind: "sandbox_access",
    createdAtMs: now - 2_000,
    expiresAtMs: now + ttl2,
    remainingMs: ttl2,
    toolName: "write",
    sessionId: "preview-session-sandbox-2",
    sid: "8c316a0d",
    agentRole: "code-refactor",
    isSubagent: true,
    nodeId: "local",
    nodeLabel: "本机主控",
    targetId: "nexus-mcp",
    targetLabel: "nexus-mcp",
    cwd: "D:/projects/nexus-mcp",
    shellKind: "write",
    command: "write D:/projects/docs/src/components/editor/toolbar.tsx",
    commandSummary: "write D:/projects/docs/src/components/editor/toolbar.tsx",
    matchedRule: "跨目录写入授权",
    reason: "写入目标超出当前工作区沙箱",
    hits: [],
    targetPath: "D:/projects/docs/src/components/editor/toolbar.tsx",
    grantScope: "D:/projects/docs",
    writeRequired: true,
    execRequired: false,
    exactScopeOnly: false,
    canPersist: true,
    isSensitive: false,
    riskLevel: "normal",
  };

  const sandboxExactRemote: PendingApprovalItem = {
    id: "preview-sandbox-3",
    seq: 5,
    kind: "sandbox_access",
    createdAtMs: now - 1_000,
    expiresAtMs: now + ttl2,
    remainingMs: ttl2,
    toolName: "bash",
    sessionId: "preview-session-sandbox-3",
    sid: "19af7c02",
    isSubagent: false,
    nodeId: "node-win-02",
    nodeLabel: "办公机 · Win11",
    targetId: "prj_ops",
    targetLabel: "ops-scripts",
    cwd: "D:/ops/scripts",
    shellKind: "bash",
    command: "bash C:/",
    commandSummary: "bash C:/",
    matchedRule: "跨目录执行授权",
    reason: "磁盘根目录仅支持精准路径放行",
    hits: [],
    targetPath: "C:/",
    grantScope: "C:/",
    writeRequired: false,
    execRequired: true,
    exactScopeOnly: true,
  };

  const sandboxSensitive: PendingApprovalItem = {
    id: "preview-sandbox-sensitive",
    seq: 6,
    kind: "sandbox_access",
    createdAtMs: now - 1_500,
    expiresAtMs: now + ttl1,
    remainingMs: ttl1,
    toolName: "read",
    sessionId: "preview-session-sensitive",
    sid: "9b41e82a",
    isSubagent: false,
    nodeId: "local",
    nodeLabel: "本机主控",
    targetId: "prj_nexus",
    targetLabel: "nexus-mcp",
    cwd: "D:/Github/nexus-mcp",
    shellKind: "read",
    command: "read C:/Users/Administrator/.ssh/id_ed25519",
    commandSummary: "read C:/Users/Administrator/.ssh/id_ed25519",
    matchedRule: "敏感路径访问授权",
    reason: "目标路径命中高危敏感目录规则（仅支持单次精确放行）",
    hits: [],
    targetPath: "C:/Users/Administrator/.ssh/id_ed25519",
    grantScope: "C:/Users/Administrator/.ssh/id_ed25519",
    writeRequired: false,
    execRequired: false,
    exactScopeOnly: true,
    isSensitive: true,
    riskLevel: "critical",
    sensitiveReason: "路径位于 .ssh 密钥目录，可能包含私钥或系统敏感凭据，请仔细核对后再决定是否放行",
    canPersist: false,
  };

  if (mode === "sensitive") {
    return [sandboxSensitive];
  }
  if (mode === "all") {
    return [
      sandboxSensitive,
      cmdLongSubagent,
      cmdShortMain,
      sandboxReadShort,
      sandboxWriteLong,
      sandboxExactRemote,
    ];
  }
  if (mode === "sandbox") {
    return [sandboxReadShort, sandboxWriteLong, sandboxSensitive, sandboxExactRemote];
  }
  if (mode === "single") {
    return [cmdLongSubagent];
  }
  return [cmdLongSubagent, cmdShortMain];
}

const DECIDED_ID_TTL_MS = 5_000;

function normalizeScopePrefix(raw?: string | null): string {
  if (!raw) return "";
  return raw.replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
}

function isCoveredByOptimisticScope(candidate: PendingApprovalItem, target: PendingApprovalItem): boolean {
  if (candidate.id === target.id) return true;
  if (target.kind !== "sandbox_access" || candidate.kind !== "sandbox_access") return false;
  if (target.isSensitive || target.exactScopeOnly || candidate.isSensitive || candidate.exactScopeOnly) return false;
  if (candidate.nodeId !== target.nodeId) return false;
  const scope = normalizeScopePrefix(target.grantScope);
  const candPath = normalizeScopePrefix(candidate.targetPath || candidate.grantScope);
  if (!scope || !candPath) return false;
  return candPath === scope || candPath.startsWith(scope + "/");
}

function pruneDecidedIds(map: Map<string, number>, now: number): void {
  for (const [id, ts] of map.entries()) {
    if (now - ts >= DECIDED_ID_TTL_MS) map.delete(id);
  }
}
export function useApprovalAttention({
  status,
  toast,
  onAfterDecision,
  onOptimisticEmpty,
}: {
  status: StatusPayload | null;
  toast: (msg: string, tone?: "info" | "success" | "error") => void;
  onAfterDecision?: () => void;
  onOptimisticEmpty?: () => void;
}): ApprovalAttentionController {
  const previewMode = isApprovalPreviewMode();
  const [pending, setPending] = useState<PendingApprovalItem[]>(() =>
    previewMode ? createPreviewApprovals() : []
  );
  const [activeGrants, setActiveGrants] = useState(0);
  const [approvalsOk, setApprovalsOk] = useState(previewMode);
  const [approvalsError, setApprovalsError] = useState<string | null>(null);
  const [minimized, setMinimized] = useState(false);
  const [decidingId] = useState<string | null>(null);
  const [nowMs, setNowMs] = useState<number>(() => Date.now());

  const lastSeenSeqRef = useRef<number>(0);
  const lastInstanceKeyRef = useRef<string>("");
  const savedTitleRef = useRef<string>("");
  const pendingRef = useRef<PendingApprovalItem[]>(pending);
  pendingRef.current = pending;
  const decidedIdsRef = useRef<Map<string, number>>(new Map());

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
    if (previewMode) {
      setApprovalsOk(true);
      setApprovalsError(null);
      setNowMs(Date.now());
      return;
    }
    const seq = ++refreshSeqRef.current;
    try {
      const snap = await fetchApprovals();
      if (seq !== refreshSeqRef.current) return;
      const now = Date.now();
      pruneDecidedIds(decidedIdsRef.current, now);
      const nextPending = (snap.pending ?? []).filter((p) => !decidedIdsRef.current.has(p.id));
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
            const sandboxLevel =
              newest.kind === "sandbox_access"
                ? resolveSandboxAccessLevel(newest)
                : null;
            const notifTitle =
              newest.kind === "sandbox_access"
                ? sandboxLevel === "exec"
                  ? "Nexus MCP 跨目录命令执行待授权"
                  : sandboxLevel === "write"
                    ? "Nexus MCP 跨目录写入待授权"
                    : "Nexus MCP 跨目录只读待授权"
                : "Nexus MCP 高危命令待授权";
            const n = new Notification(notifTitle, {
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
          : `⚠️ 请确认授权请求 · ${base}`;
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
      const targetItem = pendingRef.current.find((item) => item.id === id);
      const isSandbox = targetItem?.kind === "sandbox_access";
      const sandboxLevel =
        isSandbox && targetItem ? resolveSandboxAccessLevel(targetItem) : null;
      const sandboxActionNoun =
        sandboxLevel === "exec"
          ? "跨目录命令执行"
          : sandboxLevel === "write"
            ? "跨目录写入"
            : "跨目录只读";
      const sandboxSessionVerb =
        sandboxLevel === "exec"
          ? "在该范围执行命令"
          : sandboxLevel === "write"
            ? "在该范围读写文件"
            : "只读访问该范围";

      if (previewMode) {
        setPending((prev) => prev.filter((item) => item.id !== id));
        setNowMs(Date.now());
        const msg = isSandbox
          ? decision === "allow_once"
            ? `预览：已模拟批准本次${sandboxActionNoun}`
            : decision === "allow_permanent"
              ? "预览：已模拟永久加入信任目录"
              : decision === "allow_session"
                ? `预览：已模拟 30 分钟内允许${sandboxSessionVerb}`
                : `预览：已模拟拒绝${sandboxActionNoun}`
          : decision === "allow_once"
            ? "预览：已模拟批准本次执行"
            : decision === "allow_permanent"
              ? "预览：已模拟永久加入信任目录"
              : decision === "allow_session"
                ? "预览：已模拟 30 分钟内允许同类"
                : "预览：已模拟拒绝执行";
        toast(msg, decision === "deny" ? "info" : "success");
        return;
      }
      const now = Date.now();
      pruneDecidedIds(decidedIdsRef.current, now);
      const canCascade = Boolean(targetItem && (decision === "allow_session" || decision === "allow_permanent"));
      const removedIds: string[] = [id];
      const nextItems = pendingRef.current.filter((item) => {
        if (item.id === id) return false;
        if (canCascade && targetItem && isCoveredByOptimisticScope(item, targetItem)) {
          removedIds.push(item.id);
          return false;
        }
        return true;
      });
      for (const rid of removedIds) decidedIdsRef.current.set(rid, now);
      refreshSeqRef.current += 1;
      pendingRef.current = nextItems;
      setPending(nextItems);
      setNowMs(now);
      if (nextItems.length === 0) {
        setMinimized(false);
        onOptimisticEmpty?.();
      }

      void decideApproval(id, decision, note)
        .then((snap) => {
          refreshSeqRef.current += 1;
          pruneDecidedIds(decidedIdsRef.current, Date.now());
          const filtered = (snap.pending ?? []).filter((p) => !decidedIdsRef.current.has(p.id));
          pendingRef.current = filtered;
          setPending(filtered);
          setActiveGrants(snap.activeGrants ?? 0);
          setNowMs(Date.now());
          const msg = isSandbox
            ? decision === "allow_once" ? `已批准本次${sandboxActionNoun}`
              : decision === "allow_permanent" ? "已永久加入信任目录"
              : decision === "allow_session" ? `已批准，30 分钟内允许${sandboxSessionVerb}`
              : `已拒绝该${sandboxActionNoun}`
            : decision === "allow_once" ? "已批准本次命令执行"
              : decision === "allow_permanent" ? "已永久加入信任目录"
              : decision === "allow_session" ? "已批准，并在当前工作区 30 分钟内放行同类规则"
              : "已拒绝执行该高危命令";
          toast(msg, decision === "deny" ? "info" : "success");
          onAfterDecision?.();
        })
        .catch((err) => {
          const errMsg = err instanceof Error ? err.message : String(err ?? "");
          if (/404|not found|不存在|已处理|过期/i.test(errMsg)) return;
          for (const rid of removedIds) decidedIdsRef.current.delete(rid);
          toast(errMsg || "审批操作失败", "error");
          void refreshApprovals();
        });
    },
    [onAfterDecision, onOptimisticEmpty, previewMode, refreshApprovals, toast]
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
