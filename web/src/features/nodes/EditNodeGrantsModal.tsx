import { useEffect, useRef, useState } from "react";
import { apiPost } from "../../lib/api";
import type { NodeGrantItem, NodeItem } from "../../lib/api";
import { IconTrash } from "../../components/Icons";
import { RemoteDirBrowserModal } from "../../components/RemoteDirBrowserModal";
import {
  Button,
  CodeTag,
  Modal,
  SettingRow,
  Switch,
  TextInput,
  useToast,
} from "../../components/ui";

export function formatNodeGrantPath(p: string): string {
  const s = p.replace(/\\/g, "/");
  if (/^[A-Za-z]:$/.test(s)) {
    return `${s}/`;
  }
  return s;
}

export interface EditNodeGrantsModalProps {
  node: NodeItem | null;
  remoteMode?: boolean;
  onClose: () => void;
  onSaved: () => void | Promise<void>;
}

export function EditNodeGrantsModal({
  node,
  remoteMode = false,
  onClose,
  onSaved,
}: EditNodeGrantsModalProps) {
  const toast = useToast();
  const lastNodeRef = useRef<NodeItem | null>(null);
  if (node) {
    lastNodeRef.current = node;
  }
  const displayNode = node ?? lastNodeRef.current;

  const [label, setLabel] = useState("");
  const [restricted, setRestricted] = useState(false);
  const [grants, setGrants] = useState<NodeGrantItem[]>([]);
  const [newPath, setNewPath] = useState("");
  const [newReadonly, setNewReadonly] = useState(false);
  const [saving, setSaving] = useState(false);
  const [browseOpen, setBrowseOpen] = useState(false);

  useEffect(() => {
    if (!node) {
      setBrowseOpen(false);
      return;
    }
    setLabel(node.label);
    setRestricted(Boolean(node.restricted));
    setGrants(
      (node.grants ?? []).map((g) => ({
        ...g,
        path: formatNodeGrantPath(g.path),
      }))
    );
    setNewPath("");
    setNewReadonly(false);
    setSaving(false);
  }, [node]);

  const handleAddGrant = () => {
    const cleaned = formatNodeGrantPath(newPath.trim());
    if (!cleaned) {
      toast("请填写或浏览要授权的节点目录路径", "error");
      return;
    }
    if (grants.some((g) => g.path.toLowerCase() === cleaned.toLowerCase())) {
      toast("该目录已在授权列表中", "info");
      return;
    }
    setGrants((prev) => [...prev, { path: cleaned, readonly: newReadonly }]);
    setNewPath("");
  };

  const handleSave = async () => {
    if (!displayNode || saving) return;
    setSaving(true);
    try {
      const bodyPayload = remoteMode
        ? { label: label.trim() || displayNode.id }
        : {
            label: label.trim() || displayNode.id,
            restricted,
            grants,
          };
      await apiPost(`/api/nodes/${encodeURIComponent(displayNode.id)}/update`, bodyPayload);
      toast("节点设置已更新", "success");
      onClose();
      await onSaved();
    } catch (err) {
      toast((err as Error).message, "error");
      setSaving(false);
    }
  };

  return (
    <>
      <Modal
        open={Boolean(node)}
        width={480}
        title="编辑节点"
        onClose={onClose}
        footer={
          <>
            <Button size="sm" onClick={onClose}>
              取消
            </Button>
            <Button
              size="sm"
              variant="primary"
              disabled={saving}
              onClick={() => void handleSave()}
            >
              {saving ? "保存中…" : "保存"}
            </Button>
          </>
        }
      >
        {displayNode && (
          <form
            className="nx-stack"
            onSubmit={(e) => {
              e.preventDefault();
              void handleSave();
            }}
          >
            <div className="nx-field">
              <div className="nx-row-between">
                <label className="nx-field-label" htmlFor="edit-node-label-input">
                  名称
                </label>
                <CodeTag>{displayNode.id}</CodeTag>
              </div>
              <TextInput
                id="edit-node-label-input"
                autoFocus
                selectOnFocus
                size="sm"
                value={label}
                onChange={setLabel}
                placeholder="例如：Mac Studio"
              />
            </div>

            {remoteMode ? (
              <span className="nx-muted" style={{ fontSize: 12 }}>
                远程模式仅可修改名称，目录白名单请在本机面板调整
              </span>
            ) : (
              <>
                <div className="st-dlg-divider-list">
                  <SettingRow title="目录白名单">
                    <Switch
                      checked={restricted}
                      label="目录白名单"
                      onChange={setRestricted}
                    />
                  </SettingRow>
                </div>

                {restricted && (
                  <div className="nx-stack">
                    <div className="nx-field">
                      <label className="nx-field-label" htmlFor="edit-node-grant-input">
                        授权目录
                      </label>
                  <div className="nx-row" style={{ flexWrap: "nowrap" }}>
                    <div className="nx-flex-1">
                      <TextInput
                        id="edit-node-grant-input"
                        mono
                        size="sm"
                        value={newPath}
                        onChange={setNewPath}
                        placeholder="D:/Workspace"
                        onKeyDown={(e) => {
                          if (e.key === "Enter" && !e.nativeEvent.isComposing) {
                            e.preventDefault();
                            if (newPath.trim()) {
                              handleAddGrant();
                            } else {
                              void handleSave();
                            }
                          }
                        }}
                      />
                    </div>
                    {displayNode.online && (
                      <Button size="sm" onClick={() => setBrowseOpen(true)}>
                        浏览
                      </Button>
                    )}
                    <Button
                      size="sm"
                      variant={newReadonly ? "tonal" : "standard"}
                      onClick={() => setNewReadonly((prev) => !prev)}
                    >
                      {newReadonly ? "只读" : "读写"}
                    </Button>
                    <Button size="sm" variant="primary" onClick={handleAddGrant}>
                      添加
                    </Button>
                  </div>
                </div>

                {grants.length === 0 ? (
                  <p className="st-dlg-tip">
                    暂无授权目录（当前将拒绝访问）
                  </p>
                ) : (
                  <div className="nx-list">
                    {grants.map((g, idx) => (
                      <div key={g.path} className="nx-list-row">
                        <CodeTag>{g.path}</CodeTag>
                        <div className="nx-row">
                          <Button
                            size="xs"
                            variant={g.readonly ? "tonal" : "standard"}
                            onClick={() => {
                              setGrants((prev) => {
                                const next = [...prev];
                                next[idx] = { ...g, readonly: !g.readonly };
                                return next;
                              });
                            }}
                          >
                            {g.readonly ? "只读" : "读写"}
                          </Button>
                          <Button
                            size="xs"
                            variant="ghost"
                            className="nx-btn--hover-danger"
                            onClick={() =>
                              setGrants((prev) => prev.filter((_, i) => i !== idx))
                            }
                          >
                            <IconTrash size={14} />
                          </Button>
                        </div>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            )}
              </>
            )}
            <button type="submit" hidden aria-hidden="true" />
          </form>
        )}
      </Modal>

      {displayNode && !remoteMode && (
        <RemoteDirBrowserModal
          open={Boolean(node) && browseOpen}
          nodeId={displayNode.id}
          nodeLabel={label || displayNode.id}
          initialPath={newPath}
          bypassGrants
          onSelect={(picked) => setNewPath(picked)}
          onClose={() => setBrowseOpen(false)}
        />
      )}
    </>
  );
}
