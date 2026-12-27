import React, { useEffect, useRef, useState } from "react";
import { apiPost, formatLiveElapsed, formatRelativeTime } from "../lib/api";
import type { BackgroundJobItem, TargetItem } from "../lib/api";
import {
  isFolderPickerBusyError,
  isTauriDesktop,
  pickLocalFolder,
  useDesktopConnectionInfo,
} from "../lib/tauriDesktop";
import {
  IconActivity,
  IconCheck,
  IconCompose,
  IconEdit,
  IconFolder,
  IconMessage,
  IconTrash,
} from "../components/Icons";
import { RemoteDirBrowserModal } from "../components/RemoteDirBrowserModal";
import {
  Badge,
  Button,
  CodeTag,
  EmptyState,
  Modal,
  PageHead,
  StatusIndicator,
  TableCard,
  TextInput,
  useToast,
} from "../components/ui";
import {
  DEFAULT_WORKSPACE_ID,
  type ContextMenuState,
  type LogicalSession,
} from "../features/workspace/workspaceTypes";
import {
  formatPath,
  isSubagentLiveRunning,
  projectDisplayName,
  providerDisplayLabel,
  subagentHasRunningJob,
} from "../features/workspace/workspaceUtils";

export interface WorkspaceFolderPageProps {
  folderId: string;
  selectedProject: TargetItem | null;
  defaultRoot: string;
  remoteAdminMode?: boolean;
  localExecutorDisabled?: boolean;
  onDefaultRootUpdated?: () => void;
  sessions: LogicalSession[];
  globalRunningJobs: BackgroundJobItem[];
  longestGlobalRunningMs: number;
  nowTick: number;
  resolveSessionTitle: (s: LogicalSession) => string;
  onCopyText: (text: string, msg: string) => void;
  onEditProject: (proj: TargetItem) => void;
  onDeleteProject: (proj: TargetItem) => void;
  onOpenNewChat: (proj: TargetItem | typeof DEFAULT_WORKSPACE_ID | null) => void;
  onEnterSession: (sessionId: string) => void;
  onJumpToRunningJobs: () => void;
  openContextMenu: (e: React.MouseEvent, menu: NonNullable<ContextMenuState>) => void;
}

export function WorkspaceFolderPage({
  folderId,
  selectedProject,
  defaultRoot,
  remoteAdminMode = false,
  localExecutorDisabled = false,
  onDefaultRootUpdated,
  sessions,
  globalRunningJobs,
  longestGlobalRunningMs,
  nowTick,
  resolveSessionTitle,
  onCopyText,
  onEditProject,
  onDeleteProject,
  onOpenNewChat,
  onEnterSession,
  onJumpToRunningJobs,
  openContextMenu,
}: WorkspaceFolderPageProps) {
  const toast = useToast();
  const desktopConn = useDesktopConnectionInfo();
  const dirPath = formatPath(selectedProject ? selectedProject.path : defaultRoot);
  const [rootModalOpen, setRootModalOpen] = useState(false);
  const [rootInput, setRootInput] = useState("");
  const [rootSaving, setRootSaving] = useState(false);
  const [rootBrowsing, setRootBrowsing] = useState(false);
  const [localBrowseOpen, setLocalBrowseOpen] = useState(false);
  const browseSeqRef = useRef(0);

  const closeDefaultRootModal = () => {
    browseSeqRef.current += 1;
    setRootBrowsing(false);
    setLocalBrowseOpen(false);
    setRootModalOpen(false);
  };

  useEffect(() => {
    if (selectedProject || remoteAdminMode) {
      browseSeqRef.current += 1;
      setRootBrowsing(false);
      setLocalBrowseOpen(false);
      setRootModalOpen(false);
    }
  }, [selectedProject, remoteAdminMode]);

  const openDefaultRootModal = () => {
    browseSeqRef.current += 1;
    setRootBrowsing(false);
    setLocalBrowseOpen(false);
    setRootInput(formatPath(defaultRoot));
    setRootModalOpen(true);
  };

  const handleBrowseDefaultRoot = async () => {
    const seq = ++browseSeqRef.current;
    setRootBrowsing(true);
    const initialPath = rootInput.trim() || defaultRoot;
    try {
      if (isTauriDesktop()) {
        if (remoteAdminMode || desktopConn?.mode === "remote") {
          setLocalBrowseOpen(true);
          return;
        }
        const picked = await pickLocalFolder({
          title: "选择默认工作区目录",
          defaultPath: initialPath,
        });
        if (seq !== browseSeqRef.current) return;
        if (picked) {
          setRootInput(formatPath(picked));
        }
        return;
      }
      const res = await apiPost<{ path?: string }>("/api/browse", {
        path: initialPath,
        title: "选择默认工作区目录",
      });
      if (seq !== browseSeqRef.current) return;
      if (res.path) {
        setRootInput(formatPath(res.path));
      }
    } catch (e) {
      if (seq !== browseSeqRef.current) return;
      if (isFolderPickerBusyError(e)) {
        const msg = e instanceof Error ? e.message : String(e || "");
        toast(msg, "info");
      } else {
        setLocalBrowseOpen(true);
      }
    } finally {
      if (seq === browseSeqRef.current) {
        setRootBrowsing(false);
      }
    }
  };

  const handleSaveDefaultRoot = async () => {
    const next = rootInput.trim();
    if (!next) {
      toast("请填写默认工作区目录路径", "error");
      return;
    }
    setRootSaving(true);
    try {
      await apiPost("/api/root", { root: next });
      toast("已更新默认工作区目录", "success");
      closeDefaultRootModal();
      onDefaultRootUpdated?.();
    } catch (e) {
      toast((e as Error).message || "更新默认工作区目录失败", "error");
    } finally {
      setRootSaving(false);
    }
  };

  return (
    <div className="st-page-container">
      <PageHead
        fused
        meta={
          <>
            <h2 className="st-page-head__title">
              {selectedProject ? projectDisplayName(selectedProject) : "默认工作区"}
            </h2>
            {selectedProject && <CodeTag>{selectedProject.id}</CodeTag>}
            <CodeTag
              title="点击复制工作路径"
              onClick={() => onCopyText(dirPath, "已复制工作路径")}
            >
              <IconFolder size={13} />
              <span>{dirPath || "-"}</span>
            </CodeTag>
          </>
        }
        actions={
          <>
            {globalRunningJobs.length > 0 && (
              <button
                type="button"
                className="ws-live-jobs-pill"
                title="存在正在后台运行的进程，点击查看实时输出流"
                onClick={onJumpToRunningJobs}
              >
                <span className="ws-live-jobs-pill__dot" />
                <IconActivity size={13} />
                <span>{globalRunningJobs.length} 个后台进程</span>
                <span className="ws-live-jobs-pill__timer">
                  {formatLiveElapsed(longestGlobalRunningMs, true)}
                </span>
              </button>
            )}
            {selectedProject ? (
              (!remoteAdminMode || localExecutorDisabled) && (
                <>
                  <Button onClick={() => onEditProject(selectedProject)}>
                    <IconEdit size={15} />
                    编辑
                  </Button>
                  <Button
                    variant="ghost"
                    className="nx-btn--hover-danger"
                    onClick={() => onDeleteProject(selectedProject)}
                  >
                    <IconTrash size={15} />
                    删除
                  </Button>
                </>
              )
            ) : (
              !remoteAdminMode &&
              !localExecutorDisabled && (
                <Button onClick={openDefaultRootModal}>
                  <IconEdit size={15} />
                  修改目录
                </Button>
              )
            )}
            <Button
              variant="primary"
              onClick={() => onOpenNewChat(selectedProject ?? DEFAULT_WORKSPACE_ID)}
            >
              <IconCompose size={15} />
              新建会话
            </Button>
          </>
        }
      />

      <div key={`ws-${folderId}`} className="st-stage-body st-stage-in">
        <TableCard fusedTop>
          {sessions.length === 0 ? (
            <EmptyState
              icon={<IconMessage size={20} />}
              title="该工作区暂无会话"
              desc="点击右上角「新建会话」进入启动台组装绑定指令，即可在此目录开始协作。"
              action={
                <Button
                  size="sm"
                  variant="primary"
                  onClick={() => onOpenNewChat(selectedProject ?? DEFAULT_WORKSPACE_ID)}
                >
                  <IconCompose size={14} />
                  新建会话
                </Button>
              }
            />
          ) : (
            <div className="st-table-wrap">
              <table className="st-table">
                <thead>
                  <tr>
                    <th>会话名称</th>
                    <th>连接状态</th>
                    <th>并行子代理</th>
                    <th>关联平台</th>
                    <th className="is-right">最近活跃</th>
                  </tr>
                </thead>
                <tbody>
                  {sessions.map((s) => {
                    const prov = providerDisplayLabel(s.webProvider, s.clientName);
                    const runningSubs = s.subagents.filter((sa) =>
                      isSubagentLiveRunning(
                        sa,
                        nowTick,
                        subagentHasRunningJob(sa, globalRunningJobs)
                      )
                    ).length;
                    return (
                      <tr
                        key={s.id}
                        tabIndex={0}
                        className="is-clickable"
                        onClick={() => onEnterSession(s.id)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter" || e.key === " ") {
                            e.preventDefault();
                            onEnterSession(s.id);
                          }
                        }}
                        onContextMenu={(e) =>
                          openContextMenu(e, { x: 0, y: 0, kind: "session", session: s })
                        }
                      >
                        <td>
                          <span className="nx-strong">{resolveSessionTitle(s)}</span>
                        </td>
                        <td>
                          <StatusIndicator
                            tone={s.active ? "success" : "neutral"}
                            label={s.active ? "活跃" : "休眠"}
                          />
                        </td>
                        <td>
                          {s.subagents.length > 0 ? (
                            <Badge tone={runningSubs > 0 ? "brand" : "neutral"}>
                              {runningSubs > 0
                                ? `${runningSubs} / ${s.subagents.length} 运行中`
                                : `${s.subagents.length} 个记录`}
                            </Badge>
                          ) : (
                            <span className="nx-muted">-</span>
                          )}
                        </td>
                        <td>
                          <Badge>{prov.label}</Badge>
                        </td>
                        <td className="is-right">
                          <span className="nx-muted">{formatRelativeTime(s.lastSeen)}</span>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          )}
        </TableCard>
      </div>

      <Modal
        open={rootModalOpen}
        title="修改默认工作区目录"
        onClose={() => {
          if (!rootSaving) closeDefaultRootModal();
        }}
        footer={
          <>
            <Button disabled={rootSaving} onClick={closeDefaultRootModal}>
              取消
            </Button>
            <Button
              variant="primary"
              disabled={rootSaving || !rootInput.trim()}
              onClick={() => void handleSaveDefaultRoot()}
            >
              <IconCheck size={16} />
              {rootSaving ? "保存中…" : "保存"}
            </Button>
          </>
        }
      >
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (!rootSaving) void handleSaveDefaultRoot();
          }}
        >
          <div className="nx-field">
            <label className="nx-field-label" htmlFor="default-root-input">
              本地目录路径
            </label>
            <div className="nx-row" style={{ flexWrap: "nowrap" }}>
              <div className="nx-flex-1">
                <TextInput
                  id="default-root-input"
                  autoFocus
                  mono
                  value={rootInput}
                  onChange={setRootInput}
                  placeholder="D:/code/my-project"
                />
              </div>
              <Button
                type="button"
                disabled={rootBrowsing || rootSaving}
                onClick={() => void handleBrowseDefaultRoot()}
              >
                {rootBrowsing ? "选择中…" : "浏览"}
              </Button>
            </div>
            <p className="nx-muted" style={{ marginTop: 8 }}>
              修改后立即生效，作为未绑定具体工作目标时的默认沙箱根目录（不支持盘符根目录或系统目录）。
            </p>
          </div>
          <button type="submit" hidden aria-hidden="true" />
        </form>
      </Modal>

      <RemoteDirBrowserModal
        open={rootModalOpen && localBrowseOpen}
        nodeId="local"
        nodeLabel="本机主控 (local)"
        initialPath={rootInput}
        onSelect={(picked) => setRootInput(formatPath(picked))}
        onClose={() => setLocalBrowseOpen(false)}
      />
    </div>
  );
}
