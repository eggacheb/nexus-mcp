import React from "react";
import { formatLiveElapsed, formatRelativeTime } from "../lib/api";
import type { BackgroundJobItem, TargetItem } from "../lib/api";
import {
  IconActivity,
  IconCompose,
  IconEdit,
  IconFolder,
  IconMessage,
  IconTrash,
} from "../components/Icons";
import {
  Badge,
  Button,
  CodeTag,
  EmptyState,
  PageHead,
  StatusIndicator,
  TableCard,
} from "../components/ui";
import {
  DEFAULT_WORKSPACE_ID,
  type ContextMenuState,
  type LogicalSession,
} from "../features/workspace/workspaceTypes";
import {
  formatPath,
  projectDisplayName,
  providerDisplayLabel,
} from "../features/workspace/workspaceUtils";

export interface WorkspaceFolderPageProps {
  folderId: string;
  selectedProject: TargetItem | null;
  defaultRoot: string;
  sessions: LogicalSession[];
  globalRunningJobs: BackgroundJobItem[];
  longestGlobalRunningMs: number;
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
  sessions,
  globalRunningJobs,
  longestGlobalRunningMs,
  resolveSessionTitle,
  onCopyText,
  onEditProject,
  onDeleteProject,
  onOpenNewChat,
  onEnterSession,
  onJumpToRunningJobs,
  openContextMenu,
}: WorkspaceFolderPageProps) {
  const dirPath = formatPath(selectedProject ? selectedProject.path : defaultRoot);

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
            {selectedProject && (
              <>
                <Button onClick={() => onEditProject(selectedProject)}>
                  <IconEdit size={15} />
                  编辑
                </Button>
                <Button
                  variant="ghost"
                  className="vgo-btn--hover-danger"
                  onClick={() => onDeleteProject(selectedProject)}
                >
                  <IconTrash size={15} />
                  删除
                </Button>
              </>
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
                    const runningSubs = s.subagents.filter((sa) => sa.active).length;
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
    </div>
  );
}
