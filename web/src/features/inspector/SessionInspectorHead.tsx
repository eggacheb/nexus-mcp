import React from "react";
import { formatLiveElapsed, formatRelativeTime } from "../../lib/api";
import type { BackgroundJobItem, TargetItem } from "../../lib/api";
import { openExternalUrl } from "../../lib/tauriDesktop";
import {
  IconActivity,
  IconArrowLeft,
  IconCheck,
  IconEdit,
  IconExternalLink,
  IconFolder,
  IconLink,
  IconMoreHorizontal,
  IconRestore,
  IconTrash,
} from "../../components/Icons";
import {
  Badge,
  Button,
  CodeTag,
  PageHead,
  StatusIndicator,
  useToast,
} from "../../components/ui";
import {
  DEFAULT_WORKSPACE_ID,
  type ContextMenuState,
  type LogicalSession,
} from "../workspace/workspaceTypes";
import {
  computeJobLiveElapsed,
  isExternalWebUrl,
  isSubagentLiveRunning,
  projectDisplayName,
  providerDisplayLabel,
  shortSid,
  subagentHasRunningJob,
} from "../workspace/workspaceUtils";

export interface SessionInspectorHeadProps {
  selectedSession: LogicalSession;
  selectedWorkspaceProject: TargetItem | null;
  globalRunningJobs: BackgroundJobItem[];
  sessionRunningJobs: BackgroundJobItem[];
  longestGlobalRunningMs: number;
  nowTick: number;
  jobsFetchedAt: number;
  copiedKey: string | null;
  resolveSessionTitle: (s: LogicalSession) => string;
  resolveSessionWorkspacePath: (s: LogicalSession) => string;
  onCopyText: (text: string, msg: string, inlineKey?: string) => void;
  openRenameSession: (s: LogicalSession) => void;
  openWebLinkModal: (s: LogicalSession) => Promise<void>;
  openAnchorMenu: (
    e: React.MouseEvent<HTMLButtonElement>,
    menu: NonNullable<ContextMenuState>
  ) => void;
  jumpToRunningJobs: (preferGlobalStage?: boolean) => void;
  replayMode?: boolean;
  onBackToHistory?: () => void;
  onRestoreSession?: () => void;
  onDeletePermanent?: () => void;
}

export function SessionInspectorHead({
  selectedSession,
  selectedWorkspaceProject,
  globalRunningJobs,
  sessionRunningJobs,
  longestGlobalRunningMs,
  nowTick,
  jobsFetchedAt,
  copiedKey,
  resolveSessionTitle,
  resolveSessionWorkspacePath,
  onCopyText,
  openRenameSession,
  openWebLinkModal,
  openAnchorMenu,
  jumpToRunningJobs,
  replayMode = false,
  onBackToHistory,
  onRestoreSession,
  onDeletePermanent,
}: SessionInspectorHeadProps) {
  const toast = useToast();
  const openWebUrlWithFeedback = (url: string) => {
    void openExternalUrl(url).then((ok) => {
      if (!ok) toast("无法打开外部网页链接，请检查链接或系统默认浏览器", "error");
    });
  };
  const sessionProviderMeta = providerDisplayLabel(
    selectedSession.webProvider,
    selectedSession.clientName
  );
  const activeSubCount = selectedSession.subagents.filter((sa) =>
    isSubagentLiveRunning(sa, nowTick, subagentHasRunningJob(sa, sessionRunningJobs))
  ).length;
  const isRemovedProject = Boolean(
    selectedSession.targetId &&
      selectedSession.targetId !== DEFAULT_WORKSPACE_ID &&
      !selectedWorkspaceProject
  );
  const wsPath = isRemovedProject ? "" : resolveSessionWorkspacePath(selectedSession);
  const workspaceDisplayText = isRemovedProject
    ? `已移除项目 (${selectedSession.targetId})`
    : selectedWorkspaceProject
      ? `${projectDisplayName(selectedWorkspaceProject)} · ${wsPath || "-"}`
      : wsPath || "-";
  const handleCopyWorkspaceTag = () => {
    if (isRemovedProject && selectedSession.targetId) {
      onCopyText(selectedSession.targetId, "已复制已移除项目 ID");
    } else {
      onCopyText(wsPath, "已复制工作路径");
    }
  };
  const hasWebUrl = isExternalWebUrl(selectedSession.webUrl);

  if (replayMode) {
    const timeRef = selectedSession.archived
      ? selectedSession.archivedAt || selectedSession.lastSeen
      : selectedSession.lastSeen;
    return (
      <PageHead
        meta={
          <>
            {onBackToHistory && (
              <Button size="sm" variant="ghost" onClick={onBackToHistory}>
                <IconArrowLeft size={14} />
                <span>历史归档</span>
              </Button>
            )}
            <h2 className="st-page-head__title">{resolveSessionTitle(selectedSession)}</h2>
            {selectedSession.archived ? (
              <Badge tone="neutral">已归档</Badge>
            ) : selectedSession.active ? (
              <StatusIndicator tone="success" label="运行中" />
            ) : selectedSession.lifecycleStatus === "dormant" ? (
              <Badge tone="neutral">休眠</Badge>
            ) : (
              <Badge tone="neutral">已结束</Badge>
            )}
            {timeRef > 0 && (
              <span className="nx-muted">
                {selectedSession.archived ? "归档于 " : "更新于 "}
                {formatRelativeTime(timeRef)}
              </span>
            )}
            {selectedSession.subagents.length > 0 && (
              <Badge tone={activeSubCount > 0 ? "brand" : "neutral"}>
                {selectedSession.subagents.length} 子代理
              </Badge>
            )}
            <CodeTag
              title={
                isRemovedProject
                  ? "该项目已从工作区移除，点击复制原项目 ID"
                  : "点击复制历史会话工作路径"
              }
              onClick={handleCopyWorkspaceTag}
            >
              <IconFolder size={13} />
              <span>{workspaceDisplayText}</span>
            </CodeTag>
          </>
        }
        actions={
          <>
            {hasWebUrl && (
              <Button
                size="sm"
                onClick={() => openWebUrlWithFeedback(selectedSession.webUrl!)}
              >
                <span>网页会话</span>
                <IconExternalLink size={13} />
              </Button>
            )}
            {selectedSession.archived && onRestoreSession && (
              <Button size="sm" variant="tonal" onClick={onRestoreSession}>
                <IconRestore size={14} />
                <span>恢复到工作区</span>
              </Button>
            )}
            {onDeletePermanent && (
              <Button
                size="sm"
                variant="ghost"
                className="nx-btn--hover-danger"
                onClick={onDeletePermanent}
              >
                <IconTrash size={14} />
                <span>彻底删除…</span>
              </Button>
            )}
          </>
        }
      />
    );
  }

  return (
    <PageHead
      meta={
        <>
          <h2 className="st-page-head__title">{resolveSessionTitle(selectedSession)}</h2>
          <StatusIndicator
            tone={selectedSession.active ? "success" : "neutral"}
            label={selectedSession.active ? "活跃" : "休眠"}
          />
          {selectedSession.subagents.length > 0 && (
            <Badge tone={activeSubCount > 0 ? "brand" : "neutral"}>
              {activeSubCount > 0
                ? `${activeSubCount}/${selectedSession.subagents.length} 子代理`
                : `${selectedSession.subagents.length} 子代理`}
            </Badge>
          )}
          <CodeTag
            title={
              isRemovedProject
                ? "该项目已从工作区移除，点击复制原项目 ID"
                : "点击复制当前工作路径"
            }
            onClick={handleCopyWorkspaceTag}
          >
            <IconFolder size={13} />
            <span>{workspaceDisplayText}</span>
          </CodeTag>
          <div className="nx-row" style={{ gap: 2 }}>
            <button
              type="button"
              className="ws-tool-btn"
              title="重命名会话"
              onClick={() => openRenameSession(selectedSession)}
            >
              <IconEdit size={14} />
            </button>
            <button
              type="button"
              className="ws-tool-btn"
              title="更多会话操作"
              onClick={(e) =>
                openAnchorMenu(e, {
                  x: 0,
                  y: 0,
                  menuKey: `topbar-sess-${selectedSession.id}`,
                  kind: "session",
                  session: selectedSession,
                })
              }
            >
              <IconMoreHorizontal size={14} />
            </button>
          </div>
        </>
      }
      actions={
        <>
          {globalRunningJobs.length > 0 && (
            <button
              type="button"
              className="ws-live-jobs-pill"
              title="存在正在后台运行的进程，点击查看实时输出流"
              onClick={() => jumpToRunningJobs(false)}
            >
              <span className="ws-live-jobs-pill__dot" />
              <IconActivity size={13} />
              <span>
                {sessionRunningJobs.length > 0
                  ? `${sessionRunningJobs.length} 个后台进程`
                  : `全局 ${globalRunningJobs.length} 个进程`}
              </span>
              <span className="ws-live-jobs-pill__timer">
                {formatLiveElapsed(
                  sessionRunningJobs.length > 0
                    ? Math.max(
                        ...sessionRunningJobs.map((j) =>
                          computeJobLiveElapsed(j, nowTick, jobsFetchedAt)
                        )
                      )
                    : longestGlobalRunningMs,
                  true
                )}
              </span>
            </button>
          )}

          <div className="ws-web-capsule">
            <button
              type="button"
              className="ws-web-capsule__main"
              title={
                selectedSession.webUrl
                  ? `网页会话：${selectedSession.webUrl}（点击修改关联）`
                  : "点击关联浏览器中的网页会话链接或 ID"
              }
              onClick={() => void openWebLinkModal(selectedSession)}
            >
              <span
                className={`ws-web-capsule__dot ${selectedSession.webUrl ? "is-bound" : ""}`}
              />
              <span className={`ws-web-capsule__provider ${sessionProviderMeta.cls}`}>
                {sessionProviderMeta.label}
              </span>
              <span className="ws-web-capsule__id">
                {selectedSession.webChatId || `#${shortSid(selectedSession.id)}`}
              </span>
            </button>

            <span className="ws-web-capsule__sep" />

            <button
              type="button"
              className={`ws-web-capsule__btn ${copiedKey === "web-url" ? "is-copied" : ""}`.trim()}
              title={
                selectedSession.webUrl
                  ? "复制网页会话链接"
                  : "尚未关联链接，点击粘贴网页会话地址"
              }
              onClick={() => {
                if (selectedSession.webUrl) {
                  onCopyText(selectedSession.webUrl, "已复制网页会话链接", "web-url");
                } else {
                  void openWebLinkModal(selectedSession);
                }
              }}
            >
              {copiedKey === "web-url" ? <IconCheck size={14} /> : <IconLink size={14} />}
            </button>

            <button
              type="button"
              className="ws-web-capsule__btn"
              title={
                selectedSession.webUrl
                  ? "在浏览器中打开该网页会话"
                  : "尚未关联链接，点击设置网页直达地址"
              }
              onClick={() => {
                if (hasWebUrl) {
                  openWebUrlWithFeedback(selectedSession.webUrl!);
                } else {
                  void openWebLinkModal(selectedSession);
                }
              }}
            >
              <IconExternalLink size={14} />
            </button>
          </div>
        </>
      }
    />
  );
}
