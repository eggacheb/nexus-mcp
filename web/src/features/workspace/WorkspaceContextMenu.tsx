import React, { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import type { TargetItem } from "../../lib/api";
import {
  IconArchive,
  IconCompose,
  IconCopy,
  IconEdit,
  IconFilter,
  IconFolder,
  IconFolderPlus,
  IconLink,
  IconPin,
  IconTrash,
} from "../../components/Icons";
import { useEscapeLayer, usePresence } from "../../components/ui";
import {
  DEFAULT_WORKSPACE_ID,
  type ContextMenuState,
  type LogicalSession,
} from "./workspaceTypes";
import {
  buildBindSessionPrompt,
  buildNewDefaultChatPrompt,
  buildNewProjectChatPrompt,
  formatPath,
  projectDisplayName,
} from "./workspaceUtils";

export interface WorkspaceContextMenuProps {
  ctxMenu: ContextMenuState;
  onClose: () => void;
  defaultRoot: string;
  targetMap: Map<string, TargetItem>;
  focusActive: boolean;
  setFocusActive: React.Dispatch<React.SetStateAction<boolean>>;
  isSessionPinned: (s: LogicalSession) => boolean;
  resolveSessionWorkspacePath: (s: LogicalSession) => string;
  onCopyText: (text: string, msg: string) => void;
  openNewChatView: (proj: TargetItem | typeof DEFAULT_WORKSPACE_ID | null) => void;
  openCreateProject: () => void;
  openEditProject: (proj: TargetItem) => void;
  onConfirmDeleteProject: (proj: TargetItem) => void;
  togglePinSession: (s: LogicalSession) => void;
  openRenameSession: (s: LogicalSession) => void;
  openWebLinkModal: (s: LogicalSession) => Promise<void>;
  handleArchiveSession: (s: LogicalSession) => Promise<void>;
  onConfirmPermanentDeleteSession: (s: LogicalSession) => void;
  busySid?: string | null;
  pruning?: boolean;
  remoteAdminMode?: boolean;
}

export function WorkspaceContextMenu({
  ctxMenu,
  onClose,
  defaultRoot,
  targetMap,
  focusActive,
  setFocusActive,
  isSessionPinned,
  resolveSessionWorkspacePath,
  onCopyText,
  openNewChatView,
  openCreateProject,
  openEditProject,
  onConfirmDeleteProject,
  togglePinSession,
  openRenameSession,
  openWebLinkModal,
  handleArchiveSession,
  onConfirmPermanentDeleteSession,
  busySid,
  pruning = false,
  remoteAdminMode = false,
}: WorkspaceContextMenuProps) {
  const lastCtxMenuRef = useRef<NonNullable<ContextMenuState> | null>(null);
  if (ctxMenu) {
    lastCtxMenuRef.current = ctxMenu;
  }
  const ctxPresence = usePresence(Boolean(ctxMenu), 120);
  const menuRef = useRef<HTMLDivElement | null>(null);
  const [clampedPos, setClampedPos] = useState<{ left: number; top: number } | null>(null);

  useEscapeLayer(Boolean(ctxMenu), onClose);

  useLayoutEffect(() => {
    if (!ctxMenu) return;
    const el = menuRef.current;
    const w = el ? el.offsetWidth : 204;
    const h = el ? el.offsetHeight : 190;
    const left = Math.max(8, Math.min(ctxMenu.x, window.innerWidth - w - 8));
    const top = Math.max(8, Math.min(ctxMenu.y, window.innerHeight - h - 8));
    setClampedPos({ left, top });
  }, [ctxMenu]);

  useEffect(() => {
    if (!ctxPresence.mounted) {
      setClampedPos(null);
    }
  }, [ctxPresence.mounted]);

  useEffect(() => {
    if (!ctxMenu) return;
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (target && menuRef.current?.contains(target)) return;
      onClose();
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (!menuRef.current) return;
      if (
        e.key !== "ArrowDown" &&
        e.key !== "ArrowUp" &&
        e.key !== "Home" &&
        e.key !== "End"
      ) {
        return;
      }
      const items = Array.from(
        menuRef.current.querySelectorAll<HTMLButtonElement>(".ws-ctx-item:not(:disabled)")
      );
      if (items.length === 0) return;
      e.preventDefault();
      const curIdx = items.indexOf(document.activeElement as HTMLButtonElement);
      let nextIdx = 0;
      if (e.key === "ArrowDown") nextIdx = curIdx < 0 ? 0 : (curIdx + 1) % items.length;
      else if (e.key === "ArrowUp") {
        nextIdx = curIdx <= 0 ? items.length - 1 : (curIdx - 1) % items.length;
      } else if (e.key === "Home") nextIdx = 0;
      else if (e.key === "End") nextIdx = items.length - 1;
      items[nextIdx]?.focus();
    };
    document.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("scroll", onClose, true);
    window.addEventListener("resize", onClose);
    window.addEventListener("blur", onClose);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("scroll", onClose, true);
      window.removeEventListener("resize", onClose);
      window.removeEventListener("blur", onClose);
    };
  }, [ctxMenu, onClose]);

  if (!ctxPresence.mounted || !lastCtxMenuRef.current || typeof document === "undefined") {
    return null;
  }

  const activeMenu = ctxMenu ?? lastCtxMenuRef.current;

  return createPortal(
    <div
      ref={menuRef}
      data-state={clampedPos ? ctxPresence.state : "measuring"}
      className="ws-ctx-menu"
      style={{
        left: clampedPos ? clampedPos.left : activeMenu.x,
        top: clampedPos ? clampedPos.top : activeMenu.y,
        visibility: clampedPos ? "visible" : "hidden",
      }}
      role="menu"
      onClick={(e) => e.stopPropagation()}
      onContextMenu={(e) => e.preventDefault()}
    >
      {activeMenu.kind === "default_workspace" && (
        <>
          <button
            type="button"
            role="menuitem"
            className="ws-ctx-item"
            onClick={() => {
              openNewChatView(DEFAULT_WORKSPACE_ID);
              onClose();
            }}
          >
            <IconCompose size={15} />
            <span>在此新建会话</span>
          </button>
          <button
            type="button"
            role="menuitem"
            className="ws-ctx-item"
            onClick={() => {
              onCopyText(buildNewDefaultChatPrompt(), "已复制新建会话指令");
              onClose();
            }}
          >
            <IconCopy size={15} />
            <span>复制新建会话指令</span>
          </button>
          <button
            type="button"
            role="menuitem"
            className="ws-ctx-item"
            disabled={!defaultRoot}
            onClick={() => {
              onCopyText(formatPath(defaultRoot), "已复制工作路径");
              onClose();
            }}
          >
            <IconFolder size={15} />
            <span>复制工作路径</span>
          </button>
        </>
      )}

      {activeMenu.kind === "project" && (
        <>
          <button
            type="button"
            role="menuitem"
            className="ws-ctx-item"
            onClick={() => {
              openNewChatView(activeMenu.project);
              onClose();
            }}
          >
            <IconCompose size={15} />
            <span>在此新建会话</span>
          </button>
          <button
            type="button"
            role="menuitem"
            className="ws-ctx-item"
            onClick={() => {
              onCopyText(
                buildNewProjectChatPrompt(activeMenu.project),
                `已复制「${projectDisplayName(activeMenu.project)}」新建会话指令`
              );
              onClose();
            }}
          >
            <IconCopy size={15} />
            <span>复制新建会话指令</span>
          </button>
          <button
            type="button"
            role="menuitem"
            className="ws-ctx-item"
            onClick={() => {
              onCopyText(formatPath(activeMenu.project.path), "已复制工作路径");
              onClose();
            }}
          >
            <IconFolder size={15} />
            <span>复制工作路径</span>
          </button>
          <button
            type="button"
            role="menuitem"
            className="ws-ctx-item"
            onClick={() => {
              onCopyText(activeMenu.project.id, "已复制项目 ID");
              onClose();
            }}
          >
            <IconLink size={15} />
            <span>复制项目 ID</span>
          </button>
          {!remoteAdminMode && (
            <>
              <div className="ws-ctx-sep" role="separator" />
              <button
                type="button"
                role="menuitem"
                className="ws-ctx-item"
                onClick={() => {
                  openEditProject(activeMenu.project);
                  onClose();
                }}
              >
                <IconEdit size={15} />
                <span>编辑项目</span>
              </button>
              <button
                type="button"
                role="menuitem"
                className="ws-ctx-item is-danger"
                onClick={() => {
                  onConfirmDeleteProject(activeMenu.project);
                  onClose();
                }}
              >
                <IconTrash size={15} />
                <span>删除项目</span>
              </button>
            </>
          )}
        </>
      )}

      {activeMenu.kind === "session" && (
        <>
          <button
            type="button"
            role="menuitem"
            className="ws-ctx-item"
            onClick={() => {
              togglePinSession(activeMenu.session);
              onClose();
            }}
          >
            <IconPin size={15} />
            <span>{isSessionPinned(activeMenu.session) ? "取消置顶" : "置顶会话"}</span>
          </button>
          <button
            type="button"
            role="menuitem"
            className="ws-ctx-item"
            onClick={() => {
              openRenameSession(activeMenu.session);
              onClose();
            }}
          >
            <IconEdit size={15} />
            <span>重命名会话</span>
          </button>
          <button
            type="button"
            role="menuitem"
            className="ws-ctx-item"
            onClick={() => {
              void openWebLinkModal(activeMenu.session);
              onClose();
            }}
          >
            <IconLink size={15} />
            <span>关联网页会话链接</span>
          </button>
          <div className="ws-ctx-sep" role="separator" />
          <button
            type="button"
            role="menuitem"
            className="ws-ctx-item"
            onClick={() => {
              const proj = activeMenu.session.targetId
                ? targetMap.get(activeMenu.session.targetId) ?? null
                : null;
              onCopyText(
                buildBindSessionPrompt(activeMenu.session, proj),
                "已复制绑定此会话指令"
              );
              onClose();
            }}
          >
            <IconCopy size={15} />
            <span>复制绑定此会话指令</span>
          </button>
          <button
            type="button"
            role="menuitem"
            className="ws-ctx-item"
            onClick={() => {
              onCopyText(resolveSessionWorkspacePath(activeMenu.session), "已复制工作路径");
              onClose();
            }}
          >
            <IconFolder size={15} />
            <span>复制工作路径</span>
          </button>
          <div className="ws-ctx-sep" role="separator" />
          <button
            type="button"
            role="menuitem"
            className="ws-ctx-item"
            disabled={pruning || Boolean(busySid && busySid === activeMenu.session.id)}
            onClick={() => {
              void handleArchiveSession(activeMenu.session);
              onClose();
            }}
          >
            <IconArchive size={15} />
            <span>归档会话</span>
          </button>
          <button
            type="button"
            role="menuitem"
            className="ws-ctx-item is-danger"
            disabled={
              activeMenu.session.active ||
              pruning ||
              Boolean(busySid && busySid === activeMenu.session.id)
            }
            title={
              activeMenu.session.active
                ? "正在运行中的活跃会话不可直接彻底删除，请先归档或停止会话"
                : "从 SQLite 历史库彻底删除此会话及其工具调用记录"
            }
            onClick={() => {
              if (activeMenu.session.active) return;
              onConfirmPermanentDeleteSession(activeMenu.session);
              onClose();
            }}
          >
            <IconTrash size={15} />
            <span>
              {activeMenu.session.active ? "彻底删除（请先归档或停止）" : "彻底删除…"}
            </span>
          </button>
        </>
      )}

      {activeMenu.kind === "blank" && (
        <>
          <button
            type="button"
            role="menuitem"
            className="ws-ctx-item"
            onClick={() => {
              openNewChatView(null);
              onClose();
            }}
          >
            <IconCompose size={15} />
            <span>新建会话</span>
          </button>
          {!remoteAdminMode && (
            <button
              type="button"
              role="menuitem"
              className="ws-ctx-item"
              onClick={() => {
                openCreateProject();
                onClose();
              }}
            >
              <IconFolderPlus size={15} />
              <span>新建项目</span>
            </button>
          )}
          <button
            type="button"
            role="menuitem"
            className="ws-ctx-item"
            onClick={() => {
              setFocusActive((v) => !v);
              onClose();
            }}
          >
            <IconFilter size={15} />
            <span>{focusActive ? "显示全部会话" : "仅看活跃 AI"}</span>
          </button>
        </>
      )}
    </div>,
    document.body
  );
}
