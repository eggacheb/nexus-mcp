import React, { useCallback, useEffect, useRef, useState } from "react";
import {
  apiDelete, apiPost, archiveSessions, deleteSessionsPermanent,
  pinSessions, terminateSession, type NodeItem, type SessionItem, type TargetItem,
} from "../../lib/api";
import { buildLogicalSessions } from "./sessionClustering";
import {
  DEFAULT_WORKSPACE_ID, PINNED_STORAGE_KEY, TITLES_STORAGE_KEY,
  type AgentLaneFilter, type LogicalSession, type MainView, type ProjectModalState,
  type RenameModalState, type Selection, type SubagentMember, type WebLinkModalState,
} from "./workspaceTypes";
import {
  formatPath, generateProjectId, inferProjectName, isSupportedAiChatUrl, loadJsonStorage,
  projectDisplayName, resolveSessionTitleText, saveJsonStorage, shortSid, writeClipboardText,
} from "./workspaceUtils";

const LEGACY_PIN_SYNC_EVENT = "nexus:legacy-pins-updated";

function loadLegacyPinnedArray(): string[] {
  const raw = loadJsonStorage<unknown>(PINNED_STORAGE_KEY, []);
  if (!Array.isArray(raw)) return [];
  return raw
    .filter((v): v is string => typeof v === "string")
    .map((s) => s.trim())
    .filter(Boolean);
}

function loadCustomTitlesMap(): Record<string, string> {
  const raw = loadJsonStorage<unknown>(TITLES_STORAGE_KEY, {});
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return {};
  const out: Record<string, string> = {};
  for (const [k, v] of Object.entries(raw as Record<string, unknown>)) {
    if (typeof v === "string") out[k] = v;
  }
  return out;
}

function stripPinnedSids(list: string[], sids: string[]): string[] {
  if (list.length === 0 || sids.length === 0) return list;
  const drop = new Set<string>();
  for (const raw of sids) {
    const t = raw?.trim();
    if (t) {
      drop.add(t);
      drop.add(shortSid(t));
    }
  }
  if (drop.size === 0) return list;
  const next = list.filter((id) => !drop.has(id) && !drop.has(shortSid(id)));
  return next.length === list.length ? list : next;
}

export function clearLegacyPinnedSids(sids: string[]): string[] {
  const cur = loadLegacyPinnedArray();
  const next = stripPinnedSids(cur, sids);
  if (next !== cur) {
    saveJsonStorage(PINNED_STORAGE_KEY, next);
    if (typeof window !== "undefined") {
      window.dispatchEvent(new CustomEvent<string[]>(LEGACY_PIN_SYNC_EVENT, { detail: next }));
    }
  }
  return next;
}

export function useWorkspaceActions(opts: {
  isRemoteMode?: boolean;
  localExecutorDisabled?: boolean;
  managedLocalNodeId?: string | null;
  remoteNodes?: NodeItem[];
  targets: TargetItem[];
  rawSessions: SessionItem[];
  loading: boolean;
  mainView: MainView;
  setMainView: (v: MainView) => void;
  selection: Selection;
  setSelection: (s: Selection) => void;
  agentFilter: AgentLaneFilter;
  setAgentFilter: React.Dispatch<React.SetStateAction<AgentLaneFilter>>;
  loadAll: (silent?: boolean) => Promise<void>;
  onAfterSessionLifecycleMutate?: () => void;
  toast: (msg: string, tone?: "info" | "success" | "error") => void;
}) {
  const {
    isRemoteMode = false,
    localExecutorDisabled = false,
    managedLocalNodeId = null,
    remoteNodes = [],
    targets, rawSessions, loading, mainView, setMainView, selection, setSelection,
    agentFilter, setAgentFilter, loadAll, onAfterSessionLifecycleMutate, toast,
  } = opts;
  const canManageTargets = !isRemoteMode || localExecutorDisabled;

  const [legacyPinnedIds, setLegacyPinnedIds] = useState<string[]>(loadLegacyPinnedArray);
  const [optimisticPins, setOptimisticPins] = useState<Record<string, boolean>>({});
  const migratedIdsRef = useRef<Set<string>>(new Set());
  const [customTitles, setCustomTitles] = useState<Record<string, string>>(loadCustomTitlesMap);
  const [busySid, setBusySid] = useState<string | null>(null);

  const [renameModal, setRenameModal] = useState<RenameModalState>({
    open: false, session: null, value: "",
  });
  const [webLinkModal, setWebLinkModal] = useState<WebLinkModalState>({
    open: false, session: null, webUrl: "", webChatId: "", saving: false,
  });
  const [projectModal, setProjectModal] = useState<ProjectModalState>({
    open: false, editingId: null, nodeId: "local", path: "", label: "", saving: false,
  });
  const [deleteConfirm, setDeleteConfirm] = useState<TargetItem | null>(null);
  const [permanentDeleteSession, setPermanentDeleteSession] = useState<LogicalSession | null>(null);

  useEffect(() => {
    const onSync = (e: Event) => {
      const detail = (e as CustomEvent<string[]>).detail;
      setLegacyPinnedIds(Array.isArray(detail) ? detail : loadLegacyPinnedArray());
    };
    window.addEventListener(LEGACY_PIN_SYNC_EVENT, onSync);
    return () => window.removeEventListener(LEGACY_PIN_SYNC_EVENT, onSync);
  }, []);

  const clearLegacyPinned = useCallback((sids: string[]) => {
    if (sids.length === 0) return;
    clearLegacyPinnedSids(sids);
    setLegacyPinnedIds((prev) => {
      const next = stripPinnedSids(prev, sids);
      if (next !== prev) saveJsonStorage(PINNED_STORAGE_KEY, next);
      return next;
    });
  }, []);

  // 按成功 ID 增量迁移 localStorage 遗留置顶，失败回滚允许重试，恢复归档会话亦可增量同步
  useEffect(() => {
    if (loading || rawSessions.length === 0 || legacyPinnedIds.length === 0) return;
    const localSet = new Set(legacyPinnedIds);
    const toMigrateSids: string[] = [];
    const alreadySyncedSids: string[] = [];

    for (const s of rawSessions) {
      const sShort = shortSid(s.sessionId);
      if (!localSet.has(s.sessionId) && !localSet.has(sShort)) continue;
      if (s.pinned) {
        alreadySyncedSids.push(s.sessionId);
      } else if (!migratedIdsRef.current.has(s.sessionId)) {
        migratedIdsRef.current.add(s.sessionId);
        toMigrateSids.push(s.sessionId);
      }
    }

    if (toMigrateSids.length > 0) {
      void pinSessions(toMigrateSids, true)
        .then(() => {
          clearLegacyPinned([...alreadySyncedSids, ...toMigrateSids]);
          onAfterSessionLifecycleMutate?.();
          return loadAll(true);
        })
        .catch(() => {
          for (const sid of toMigrateSids) migratedIdsRef.current.delete(sid);
        });
    } else if (alreadySyncedSids.length > 0) {
      clearLegacyPinned(alreadySyncedSids);
    }
  }, [loading, rawSessions, legacyPinnedIds, clearLegacyPinned, loadAll, onAfterSessionLifecycleMutate]);

  // 当服务端会话刷新后，清理已对齐的乐观置顶覆盖
  useEffect(() => {
    setOptimisticPins((prev) => {
      const keys = Object.keys(prev);
      if (keys.length === 0) return prev;
      const byId = new Map(rawSessions.map((s) => [s.sessionId, Boolean(s.pinned)]));
      let changed = false;
      const next: Record<string, boolean> = {};
      for (const k of keys) {
        if (byId.has(k) && byId.get(k) === prev[k]) changed = true;
        else next[k] = prev[k];
      }
      return changed ? next : prev;
    });
  }, [rawSessions]);

  const isSessionPinned = useCallback(
    (s: LogicalSession): boolean => {
      for (const sid of s.allSids) {
        if (sid in optimisticPins) return optimisticPins[sid];
      }
      if (s.pinned) return true;
      if (legacyPinnedIds.length === 0) return false;
      const legacySet = new Set(legacyPinnedIds);
      return s.allSids.some((sid) => legacySet.has(sid) || legacySet.has(shortSid(sid)));
    },
    [optimisticPins, legacyPinnedIds]
  );

  const resolveSessionTitle = useCallback(
    (s: LogicalSession) => resolveSessionTitleText(s, customTitles),
    [customTitles]
  );

  const togglePinSession = useCallback(
    (s: LogicalSession) => {
      const nextPinned = !isSessionPinned(s);
      setOptimisticPins((prev) => {
        const next = { ...prev };
        for (const sid of s.allSids) next[sid] = nextPinned;
        return next;
      });
      if (!nextPinned) clearLegacyPinned(s.allSids);
      void pinSessions(s.allSids, nextPinned)
        .then(async () => {
          clearLegacyPinned(s.allSids);
          toast(nextPinned ? "已置顶会话" : "已取消置顶", "info");
          onAfterSessionLifecycleMutate?.();
          await loadAll(true);
        })
        .catch((err: unknown) => {
          setOptimisticPins((prev) => {
            const rollback = { ...prev };
            for (const sid of s.allSids) delete rollback[sid];
            return rollback;
          });
          toast((err as Error).message, "error");
        });
    },
    [clearLegacyPinned, isSessionPinned, loadAll, onAfterSessionLifecycleMutate, toast]
  );

  const openRenameSession = useCallback(
    (s: LogicalSession) => {
      const existingCustom = s.sids.map((sid) => customTitles[sid]).find((v) => v?.trim()) ?? "";
      setRenameModal({ open: true, session: s, value: existingCustom || resolveSessionTitle(s) });
    },
    [customTitles, resolveSessionTitle]
  );

  const handleSaveRename = async () => {
    const targetSession = renameModal.session;
    if (!targetSession) return;
    const trimmed = renameModal.value.trim();
    const prevSnapshot = { ...customTitles };
    const nextTitles = { ...customTitles };
    for (const sid of targetSession.sids) delete nextTitles[sid];
    if (trimmed) nextTitles[targetSession.id] = trimmed;
    setCustomTitles(nextTitles);
    saveJsonStorage(TITLES_STORAGE_KEY, nextTitles);

    const targetSids =
      targetSession.mainSids.length > 0 ? targetSession.mainSids : [targetSession.id];
    try {
      await Promise.all(
        targetSids.map((sid) =>
          apiPost(`/api/sessions/${encodeURIComponent(sid)}/meta`, {
            webTitle: trimmed || null,
          })
        )
      );
      onAfterSessionLifecycleMutate?.();
      await loadAll(true);
      setRenameModal({ open: false, session: null, value: "" });
      toast(trimmed ? "已更新会话名称" : "已恢复默认名称", "success");
    } catch (err) {
      setCustomTitles(prevSnapshot);
      saveJsonStorage(TITLES_STORAGE_KEY, prevSnapshot);
      toast(
        (err as Error).message || "更新会话名称失败，已恢复原名称",
        "error"
      );
    }
  };

  const openWebLinkModal = useCallback(async (s: LogicalSession) => {
    let initialUrl = s.webUrl ?? "";
    if (!initialUrl) {
      try {
        const clip = (await navigator.clipboard.readText()).trim();
        if (isSupportedAiChatUrl(clip)) initialUrl = clip;
      } catch {
        // ignore clipboard permission refusal
      }
    }
    setWebLinkModal({
      open: true, session: s, webUrl: initialUrl, webChatId: s.webChatId ?? "", saving: false,
    });
  }, []);

  const handleSaveWebLink = async () => {
    const s = webLinkModal.session;
    if (!s) return;
    setWebLinkModal((prev) => ({ ...prev, saving: true }));
    try {
      const clear = !webLinkModal.webUrl.trim() && !webLinkModal.webChatId.trim();
      const targetSids = s.mainSids.length > 0 ? s.mainSids : [s.id];
      const payload = clear
        ? { webUrl: null, webChatId: null, webProvider: null }
        : {
            webUrl: webLinkModal.webUrl.trim() || null,
            webChatId: webLinkModal.webChatId.trim() || null,
          };
      await Promise.all(
        targetSids.map((sid) => apiPost(`/api/sessions/${encodeURIComponent(sid)}/meta`, payload))
      );
      toast(clear ? "已清除网页会话链接" : "已关联网页会话链接", "success");
      setWebLinkModal({ open: false, session: null, webUrl: "", webChatId: "", saving: false });
      onAfterSessionLifecycleMutate?.();
      await loadAll(true);
    } catch (err) {
      toast((err as Error).message, "error");
      setWebLinkModal((prev) => ({ ...prev, saving: false }));
    }
  };

  const openCreateProject = useCallback(() => {
    if (!canManageTargets) {
      toast("远程管理模式禁止新增工作目标，请在本机面板操作", "info");
      return;
    }
    if (localExecutorDisabled) {
      const preferred =
        (managedLocalNodeId
          ? remoteNodes.find((n) => n.id === managedLocalNodeId && n.online) ??
            remoteNodes.find((n) => n.id === managedLocalNodeId)
          : undefined) ??
        remoteNodes.find((n) => n.online) ??
        remoteNodes[0];
      if (!preferred) {
        toast("请先在「系统设置 → 连接与接入」开启本机工作节点或接入设备节点", "info");
        return;
      }
      setProjectModal({
        open: true, editingId: null, nodeId: preferred.id, path: "", label: "", saving: false,
      });
      return;
    }
    setProjectModal({
      open: true, editingId: null, nodeId: "local", path: "", label: "", saving: false,
    });
  }, [canManageTargets, localExecutorDisabled, managedLocalNodeId, remoteNodes, toast]);

  const openEditProject = useCallback((t: TargetItem) => {
    if (!canManageTargets) {
      toast("远程管理模式禁止修改工作目标，请在本机面板操作", "info");
      return;
    }
    setProjectModal({
      open: true, editingId: t.id, nodeId: t.nodeId || "local",
      path: formatPath(t.path), label: t.label ?? "", saving: false,
    });
  }, [canManageTargets, toast]);

  const handleSaveProject = async () => {
    if (!canManageTargets) {
      toast("远程管理模式禁止修改工作目标，请在本机面板操作", "info");
      return;
    }
    if (localExecutorDisabled && (!projectModal.nodeId || projectModal.nodeId === "local")) {
      toast("当前主控已禁用本机执行器，请选择已配对的远端设备节点", "error");
      return;
    }
    const p = projectModal.path.trim();
    if (!p) {
      toast("请先选择或填写目录路径", "error");
      return;
    }
    const inferredLabel = projectModal.label.trim() || inferProjectName(p);
    const id = projectModal.editingId ?? generateProjectId(new Set(targets.map((t) => t.id)));
    const stayInCompose = mainView === "workspace" && selection?.kind === "compose";

    setProjectModal((prev) => ({ ...prev, saving: true }));
    try {
      const res = await apiPost<{ autoGranted?: boolean }>("/api/targets", {
        id,
        path: p,
        label: inferredLabel || undefined,
        nodeId: projectModal.nodeId || "local",
        autoGrant: true,
      });
      toast(
        projectModal.editingId
          ? res?.autoGranted
            ? "已更新项目并自动授权目录"
            : "已更新项目"
          : res?.autoGranted
            ? `已创建项目「${inferredLabel || id}」并自动授权目录`
            : `已创建项目「${inferredLabel || id}」`,
        "success"
      );
      setProjectModal({
        open: false, editingId: null, nodeId: "local", path: "", label: "", saving: false,
      });
      await loadAll(true);
      setMainView("workspace");
      setSelection(stayInCompose ? { kind: "compose", targetId: id } : { kind: "workspace", id });
    } catch (err) {
      toast((err as Error).message, "error");
      setProjectModal((prev) => ({ ...prev, saving: false }));
    }
  };

  const handleDeleteProject = async () => {
    if (!canManageTargets) {
      setDeleteConfirm(null);
      toast("远程管理模式禁止删除工作目标，请在本机面板操作", "info");
      return;
    }
    if (!deleteConfirm) return;
    const deleting = deleteConfirm;
    setDeleteConfirm(null);
    try {
      await apiDelete(`/api/targets/${encodeURIComponent(deleting.id)}`);
      toast(`已删除项目「${projectDisplayName(deleting)}」`, "success");
      if (selection?.kind === "workspace" && selection.id === deleting.id) {
        setSelection({ kind: "workspace", id: DEFAULT_WORKSPACE_ID });
      } else if (selection?.kind === "compose" && selection.targetId === deleting.id) {
        setSelection({ kind: "compose", targetId: null });
      }
      await loadAll(true);
    } catch (err) {
      toast((err as Error).message, "error");
    }
  };

  const transitionFromRemovedSession = useCallback(
    (removing: LogicalSession, nextRaw?: SessionItem[]) => {
      if (!selection || selection.kind !== "session") return;
      const selShort = shortSid(selection.id);
      const isCurrent =
        selection.id === removing.id ||
        removing.allSids.includes(selection.id) ||
        selShort === shortSid(removing.id) ||
        removing.allSids.some((sid) => shortSid(sid) === selShort);
      if (!isCurrent) return;

      const validTargetIds = new Set(targets.map((t) => t.id));
      const folderOf = (item: LogicalSession) =>
        item.targetId && validTargetIds.has(item.targetId) ? item.targetId : DEFAULT_WORKSPACE_ID;
      const folderId = folderOf(removing);
      const removingSids = new Set(removing.allSids);
      const survivingRawIds = nextRaw ? new Set(nextRaw.map((r) => r.sessionId)) : null;

      const currentList = buildLogicalSessions(
        rawSessions, validTargetIds, customTitles, new Set(legacyPinnedIds), new Map()
      );
      const sameFolder = currentList.filter((item) => folderOf(item) === folderId);
      const curIdx = sameFolder.findIndex(
        (item) => item.id === removing.id || item.allSids.some((sid) => removingSids.has(sid))
      );
      const remaining = sameFolder.filter((item) => {
        if (item.id === removing.id || item.allSids.some((sid) => removingSids.has(sid))) {
          return false;
        }
        return !survivingRawIds || item.allSids.some((sid) => survivingRawIds.has(sid));
      });

      setAgentFilter("ALL");
      if (remaining.length > 0) {
        const nextIdx = curIdx < 0 ? 0 : Math.min(curIdx, remaining.length - 1);
        setSelection({ kind: "session", id: remaining[nextIdx].id });
      } else {
        setSelection({ kind: "workspace", id: folderId });
      }
    },
    [customTitles, legacyPinnedIds, rawSessions, selection, setAgentFilter, setSelection, targets]
  );

  const handleArchiveSession = useCallback(
    async (s: LogicalSession) => {
      setBusySid(s.id);
      try {
        const res = await archiveSessions(s.allSids, true);
        toast("已归档到历史归档中心", "success");
        transitionFromRemovedSession(s, res?.sessions);
        onAfterSessionLifecycleMutate?.();
        await loadAll(true);
      } catch (err) {
        toast((err as Error).message, "error");
      } finally {
        setBusySid(null);
      }
    },
    [loadAll, onAfterSessionLifecycleMutate, toast, transitionFromRemovedSession]
  );

  const handleConfirmPermanentDeleteSession = useCallback(async () => {
    if (!permanentDeleteSession) return;
    const target = permanentDeleteSession;
    setPermanentDeleteSession(null);
    setBusySid(target.id);
    try {
      const res = await deleteSessionsPermanent(target.allSids, true);
      clearLegacyPinned(target.allSids);
      toast("已彻底删除会话记录", "success");
      transitionFromRemovedSession(target, res?.sessions);
      onAfterSessionLifecycleMutate?.();
      await loadAll(true);
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setBusySid(null);
    }
  }, [
    clearLegacyPinned, loadAll, onAfterSessionLifecycleMutate,
    permanentDeleteSession, toast, transitionFromRemovedSession,
  ]);

  const handleTerminateSubagent = useCallback(
    async (sa: SubagentMember, e?: React.MouseEvent) => {
      if (e) e.stopPropagation();
      setBusySid(sa.sessionId);
      try {
        await Promise.all(
          sa.sids.map((sid) => terminateSession(sid, false).catch(() => undefined))
        );
        toast(`已结束子代理 #${sa.index} (${sa.shortId})，执行轨迹已保留`, "info");
        if (agentFilter === sa.sessionId || sa.sids.includes(agentFilter)) {
          setAgentFilter("ALL");
        }
        onAfterSessionLifecycleMutate?.();
        await loadAll(true);
      } catch (err) {
        toast((err as Error).message, "error");
      } finally {
        setBusySid(null);
      }
    },
    [agentFilter, loadAll, onAfterSessionLifecycleMutate, setAgentFilter, toast]
  );

  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const copiedTimerRef = useRef<number | null>(null);
  useEffect(() => {
    return () => {
      if (copiedTimerRef.current) window.clearTimeout(copiedTimerRef.current);
    };
  }, []);

  const copyText = useCallback(
    async (text: string, msg: string, inlineKey?: string): Promise<boolean> => {
      if (!text) {
        toast("暂无可复制的内容", "error");
        return false;
      }
      const ok = await writeClipboardText(text);
      if (!ok) {
        toast("复制失败，请检查剪贴板权限", "error");
        return false;
      }
      if (inlineKey) {
        setCopiedKey(inlineKey);
        if (copiedTimerRef.current) window.clearTimeout(copiedTimerRef.current);
        copiedTimerRef.current = window.setTimeout(() => setCopiedKey(null), 1500);
      }
      toast(msg, "success");
      return true;
    },
    [toast]
  );

  return {
    pinnedIds: legacyPinnedIds,
    clearLegacyPinnedSids: clearLegacyPinned,
    isSessionPinned,
    customTitles,
    busySid,
    copiedKey,
    copyText,
    renameModal,
    setRenameModal,
    webLinkModal,
    setWebLinkModal,
    projectModal,
    setProjectModal,
    deleteConfirm,
    setDeleteConfirm,
    permanentDeleteSession,
    setPermanentDeleteSession,
    handleConfirmPermanentDeleteSession,
    resolveSessionTitle,
    togglePinSession,
    openRenameSession,
    handleSaveRename,
    openWebLinkModal,
    handleSaveWebLink,
    openCreateProject,
    openEditProject,
    handleSaveProject,
    handleDeleteProject,
    handleArchiveSession,
    handleTerminateSubagent,
  };
}
