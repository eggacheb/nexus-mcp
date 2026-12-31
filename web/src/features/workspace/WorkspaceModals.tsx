import React, { useEffect, useRef, useState } from "react";
import { apiPost } from "../../lib/api";
import type { NodeItem, TargetItem } from "../../lib/api";
import {
  isFolderPickerBusyError,
  isTauriDesktop,
  pickLocalFolder,
  useDesktopConnectionInfo,
} from "../../lib/tauriDesktop";
import { RemoteDirBrowserModal } from "../../components/RemoteDirBrowserModal";
import {
  Button,
  ConfirmDialog,
  Modal,
  Select,
  TextInput,
  useToast,
} from "../../components/ui";
import type {
  LogicalSession,
  ProjectModalState,
  RenameModalState,
  WebLinkModalState,
} from "./workspaceTypes";
import { formatPath, inferProjectName, projectDisplayName } from "./workspaceUtils";

export interface WorkspaceModalsProps {
  webLinkModal: WebLinkModalState;
  setWebLinkModal: React.Dispatch<React.SetStateAction<WebLinkModalState>>;
  onSaveWebLink: () => Promise<void>;
  renameModal: RenameModalState;
  setRenameModal: React.Dispatch<React.SetStateAction<RenameModalState>>;
  onSaveRename: () => Promise<void>;
  projectModal: ProjectModalState;
  setProjectModal: React.Dispatch<React.SetStateAction<ProjectModalState>>;
  onSaveProject: () => Promise<void>;
  remoteNodes: NodeItem[];
  nodeMap: Map<string, NodeItem>;
  remoteAdminMode?: boolean;
  localExecutorDisabled?: boolean;
  deleteConfirm: TargetItem | null;
  setDeleteConfirm: React.Dispatch<React.SetStateAction<TargetItem | null>>;
  onConfirmDeleteProject: () => Promise<void>;
  permanentDeleteSession: LogicalSession | null;
  setPermanentDeleteSession: React.Dispatch<React.SetStateAction<LogicalSession | null>>;
  onConfirmPermanentDeleteSession: () => Promise<void>;
  resolveSessionTitle: (s: LogicalSession) => string;
}

export function WorkspaceModals({
  webLinkModal,
  setWebLinkModal,
  onSaveWebLink,
  renameModal,
  setRenameModal,
  onSaveRename,
  projectModal,
  setProjectModal,
  onSaveProject,
  remoteNodes,
  nodeMap,
  remoteAdminMode = false,
  localExecutorDisabled = false,
  deleteConfirm,
  setDeleteConfirm,
  onConfirmDeleteProject,
  permanentDeleteSession,
  setPermanentDeleteSession,
  onConfirmPermanentDeleteSession,
  resolveSessionTitle,
}: WorkspaceModalsProps) {
  const toast = useToast();
  const desktopConn = useDesktopConnectionInfo();
  const [remoteBrowseOpen, setRemoteBrowseOpen] = useState(false);
  const [browsing, setBrowsing] = useState(false);
  const browseSeqRef = useRef(0);

  useEffect(() => {
    if (!projectModal.open) {
      browseSeqRef.current += 1;
      setBrowsing(false);
      setRemoteBrowseOpen(false);
    }
  }, [projectModal.open]);

  const applyPickedPath = (rawPath: string) => {
    const normalized = formatPath(rawPath);
    setProjectModal((prev) => ({
      ...prev,
      path: normalized,
      label: prev.label.trim() ? prev.label : inferProjectName(normalized),
    }));
  };

  const pickDirectory = async () => {
    const isManagedLocalRemoteNode = Boolean(
      isTauriDesktop() &&
        desktopConn?.mode === "remote" &&
        desktopConn?.attachLocalNode &&
        desktopConn?.managedLocalNodeId &&
        projectModal.nodeId === desktopConn.managedLocalNodeId
    );
    if (projectModal.nodeId !== "local" && !isManagedLocalRemoteNode) {
      const remote = nodeMap.get(projectModal.nodeId);
      if (remote && !remote.online) {
        toast(
          `远端节点「${remote.label || remote.id}」当前离线，无法浏览目录（可手动填写绝对路径）`,
          "error"
        );
        return;
      }
      setRemoteBrowseOpen(true);
      return;
    }
    if (remoteAdminMode && !isManagedLocalRemoteNode) {
      setRemoteBrowseOpen(true);
      return;
    }
    const seq = ++browseSeqRef.current;
    setBrowsing(true);
    const initialPath = projectModal.path.trim() || undefined;
    try {
      if (isTauriDesktop()) {
        if (desktopConn?.mode === "remote" && !isManagedLocalRemoteNode) {
          setRemoteBrowseOpen(true);
          return;
        }
        const picked = await pickLocalFolder({
          title: "选择工作区目录",
          defaultPath: initialPath,
        });
        if (seq !== browseSeqRef.current) return;
        if (picked) {
          applyPickedPath(picked);
        }
        return;
      }
      const res = await apiPost<{ path?: string }>("/api/browse", {
        path: initialPath,
        title: "选择工作区目录",
      });
      if (seq !== browseSeqRef.current) return;
      if (res.path) {
        applyPickedPath(res.path);
      }
    } catch (e) {
      if (seq !== browseSeqRef.current) return;
      if (isFolderPickerBusyError(e)) {
        const msg = e instanceof Error ? e.message : String(e || "");
        toast(msg, "info");
      } else {
        setRemoteBrowseOpen(true);
      }
    } finally {
      if (seq === browseSeqRef.current) {
        setBrowsing(false);
      }
    }
  };

  const inferredModalPlaceholder = inferProjectName(projectModal.path) || "默认取目录名";
  const hasUnknownSelectedDevice =
    projectModal.nodeId !== "local" && !nodeMap.has(projectModal.nodeId);
  const showDeviceSelector = localExecutorDisabled
    ? remoteNodes.length > 1 || hasUnknownSelectedDevice
    : remoteNodes.length > 0 || projectModal.nodeId !== "local";

  return (
    <>
      <Modal
        open={webLinkModal.open}
        width={440}
        title="关联网页会话"
        onClose={() =>
          setWebLinkModal({ open: false, session: null, webUrl: "", webChatId: "", saving: false })
        }
        footer={
          <>
            <Button
              size="sm"
              onClick={() =>
                setWebLinkModal({
                  open: false,
                  session: null,
                  webUrl: "",
                  webChatId: "",
                  saving: false,
                })
              }
            >
              取消
            </Button>
            <Button
              size="sm"
              variant="primary"
              disabled={webLinkModal.saving}
              onClick={() => void onSaveWebLink()}
            >
              {webLinkModal.saving ? "保存中…" : "保存"}
            </Button>
          </>
        }
      >
        <form
          className="nx-stack"
          onSubmit={(e) => {
            e.preventDefault();
            if (!webLinkModal.saving) void onSaveWebLink();
          }}
        >
          <div className="nx-field">
            <label className="nx-field-label" htmlFor="web-link-url-input">
              链接
            </label>
            <TextInput
              id="web-link-url-input"
              autoFocus
              selectOnFocus
              size="sm"
              mono
              value={webLinkModal.webUrl}
              onChange={(val) => setWebLinkModal((prev) => ({ ...prev, webUrl: val }))}
              placeholder="https://gemini.google.com/app/..."
            />
          </div>
          <div className="nx-field">
            <label className="nx-field-label" htmlFor="web-link-id-input">
              会话 ID
            </label>
            <TextInput
              id="web-link-id-input"
              size="sm"
              mono
              value={webLinkModal.webChatId}
              onChange={(val) => setWebLinkModal((prev) => ({ ...prev, webChatId: val }))}
              placeholder="自动提取"
            />
          </div>
          <button type="submit" hidden aria-hidden="true" />
        </form>
      </Modal>

      <Modal
        open={renameModal.open}
        width={400}
        title="重命名会话"
        onClose={() => setRenameModal({ open: false, session: null, value: "" })}
        footer={
          <>
            <Button size="sm" onClick={() => setRenameModal({ open: false, session: null, value: "" })}>
              取消
            </Button>
            <Button size="sm" variant="primary" onClick={() => void onSaveRename()}>
              保存
            </Button>
          </>
        }
      >
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void onSaveRename();
          }}
        >
          <div className="nx-field">
            <label className="nx-field-label" htmlFor="rename-session-input">
              名称
            </label>
            <TextInput
              id="rename-session-input"
              autoFocus
              selectOnFocus
              size="sm"
              value={renameModal.value}
              onChange={(val) => setRenameModal((prev) => ({ ...prev, value: val }))}
              placeholder="输入会话名称"
            />
          </div>
          <button type="submit" hidden aria-hidden="true" />
        </form>
      </Modal>

      <Modal
        open={projectModal.open}
        width={460}
        title={projectModal.editingId ? "编辑项目" : "新建项目"}
        onClose={() => {
          setRemoteBrowseOpen(false);
          setProjectModal((prev) => ({ ...prev, open: false }));
        }}
        footer={
          <>
            <Button
              size="sm"
              onClick={() => {
                setRemoteBrowseOpen(false);
                setProjectModal((prev) => ({ ...prev, open: false }));
              }}
            >
              取消
            </Button>
            <Button
              size="sm"
              variant="primary"
              disabled={projectModal.saving}
              onClick={() => void onSaveProject()}
            >
              {projectModal.saving ? "保存中…" : projectModal.editingId ? "保存" : "创建"}
            </Button>
          </>
        }
      >
        <form
          className="nx-stack"
          onSubmit={(e) => {
            e.preventDefault();
            if (!projectModal.saving) void onSaveProject();
          }}
        >
          {showDeviceSelector && (
            <div className="nx-field">
              <label className="nx-field-label">设备</label>
              <Select
                size="sm"
                value={projectModal.nodeId}
                onChange={(nextNodeId) => {
                  browseSeqRef.current += 1;
                  setBrowsing(false);
                  setRemoteBrowseOpen(false);
                  setProjectModal((prev) => ({
                    ...prev,
                    nodeId: nextNodeId,
                  }));
                }}
                options={[
                  ...(!localExecutorDisabled
                    ? [{ value: "local", label: "本机" }]
                    : []),
                  ...remoteNodes.map((n) => ({
                    value: n.id,
                    label:
                      desktopConn?.managedLocalNodeId === n.id
                        ? `本机 · ${n.label || n.id}`
                        : n.label || n.id,
                    hint: n.online ? "在线" : "离线",
                  })),
                  ...(hasUnknownSelectedDevice
                    ? [
                        {
                          value: projectModal.nodeId,
                          label: `${projectModal.nodeId} (已移除)`,
                        },
                      ]
                    : []),
                ]}
              />
            </div>
          )}

          <div className="nx-field">
            <label className="nx-field-label" htmlFor="project-path-input">
              目录路径
            </label>
            <div className="nx-row" style={{ flexWrap: "nowrap" }}>
              <div className="nx-flex-1">
                <TextInput
                  id="project-path-input"
                  autoFocus
                  size="sm"
                  mono
                  value={projectModal.path}
                  onChange={(val) => setProjectModal((prev) => ({ ...prev, path: val }))}
                  placeholder={
                    projectModal.nodeId === "local"
                      ? "D:/Github/my-project"
                      : "/path/to/project"
                  }
                />
              </div>
              <Button
                type="button"
                size="sm"
                disabled={browsing || projectModal.saving}
                onClick={() => void pickDirectory()}
              >
                {browsing ? "选择中…" : "浏览"}
              </Button>
            </div>
          </div>

          <div className="nx-field">
            <label className="nx-field-label" htmlFor="project-label-input">
              名称
            </label>
            <TextInput
              id="project-label-input"
              size="sm"
              value={projectModal.label}
              onChange={(val) => setProjectModal((prev) => ({ ...prev, label: val }))}
              placeholder={inferredModalPlaceholder}
            />
          </div>

          {projectModal.editingId && (
            <div className="nx-row-between">
              <span className="nx-muted">ID</span>
              <span className="nx-mono nx-muted">{projectModal.editingId}</span>
            </div>
          )}
          <button type="submit" hidden aria-hidden="true" />
        </form>
      </Modal>

      <RemoteDirBrowserModal
        open={projectModal.open && remoteBrowseOpen}
        nodeId={projectModal.nodeId || "local"}
        nodeLabel={
          projectModal.nodeId === "local"
            ? "本机主控 (local)"
            : nodeMap.get(projectModal.nodeId)?.label || projectModal.nodeId
        }
        initialPath={projectModal.path}
        onSelect={(picked) =>
          setProjectModal((prev) => ({
            ...prev,
            path: picked,
            label: prev.label.trim() ? prev.label : inferProjectName(picked),
          }))
        }
        onClose={() => setRemoteBrowseOpen(false)}
      />

      <ConfirmDialog
        open={Boolean(deleteConfirm)}
        danger
        title="删除项目"
        message={
          deleteConfirm
            ? `确定删除项目「${projectDisplayName(deleteConfirm)}」吗？本地目录与文件不会被删除。`
            : ""
        }
        confirmLabel="删除"
        onConfirm={() => void onConfirmDeleteProject()}
        onCancel={() => setDeleteConfirm(null)}
      />

      <ConfirmDialog
        open={Boolean(permanentDeleteSession)}
        danger
        title="彻底删除会话"
        message={
          permanentDeleteSession
            ? `确定从 SQLite 历史库中彻底删除会话「${resolveSessionTitle(permanentDeleteSession)}」及其关联子代理与工具调用记录吗？此操作不可撤销。`
            : ""
        }
        confirmLabel="彻底删除"
        onConfirm={() => void onConfirmPermanentDeleteSession()}
        onCancel={() => setPermanentDeleteSession(null)}
      />
    </>
  );
}
