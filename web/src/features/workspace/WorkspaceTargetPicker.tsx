import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import type { NodeItem, TargetItem } from "../../lib/api";
import {
  IconCheck,
  IconChevronDown,
  IconFolder,
  IconFolderPlus,
  IconSearch,
} from "../../components/Icons";
import { useEscapeLayer } from "../../components/ui";
import { DEFAULT_WORKSPACE_ID } from "./workspaceTypes";
import { formatPath, projectDisplayName } from "./workspaceUtils";

export interface WorkspaceTargetPickerProps {
  targets: TargetItem[];
  selectedProject: TargetItem | null;
  defaultRoot: string;
  nodeMap: Map<string, NodeItem>;
  onSelectTarget: (targetId: string) => void;
  onOpenCreateProject: () => void;
}

export function WorkspaceTargetPicker({
  targets,
  selectedProject,
  defaultRoot,
  nodeMap,
  onSelectTarget,
  onOpenCreateProject,
}: WorkspaceTargetPickerProps) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const popRef = useRef<HTMLDivElement | null>(null);
  const [pos, setPos] = useState<{ top: number; left: number; minWidth: number }>({
    top: 0,
    left: 0,
    minWidth: 320,
  });

  useEscapeLayer(open, () => setOpen(false));

  const updatePosition = () => {
    const el = triggerRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    const width = Math.max(320, Math.min(420, rect.width + 80));
    const maxLeft = Math.max(12, window.innerWidth - width - 16);
    setPos({
      top: rect.bottom + 6,
      left: Math.min(rect.left, maxLeft),
      minWidth: width,
    });
  };

  useLayoutEffect(() => {
    if (!open) return;
    updatePosition();
    const onResizeOrScroll = () => updatePosition();
    window.addEventListener("resize", onResizeOrScroll);
    window.addEventListener("scroll", onResizeOrScroll, true);
    return () => {
      window.removeEventListener("resize", onResizeOrScroll);
      window.removeEventListener("scroll", onResizeOrScroll, true);
    };
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (triggerRef.current?.contains(target) || popRef.current?.contains(target)) {
        return;
      }
      setOpen(false);
    };
    window.addEventListener("mousedown", onPointerDown);
    return () => window.removeEventListener("mousedown", onPointerDown);
  }, [open]);

  const filteredTargets = useMemo(() => {
    const kw = query.trim().toLowerCase();
    if (!kw) return targets;
    return targets.filter((t) => {
      const name = projectDisplayName(t).toLowerCase();
      const path = formatPath(t.path).toLowerCase();
      const nodeLabel = (nodeMap.get(t.nodeId)?.label ?? t.nodeId ?? "").toLowerCase();
      return name.includes(kw) || path.includes(kw) || nodeLabel.includes(kw);
    });
  }, [targets, query, nodeMap]);

  const showDefaultInList = useMemo(() => {
    const kw = query.trim().toLowerCase();
    if (!kw) return true;
    return (
      "默认工作区".includes(kw) ||
      "default".includes(kw) ||
      formatPath(defaultRoot).toLowerCase().includes(kw)
    );
  }, [query, defaultRoot]);

  const selectedRemoteNode =
    selectedProject && selectedProject.nodeId && selectedProject.nodeId !== "local"
      ? nodeMap.get(selectedProject.nodeId) ?? null
      : null;
  const selectedOffline = Boolean(
    selectedProject &&
      selectedProject.nodeId &&
      selectedProject.nodeId !== "local" &&
      (!selectedRemoteNode || !selectedRemoteNode.online)
  );

  const currentLabel = selectedProject
    ? projectDisplayName(selectedProject)
    : "默认工作区";

  return (
    <>
      <button
        ref={triggerRef}
        type="button"
        aria-haspopup="listbox"
        aria-expanded={open}
        className={`nc-picker-trigger ${open ? "is-open" : ""}`.trim()}
        onClick={() => {
          setOpen((v) => {
            if (v) setQuery("");
            return !v;
          });
        }}
      >
        <IconFolder size={15} className="nc-picker-trigger__icon" />
        <span className="nc-picker-trigger__name">{currentLabel}</span>
        {selectedProject && selectedProject.nodeId && selectedProject.nodeId !== "local" && (
          <span
            className={`nc-picker-trigger__node ${selectedOffline ? "is-offline" : ""}`.trim()}
          >
            {selectedRemoteNode?.label || selectedProject.nodeId}
          </span>
        )}
        <IconChevronDown
          size={13}
          className={`nc-picker-trigger__chev ${open ? "is-open" : ""}`.trim()}
        />
      </button>

      {open &&
        typeof document !== "undefined" &&
        createPortal(
          <div
            ref={popRef}
            role="listbox"
            aria-label="选择目标工作区"
            className="nc-picker-pop vgo-fade-in"
            style={{
              top: pos.top,
              left: pos.left,
              width: pos.minWidth,
            }}
          >
            {targets.length >= 4 && (
              <div className="nc-picker-pop__search">
                <IconSearch size={14} />
                <input
                  autoFocus
                  type="text"
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  placeholder="搜索工作区或路径…"
                />
              </div>
            )}

            <div className="nc-picker-pop__list">
              {showDefaultInList && (
                <button
                  type="button"
                  role="option"
                  aria-selected={!selectedProject}
                  className={`nc-picker-item ${!selectedProject ? "is-selected" : ""}`.trim()}
                  onClick={() => {
                    onSelectTarget(DEFAULT_WORKSPACE_ID);
                    setOpen(false);
                    setQuery("");
                  }}
                >
                  <div className="nc-picker-item__main">
                    <span className="nc-picker-item__title">默认工作区</span>
                    <span className="nc-picker-item__path">
                      {formatPath(defaultRoot) || "本机默认根目录"}
                    </span>
                  </div>
                  {!selectedProject && (
                    <span className="nc-picker-item__check">
                      <IconCheck size={14} />
                    </span>
                  )}
                </button>
              )}

              {filteredTargets.map((t) => {
                const isSelected = selectedProject?.id === t.id;
                const isRemote = Boolean(t.nodeId && t.nodeId !== "local");
                const node = isRemote ? nodeMap.get(t.nodeId) : null;
                const online = !isRemote || Boolean(node?.online);

                return (
                  <button
                    key={t.id}
                    type="button"
                    role="option"
                    aria-selected={isSelected}
                    className={`nc-picker-item ${isSelected ? "is-selected" : ""}`.trim()}
                    onClick={() => {
                      onSelectTarget(t.id);
                      setOpen(false);
                      setQuery("");
                    }}
                  >
                    <div className="nc-picker-item__main">
                      <div className="nc-picker-item__row">
                        <span className="nc-picker-item__title">{projectDisplayName(t)}</span>
                        {isRemote && (
                          <span
                            className={`nc-picker-item__node ${online ? "is-online" : "is-offline"}`}
                          >
                            <span className="nc-picker-item__dot" />
                            {node?.label || t.nodeId}
                          </span>
                        )}
                      </div>
                      <span className="nc-picker-item__path">{formatPath(t.path)}</span>
                    </div>
                    {isSelected && (
                      <span className="nc-picker-item__check">
                        <IconCheck size={14} />
                      </span>
                    )}
                  </button>
                );
              })}

              {!showDefaultInList && filteredTargets.length === 0 && (
                <div className="nc-picker-pop__empty">没有匹配的工作区</div>
              )}
            </div>

            <div className="nc-picker-pop__foot">
              <button
                type="button"
                className="nc-picker-pop__add"
                onClick={() => {
                  setOpen(false);
                  setQuery("");
                  onOpenCreateProject();
                }}
              >
                <IconFolderPlus size={14} />
                <span>新建工作项目…</span>
              </button>
            </div>
          </div>,
          document.body
        )}
    </>
  );
}
