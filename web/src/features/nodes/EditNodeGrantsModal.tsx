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
        width={540}
        title={`节点设置 · ${displayNode?.id ?? ""}`}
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
            onSubmit={(e) => {
              e.preventDefault();
              void handleSave();
            }}
          >
            <div className="nx-field">
              <label className="nx-field-label" htmlFor="edit-node-label-input">
                设备显示名称
              </label>
              <TextInput
                id="edit-node-label-input"
                autoFocus
                selectOnFocus
                size="sm"
                value={label}
                onChange={setLabel}
                placeholder="例如：客厅 Mac Studio"
              />
            </div>

            {remoteMode ? (
              <div className="st-banner" style={{ marginTop: 12 }}>
                <span className="nx-muted">
                  当前处于远程管理模式：禁止修改工作节点目录白名单与限制开关，请在本机面板操作。
                </span>
              </div>
            ) : (
              <>
                <SettingRow
                  title="启用节点目录白名单限制"
                  desc="开启后仅允许主控访问下方授权列表内的目录；关闭时按项目沙箱根隔离"
                >
                  <Switch
                    checked={restricted}
                    label="启用节点目录白名单限制"
                    onChange={setRestricted}
                  />
                </SettingRow>

                {restricted && (
                  <div className="nx-stack">
                    <div className="nx-field">
                      <label className="nx-field-label" htmlFor="edit-node-grant-input">
                        新增授权目录
                  </label>
                  <div className="nx-row" style={{ flexWrap: "nowrap" }}>
                    <div className="nx-flex-1">
                      <TextInput
                        id="edit-node-grant-input"
                        mono
                        size="sm"
                        value={newPath}
                        onChange={setNewPath}
                        placeholder="D:/Workspace 或 /home/dev/projects"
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
                    尚未添加授权目录（当前将拒绝一切文件与命令访问）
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
