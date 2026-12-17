import { useCallback, useEffect, useState } from "react";
import { apiPost } from "../lib/api";
import type { RemoteBrowseEntry, RemoteBrowseResponse } from "../lib/api";
import { IconFolder, IconFolderOpen, IconRefresh } from "./Icons";
import { Badge, Button, Modal, TextInput, useToast } from "./ui";

interface RemoteDirBrowserModalProps {
  open: boolean;
  nodeId: string;
  nodeLabel: string;
  initialPath?: string;
  bypassGrants?: boolean;
  onSelect: (path: string) => void;
  onClose: () => void;
}

function normalizeDirInput(raw: string): string {
  const s = raw.trim().replace(/\\/g, "/");
  if (/^[A-Za-z]:$/.test(s)) {
    return `${s}/`;
  }
  return s;
}

export function RemoteDirBrowserModal({
  open,
  nodeId,
  nodeLabel,
  initialPath = "",
  bypassGrants = false,
  onSelect,
  onClose,
}: RemoteDirBrowserModalProps) {
  const toast = useToast();
  const [loading, setLoading] = useState(false);
  const [current, setCurrent] = useState("");
  const [parent, setParent] = useState<string | null>(null);
  const [entries, setEntries] = useState<RemoteBrowseEntry[]>([]);
  const [manualInput, setManualInput] = useState("");
  const [restricted, setRestricted] = useState(false);

  const loadDir = useCallback(
    async (targetPath: string, fallbackToRootOnError = false) => {
      const normalizedTarget = normalizeDirInput(targetPath);
      setLoading(true);
      try {
        const res = await apiPost<RemoteBrowseResponse>(
          `/api/nodes/${encodeURIComponent(nodeId)}/browse`,
          { path: normalizedTarget, bypassGrants }
        );
        const normCurrent = normalizeDirInput(res.current ?? "");
        setCurrent(normCurrent);
        setManualInput(normCurrent);
        setParent(
          res.parent === null || res.parent === undefined
            ? null
            : res.parent.replace(/\\/g, "/")
        );
        setEntries(
          (res.entries ?? []).map((e) => ({
            ...e,
            path: normalizeDirInput(e.path),
          }))
        );
        setRestricted(Boolean(res.restricted));
      } catch (err) {
        if (fallbackToRootOnError && normalizedTarget !== "") {
          try {
            const res = await apiPost<RemoteBrowseResponse>(
              `/api/nodes/${encodeURIComponent(nodeId)}/browse`,
              { path: "", bypassGrants }
            );
            const normCurrent = normalizeDirInput(res.current ?? "");
            setCurrent(normCurrent);
            setManualInput(normCurrent);
            setParent(
              res.parent === null || res.parent === undefined
                ? null
                : res.parent.replace(/\\/g, "/")
            );
            setEntries(
              (res.entries ?? []).map((e) => ({
                ...e,
                path: normalizeDirInput(e.path),
              }))
            );
            setRestricted(Boolean(res.restricted));
            return;
          } catch (rootErr) {
            toast((rootErr as Error).message, "error");
            return;
          }
        }
        toast((err as Error).message, "error");
      } finally {
        setLoading(false);
      }
    },
    [nodeId, bypassGrants, toast]
  );

  useEffect(() => {
    if (!open) return;
    setCurrent("");
    setParent(null);
    setEntries([]);
    const start = normalizeDirInput(initialPath);
    setManualInput(start);
    void loadDir(start, true);
  }, [open, nodeId, initialPath, loadDir]);

  const handleConfirm = () => {
    const chosen = normalizeDirInput(manualInput.trim() || current.trim());
    if (!chosen) {
      toast("请先进入并选定一个具体目录", "error");
      return;
    }
    onSelect(chosen);
    onClose();
  };

  return (
    <Modal
      open={open}
      title={`浏览目录 · ${nodeLabel}`}
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>取消</Button>
          <Button
            variant="primary"
            disabled={!current.trim() && !manualInput.trim()}
            onClick={handleConfirm}
          >
            选定此目录
          </Button>
        </>
      }
    >
      <div className="rdir-browser">
        <div className="rdir-toolbar">
          <div className="nx-flex-1">
            <TextInput
              autoFocus
              mono
              size="sm"
              value={manualInput}
              onChange={setManualInput}
              placeholder={restricted ? "从下方授权目录进入…" : "输入绝对路径回车跳转，如 D:/Projects"}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.nativeEvent.isComposing) {
                  e.preventDefault();
                  void loadDir(manualInput.trim());
                }
              }}
            />
          </div>
          <Button
            size="sm"
            disabled={loading}
            onClick={() => void loadDir(manualInput.trim())}
          >
            跳转
          </Button>
          <Button
            size="sm"
            variant="ghost"
            disabled={loading}
            aria-label="刷新目录"
            onClick={() => void loadDir(current)}
          >
            <IconRefresh size={16} className={loading ? "is-spinning" : ""} />
          </Button>
        </div>

        <div className="rdir-crumb">
          <span className="rdir-crumb__path nx-mono">
            {current || (restricted ? "节点已授权根目录列表" : "磁盘 / 根目录列表")}
          </span>
          {restricted && <Badge>白名单受限</Badge>}
        </div>

        <div className="rdir-list" role="listbox" aria-label="远程文件夹列表">
          {parent !== null && (
            <button
              type="button"
              className="rdir-item rdir-item--up"
              disabled={loading}
              onClick={() => void loadDir(parent)}
            >
              <IconFolderOpen size={17} />
              <span className="rdir-item__name">.. 返回上级</span>
            </button>
          )}

          {loading && entries.length === 0 ? (
            <div className="rdir-empty">正在读取节点目录…</div>
          ) : entries.length === 0 ? (
            <div className="rdir-empty">
              {!current
                ? restricted
                  ? "该节点已开启白名单限制，但尚未配置任何授权目录"
                  : "未读取到可用根目录，请在上方输入绝对路径跳转"
                : "当前目录下没有子文件夹，可直接点击右下角「选定此目录」"}
            </div>
          ) : (
            entries.map((entry) => (
              <button
                key={entry.path}
                type="button"
                className="rdir-item"
                disabled={loading}
                onClick={() => void loadDir(entry.path)}
              >
                <IconFolder size={17} />
                <span className="rdir-item__name">{entry.name}</span>
                {entry.readonly && <Badge>只读</Badge>}
              </button>
            ))
          )}
        </div>
      </div>
    </Modal>
  );
}
