import React, { useEffect, useRef, useState } from "react";
import { apiPost } from "../../lib/api";
import type { NodeItem, TargetItem } from "../../lib/api";
import {
  isFolderPickerBusyError,
  isTauriDesktop,
  pickLocalFolder,
  useDesktopConnectionInfo,
} from "../../lib/tauriDesktop";
import { IconCheck } from "../../components/Icons";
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
    if (projectModal.nodeId !== "local") {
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
    if (remoteAdminMode) {
      setRemoteBrowseOpen(true);
      return;
    }
    const seq = ++browseSeqRef.current;
    setBrowsing(true);
    const initialPath = projectModal.path.trim() || undefined;
    try {
      if (isTauriDesktop()) {
        if (desktopConn?.mode === "remote") {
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

  const inferredModalPlaceholder = inferProjectName(projectModal.path) || "留空则自动使用目录名";

  return (
    <>
      <Modal
        open={webLinkModal.open}
        title="关联网页会话直达链接"
        onClose={() =>
          setWebLinkModal({ open: false, session: null, webUrl: "", webChatId: "", saving: false })
        }
        footer={
          <>
            <Button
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
              variant="primary"
              disabled={webLinkModal.saving}
              onClick={() => void onSaveWebLink()}
            >
              <IconCheck size={16} />
              {webLinkModal.saving ? "保存中…" : "保存关联"}
            </Button>
          </>
        }
      >
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (!webLinkModal.saving) void onSaveWebLink();
          }}
        >
          <div className="nx-field">
            <label className="nx-field-label" htmlFor="web-link-url-input">
              网页会话地址（支持 Gemini / ChatGPT / Claude 或任意网页会话链接）
            </label>
            <TextInput
              id="web-link-url-input"
              autoFocus
              selectOnFocus
              mono
              value={webLinkModal.webUrl}
              onChange={(val) => setWebLinkModal((prev) => ({ ...prev, webUrl: val }))}
              placeholder="https://gemini.google.com/app/..."
            />
          </div>
          <div className="nx-field">
            <label className="nx-field-label" htmlFor="web-link-id-input">
              网页会话短 ID（可选，留空将从链接自动提取）
            </label>
            <TextInput
              id="web-link-id-input"
              mono
              value={webLinkModal.webChatId}
              onChange={(val) => setWebLinkModal((prev) => ({ ...prev, webChatId: val }))}
              placeholder="例如：0d6485bb52cf5321"
            />
          </div>
          <button type="submit" hidden aria-hidden="true" />
        </form>
      </Modal>

      <Modal
        open={renameModal.open}
        title="重命名会话"
        onClose={() => setRenameModal({ open: false, session: null, value: "" })}
        footer={
          <>
            <Button onClick={() => setRenameModal({ open: false, session: null, value: "" })}>
              取消
            </Button>
            <Button variant="primary" onClick={() => void onSaveRename()}>
              <IconCheck size={16} />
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
              会话名称
            </label>
            <TextInput
              id="rename-session-input"
              autoFocus
              selectOnFocus
              value={renameModal.value}
              onChange={(val) => setRenameModal((prev) => ({ ...prev, value: val }))}
              placeholder="例如：重构项目会话侧边栏"
            />
          </div>
          <button type="submit" hidden aria-hidden="true" />
        </form>
      </Modal>

      <Modal
        open={projectModal.open}
        title={projectModal.editingId ? "编辑项目" : "新建项目"}
        onClose={() => {
          setRemoteBrowseOpen(false);
          setProjectModal((prev) => ({ ...prev, open: false }));
        }}
        footer={
          <>
            <Button
              onClick={() => {
                setRemoteBrowseOpen(false);
                setProjectModal((prev) => ({ ...prev, open: false }));
              }}
            >
              取消
            </Button>
            <Button
              variant="primary"
              disabled={projectModal.saving}
              onClick={() => void onSaveProject()}
            >
              {projectModal.saving ? "保存中…" : projectModal.editingId ? "保存" : "创建项目"}
            </Button>
          </>
        }
      >
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (!projectModal.saving) void onSaveProject();
          }}
        >
          {(remoteNodes.length > 0 || projectModal.nodeId !== "local" || localExecutorDisabled) && (
            <div className="nx-field">
              <label className="nx-field-label">所在设备节点</label>
              <Select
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
                    ? [{ value: "local", label: "本机主控 (local)", hint: "进程内直连" }]
                    : []),
                  ...remoteNodes.map((n) => ({
                    value: n.id,
                    label: `${n.label || n.id} (${n.id})`,
                    hint: n.online ? "在线" : "离线",
                  })),
                  ...(projectModal.nodeId !== "local" && !nodeMap.has(projectModal.nodeId)
                    ? [
                        {
                          value: projectModal.nodeId,
                          label: `${projectModal.nodeId} (已移除节点)`,
                          hint: "不可用",
                        },
                      ]
                    : []),
                ]}
              />
            </div>
          )}

          <div className="nx-field">
            <label className="nx-field-label" htmlFor="project-path-input">
              {projectModal.nodeId === "local" ? "本地目录路径" : "远端节点目录路径"}
            </label>
            <div className="nx-row" style={{ flexWrap: "nowrap" }}>
              <div className="nx-flex-1">
                <TextInput
                  id="project-path-input"
                  autoFocus
                  mono
                  value={projectModal.path}
                  onChange={(val) => setProjectModal((prev) => ({ ...prev, path: val }))}
                  placeholder={
                    projectModal.nodeId === "local"
                      ? "D:/Github/my-project"
                      : "/Users/dev/my-project 或 D:/Workspace/app"
                  }
                />
              </div>
              <Button
                type="button"
                disabled={browsing || projectModal.saving}
                onClick={() => void pickDirectory()}
              >
                {browsing ? "选择中…" : "浏览"}
              </Button>
            </div>
          </div>

          <div className="nx-field">
            <label className="nx-field-label" htmlFor="project-label-input">
              项目名称（可选）
            </label>
            <TextInput
              id="project-label-input"
              value={projectModal.label}
              onChange={(val) => setProjectModal((prev) => ({ ...prev, label: val }))}
              placeholder={inferredModalPlaceholder}
            />
          </div>

          {projectModal.editingId && (
            <div className="nx-row-between">
              <span className="nx-muted">项目唯一 ID</span>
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
