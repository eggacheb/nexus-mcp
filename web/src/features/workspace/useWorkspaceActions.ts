import React, { useCallback, useEffect, useRef, useState } from "react";
import { apiDelete, apiPost } from "../../lib/api";
import type { TargetItem } from "../../lib/api";
import {
  DEFAULT_WORKSPACE_ID,
  PINNED_STORAGE_KEY,
  TITLES_STORAGE_KEY,
  type AgentLaneFilter,
  type LogicalSession,
  type MainView,
  type ProjectModalState,
  type RenameModalState,
  type Selection,
  type SubagentMember,
  type WebLinkModalState,
} from "./workspaceTypes";
import {
  formatPath,
  generateProjectId,
  inferProjectName,
  loadJsonStorage,
  projectDisplayName,
  resolveSessionTitleText,
  saveJsonStorage,
} from "./workspaceUtils";

export function useWorkspaceActions(opts: {
  targets: TargetItem[];
  mainView: MainView;
  setMainView: (v: MainView) => void;
  selection: Selection;
  setSelection: (s: Selection) => void;
  agentFilter: AgentLaneFilter;
  setAgentFilter: React.Dispatch<React.SetStateAction<AgentLaneFilter>>;
  loadAll: (silent?: boolean) => Promise<void>;
  toast: (msg: string, tone?: "info" | "success" | "error") => void;
}) {
  const {
    targets,
    mainView,
    setMainView,
    selection,
    setSelection,
    agentFilter,
    setAgentFilter,
    loadAll,
    toast,
  } = opts;

  const [pinnedIds, setPinnedIds] = useState<string[]>(() =>
    loadJsonStorage<string[]>(PINNED_STORAGE_KEY, [])
  );
  const [customTitles, setCustomTitles] = useState<Record<string, string>>(() =>
    loadJsonStorage<Record<string, string>>(TITLES_STORAGE_KEY, {})
  );
  const [busySid, setBusySid] = useState<string | null>(null);

  const [renameModal, setRenameModal] = useState<RenameModalState>({
    open: false,
    session: null,
    value: "",
  });
  const [webLinkModal, setWebLinkModal] = useState<WebLinkModalState>({
    open: false,
    session: null,
    webUrl: "",
    webChatId: "",
    saving: false,
  });
  const [projectModal, setProjectModal] = useState<ProjectModalState>({
    open: false,
    editingId: null,
    nodeId: "local",
    path: "",
    label: "",
    saving: false,
  });
  const [deleteConfirm, setDeleteConfirm] = useState<TargetItem | null>(null);

  const resolveSessionTitle = useCallback(
    (s: LogicalSession) => resolveSessionTitleText(s, customTitles),
    [customTitles]
  );

  const togglePinSession = useCallback(
    (s: LogicalSession) => {
      setPinnedIds((prev) => {
        const currentlyPinned = s.sids.some((sid) => prev.includes(sid));
        const cleaned = prev.filter((id) => !s.sids.includes(id));
        const next = currentlyPinned ? cleaned : [s.id, ...cleaned];
        saveJsonStorage(PINNED_STORAGE_KEY, next);
        toast(currentlyPinned ? "已取消置顶" : "已置顶会话", "info");
        return next;
      });
    },
    [toast]
  );

  const openRenameSession = useCallback(
    (s: LogicalSession) => {
      const existingCustom = s.sids.map((sid) => customTitles[sid]).find((v) => v?.trim()) ?? "";
      setRenameModal({
        open: true,
        session: s,
        value: existingCustom || resolveSessionTitle(s),
      });
    },
    [customTitles, resolveSessionTitle]
  );

  const handleSaveRename = async () => {
    const targetSession = renameModal.session;
    if (!targetSession) return;
    const trimmed = renameModal.value.trim();
    setCustomTitles((prev) => {
      const next = { ...prev };
      for (const sid of targetSession.sids) delete next[sid];
      if (trimmed) next[targetSession.id] = trimmed;
      saveJsonStorage(TITLES_STORAGE_KEY, next);
      return next;
    });
    try {
      await Promise.all(
        targetSession.mainSids.map((sid) =>
          apiPost(`/api/sessions/${encodeURIComponent(sid)}/meta`, {
            webTitle: trimmed || null,
          }).catch(() => undefined)
        )
      );
      await loadAll(true);
    } catch {
      // local title already applied
    }
    setRenameModal({ open: false, session: null, value: "" });
    toast(trimmed ? "已更新会话名称" : "已恢复默认名称", "success");
  };

  const openWebLinkModal = useCallback(async (s: LogicalSession) => {
    let initialUrl = s.webUrl ?? "";
    if (!initialUrl) {
      try {
        const clip = (await navigator.clipboard.readText()).trim();
        if (
          /^https?:\/\/(gemini\.google\.com|chatgpt\.com|chat\.openai\.com|claude\.ai)\//i.test(
            clip
          )
        ) {
          initialUrl = clip;
        }
      } catch {
        // ignore clipboard permission refusal
      }
    }
    setWebLinkModal({
      open: true,
      session: s,
      webUrl: initialUrl,
      webChatId: s.webChatId ?? "",
      saving: false,
    });
  }, []);

  const handleSaveWebLink = async () => {
    const s = webLinkModal.session;
    if (!s) return;
    setWebLinkModal((prev) => ({ ...prev, saving: true }));
    try {
      const clear = !webLinkModal.webUrl.trim() && !webLinkModal.webChatId.trim();
      await Promise.all(
        s.mainSids.map((sid) =>
          apiPost(`/api/sessions/${encodeURIComponent(sid)}/meta`, {
            ...(clear
              ? { webUrl: null, webChatId: null, webProvider: null }
              : {
                  webUrl: webLinkModal.webUrl.trim() || null,
                  webChatId: webLinkModal.webChatId.trim() || null,
                }),
          }).catch(() => undefined)
        )
      );
      toast(clear ? "已清除网页会话链接" : "已关联网页会话链接", "success");
      setWebLinkModal({ open: false, session: null, webUrl: "", webChatId: "", saving: false });
      await loadAll(true);
    } catch (err) {
      toast((err as Error).message, "error");
      setWebLinkModal((prev) => ({ ...prev, saving: false }));
    }
  };

  const openCreateProject = useCallback(() => {
    setProjectModal({
      open: true,
      editingId: null,
      nodeId: "local",
      path: "",
      label: "",
      saving: false,
    });
  }, []);

  const openEditProject = useCallback((t: TargetItem) => {
    setProjectModal({
      open: true,
      editingId: t.id,
      nodeId: t.nodeId || "local",
      path: formatPath(t.path),
      label: t.label ?? "",
      saving: false,
    });
  }, []);

  const handleSaveProject = async () => {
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
      await apiPost("/api/targets", {
        id,
        path: p,
        label: inferredLabel || undefined,
        nodeId: projectModal.nodeId || "local",
      });
      toast(
        projectModal.editingId ? "已更新项目" : `已创建项目「${inferredLabel || id}」`,
        "success"
      );
      setProjectModal({
        open: false,
        editingId: null,
        nodeId: "local",
        path: "",
        label: "",
        saving: false,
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

  const handleArchiveSession = useCallback(
    async (s: LogicalSession) => {
      setBusySid(s.id);
      try {
        await Promise.all(
          s.sids.map((sid) =>
            apiDelete(`/api/sessions/${encodeURIComponent(sid)}`).catch(() => undefined)
          )
        );
        toast("已归档并断开会话", "success");
        if (selection?.kind === "session" && selection.id === s.id) {
          setSelection(null);
        }
        await loadAll(true);
      } catch (err) {
        toast((err as Error).message, "error");
      } finally {
        setBusySid(null);
      }
    },
    [loadAll, selection, setSelection, toast]
  );

  const handleTerminateSubagent = useCallback(
    async (sa: SubagentMember, e?: React.MouseEvent) => {
      if (e) e.stopPropagation();
      setBusySid(sa.sessionId);
      try {
        await Promise.all(
          sa.sids.map((sid) =>
            apiDelete(`/api/sessions/${encodeURIComponent(sid)}`).catch(() => undefined)
          )
        );
        toast(`已中断子代理 #${sa.index} (${sa.shortId})`, "info");
        if (agentFilter === sa.sessionId || sa.sids.includes(agentFilter)) {
          setAgentFilter("ALL");
        }
        await loadAll(true);
      } catch (err) {
        toast((err as Error).message, "error");
      } finally {
        setBusySid(null);
      }
    },
    [agentFilter, loadAll, setAgentFilter, toast]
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
      let ok = false;
      try {
        await navigator.clipboard.writeText(text);
        ok = true;
      } catch {
        try {
          const ta = document.createElement("textarea");
          ta.value = text;
          ta.setAttribute("readonly", "");
          ta.style.position = "fixed";
          ta.style.opacity = "0";
          ta.style.pointerEvents = "none";
          document.body.appendChild(ta);
          ta.select();
          ok = document.execCommand("copy");
          document.body.removeChild(ta);
        } catch {
          ok = false;
        }
      }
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
    pinnedIds,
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
