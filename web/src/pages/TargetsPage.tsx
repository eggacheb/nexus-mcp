import { useCallback, useEffect, useMemo, useState } from "react";
import { apiDelete, apiGet, apiPost } from "../lib/api";
import type { AllowedPathItem, TargetItem, TargetsResponse } from "../lib/api";
import { formatPath } from "../lib/path";
import {
  IconEdit,
  IconFolder,
  IconFolderShield,
  IconPlus,
  IconSearch,
  IconShield,
  IconTerminal,
  IconTrash,
} from "../components/Icons";
import {
  AccentTile,
  Badge,
  Button,
  Card,
  CardHead,
  ConfirmDialog,
  CopyButton,
  EmptyState,
  Modal,
  Segmented,
  Switch,
  TextInput,
  useToast,
} from "../components/ui";

type ExtMode = "ro" | "rw";

const EXT_MODE_OPTIONS: { value: ExtMode; label: string }[] = [
  { value: "ro", label: "只读" },
  { value: "rw", label: "可读写" },
];

export function TargetsPage({ onCountChange }: { onCountChange?: (n: number) => void }) {
  const toast = useToast();
  const [targets, setTargets] = useState<TargetItem[]>([]);
  const [allowedPaths, setAllowedPaths] = useState<AllowedPathItem[]>([]);
  const [defaultRoot, setDefaultRoot] = useState("");
  const [savedRoot, setSavedRoot] = useState("");
  const [requireBinding, setRequireBinding] = useState(false);
  const [savingRoot, setSavingRoot] = useState(false);
  const [query, setQuery] = useState("");

  const [extPath, setExtPath] = useState("");
  const [extMode, setExtMode] = useState<ExtMode>("ro");
  const [addingExt, setAddingExt] = useState(false);

  const [modalOpen, setModalOpen] = useState(false);
  const [editing, setEditing] = useState<TargetItem | null>(null);
  const [formId, setFormId] = useState("");
  const [formLabel, setFormLabel] = useState("");
  const [formPath, setFormPath] = useState("");
  const [savingTarget, setSavingTarget] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState<TargetItem | null>(null);

  const load = useCallback(async () => {
    try {
      const data = await apiGet<TargetsResponse>("/api/targets");
      setTargets((data.targets ?? []).map((t) => ({ ...t, path: formatPath(t.path) })));
      setAllowedPaths((data.allowedPaths ?? []).map((a) => ({ ...a, path: formatPath(a.path) })));
      const normalizedRoot = formatPath(data.defaultRoot);
      setDefaultRoot(normalizedRoot);
      setSavedRoot(normalizedRoot);
      setRequireBinding(Boolean(data.requireTargetBinding));
      onCountChange?.((data.targets ?? []).length);
    } catch (err) {
      toast((err as Error).message, "error");
    }
  }, [onCountChange, toast]);

  useEffect(() => { void load(); }, [load]);

  const filteredTargets = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return targets;
    return targets.filter(
      (t) =>
        t.id.toLowerCase().includes(q) ||
        (t.label ?? "").toLowerCase().includes(q) ||
        formatPath(t.path).toLowerCase().includes(q),
    );
  }, [targets, query]);

  const roCount = allowedPaths.filter((item) => item.readonly).length;
  const rwCount = allowedPaths.length - roCount;
  const rootDirty = formatPath(defaultRoot.trim()) !== savedRoot;

  const browseFolder = async (initial: string): Promise<string | null> => {
    try {
      const res = await apiPost<{ path?: string; cancelled?: boolean }>("/api/browse", { path: formatPath(initial) });
      return res.cancelled || !res.path ? null : formatPath(res.path);
    } catch (err) {
      toast((err as Error).message, "error");
      return null;
    }
  };

  const handleTogglePolicy = async (next: boolean) => {
    try {
      await apiPost("/api/targets/policy", { requireTargetBinding: next });
      setRequireBinding(next);
      toast(next ? "已开启未绑定目标拦截" : "已关闭未绑定目标拦截", "success");
    } catch (err) {
      toast((err as Error).message, "error");
    }
  };

  const handleSaveRoot = async () => {
    const cleanRoot = formatPath(defaultRoot.trim());
    if (!cleanRoot) return;
    setSavingRoot(true);
    try {
      await apiPost("/api/root", { root: cleanRoot });
      setDefaultRoot(cleanRoot);
      setSavedRoot(cleanRoot);
      toast("默认根目录已保存", "success");
      await load();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setSavingRoot(false);
    }
  };

  const handleAddAllowed = async () => {
    const cleanPath = formatPath(extPath.trim());
    if (!cleanPath) {
      toast("请填写或选择目录路径", "error");
      return;
    }
    setAddingExt(true);
    try {
      const readonly = extMode === "ro";
      const res = await apiPost<{ allowedPaths: AllowedPathItem[] }>("/api/allowed-paths", {
        path: cleanPath,
        readonly,
      });
      setAllowedPaths((res.allowedPaths ?? []).map((a) => ({ ...a, path: formatPath(a.path) })));
      setExtPath("");
      toast(`已放行目录（${readonly ? "只读" : "可读写"}）`, "success");
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setAddingExt(false);
    }
  };

  const handleToggleAllowedMode = async (item: AllowedPathItem) => {
    try {
      const res = await apiPost<{ allowedPaths: AllowedPathItem[] }>("/api/allowed-paths", {
        path: formatPath(item.path),
        readonly: !item.readonly,
        label: item.label,
      });
      setAllowedPaths((res.allowedPaths ?? []).map((a) => ({ ...a, path: formatPath(a.path) })));
      toast(`已切换为${!item.readonly ? "只读" : "可读写"}`, "success");
    } catch (err) {
      toast((err as Error).message, "error");
    }
  };

  const handleRemoveAllowed = async (p: string) => {
    try {
      const res = await apiPost<{ allowedPaths: AllowedPathItem[] }>("/api/allowed-paths/remove", { path: formatPath(p) });
      setAllowedPaths((res.allowedPaths ?? []).map((a) => ({ ...a, path: formatPath(a.path) })));
      toast("已移除外部授权目录", "success");
    } catch (err) {
      toast((err as Error).message, "error");
    }
  };

  const openCreateModal = () => {
    setEditing(null);
    setFormId("");
    setFormLabel("");
    setFormPath("");
    setModalOpen(true);
  };

  const openEditModal = (t: TargetItem) => {
    setEditing(t);
    setFormId(t.id);
    setFormLabel(t.label ?? "");
    setFormPath(formatPath(t.path));
    setModalOpen(true);
  };

  const handleSaveTarget = async () => {
    const cleanPath = formatPath(formPath.trim());
    if (!formId.trim() || !cleanPath) {
      toast("目标 ID 和目录路径不能为空", "error");
      return;
    }
    setSavingTarget(true);
    try {
      await apiPost("/api/targets", {
        id: formId.trim(),
        path: cleanPath,
        label: formLabel.trim() || null,
        nodeId: editing?.nodeId ?? "local",
      });
      toast(editing ? "项目目标已更新" : "项目目标已创建", "success");
      setModalOpen(false);
      await load();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setSavingTarget(false);
    }
  };

  const handleConfirmDelete = async () => {
    if (!confirmDelete) return;
    try {
      await apiDelete(`/api/targets/${encodeURIComponent(confirmDelete.id)}`);
      toast(`已删除目标 ${confirmDelete.id}`, "success");
      setConfirmDelete(null);
      await load();
    } catch (err) {
      toast((err as Error).message, "error");
    }
  };

  return (
    <div className="vgo-container win-view-in">
      <section className="tgt-kpi-strip" aria-label="工作区概览">
        <div className="tgt-kpi">
          <div className="tgt-kpi__left">
            <AccentTile accent="var(--rail-blue)">
              <IconFolder size={18} />
            </AccentTile>
            <div className="tgt-kpi__meta">
              <span className="tgt-kpi__label">项目目标</span>
              <span className="tgt-kpi__value">
                {targets.length}
                <span className="tgt-kpi__sub">可绑定工作区</span>
              </span>
            </div>
          </div>
          <Button variant="tonal" size="sm" onClick={openCreateModal}>
            <IconPlus size={14} />
            新增
          </Button>
        </div>

        <div className="tgt-kpi">
          <div className="tgt-kpi__left">
            <AccentTile accent="var(--rail-teal)">
              <IconFolderShield size={18} />
            </AccentTile>
            <div className="tgt-kpi__meta">
              <span className="tgt-kpi__label">外部放行目录</span>
              <span className="tgt-kpi__value">
                {allowedPaths.length}
                <span className="tgt-kpi__sub">
                  只读 {roCount} · 读写 {rwCount}
                </span>
              </span>
            </div>
          </div>
          <Badge tone={allowedPaths.length > 0 ? "success" : "neutral"}>
            {allowedPaths.length > 0 ? "白名单生效" : "未放行"}
          </Badge>
        </div>

        <div className="tgt-kpi">
          <div className="tgt-kpi__left">
            <AccentTile accent="var(--rail-amber)">
              <IconShield size={18} />
            </AccentTile>
            <div className="tgt-kpi__meta">
              <span className="tgt-kpi__label">未绑定目标时拦截</span>
              <span className="tgt-kpi__value">
                <Badge tone={requireBinding ? "warning" : "neutral"}>
                  {requireBinding ? "强制 target_bind" : "回落默认根目录"}
                </Badge>
              </span>
            </div>
          </div>
          <Switch checked={requireBinding} onChange={handleTogglePolicy} label="未绑定目标时拦截" />
        </div>
      </section>

      <div className="tgt-bento">
        <Card>
          <CardHead
            icon={<IconFolder size={18} />}
            accent="var(--rail-blue)"
            title="项目目标"
            badge={<Badge tone="brand">{targets.length} 个</Badge>}
            trailing={
              <>
                {targets.length > 0 && (
                  <TextInput
                    size="sm"
                    className="tgt-search"
                    prefix={<IconSearch size={13} />}
                    value={query}
                    onChange={setQuery}
                    placeholder="筛选 ID 或路径"
                  />
                )}
                <Button variant="primary" size="sm" onClick={openCreateModal}>
                  <IconPlus size={14} />
                  新增目标
                </Button>
              </>
            }
          />

          {targets.length === 0 ? (
            <EmptyState
              icon={<IconFolder size={22} />}
              title="暂无项目目标"
              action={
                <Button variant="tonal" size="sm" onClick={openCreateModal}>
                  <IconPlus size={14} />
                  新建首个目标
                </Button>
              }
            />
          ) : filteredTargets.length === 0 ? (
            <EmptyState
              icon={<IconSearch size={20} />}
              title="无匹配项目目标"
              action={
                <Button size="sm" onClick={() => setQuery("")}>
                  清除筛选
                </Button>
              }
            />
          ) : (
            <div className="tgt-grid">
              {filteredTargets.map((t) => (
                <article key={t.id} className="tgt-item">
                  <div className="tgt-item__top">
                    <span className="tgt-item__title">{t.label || t.id}</span>
                    <div className="nx-row">
                      <Badge tone="brand">{t.id}</Badge>
                      <Badge>{t.nodeId || "local"}</Badge>
                    </div>
                  </div>
                  <div className="tgt-item__path">{formatPath(t.path)}</div>
                  <div className="tgt-item__actions">
                    <CopyButton
                      text={`请调用 target_bind 工具绑定到 "${t.id}"`}
                      label="复制绑定指令"
                      variant="tonal"
                    />
                    <div className="nx-row">
                      <Button size="sm" onClick={() => openEditModal(t)}>
                        <IconEdit size={14} />
                        编辑
                      </Button>
                      <Button size="sm" variant="danger" onClick={() => setConfirmDelete(t)}>
                        <IconTrash size={14} />
                        删除
                      </Button>
                    </div>
                  </div>
                </article>
              ))}
            </div>
          )}
        </Card>

        <div className="tgt-aside">
          <Card>
            <CardHead
              icon={<IconTerminal size={18} />}
              accent="var(--rail-amber)"
              title="默认沙箱根目录"
              trailing={rootDirty ? <Badge tone="warning">待保存</Badge> : <Badge tone="success">已生效</Badge>}
            />
            <div className="tgt-composer">
              <TextInput
                mono
                value={defaultRoot}
                onChange={(val) => setDefaultRoot(formatPath(val))}
                placeholder="D:/Github/nexus-mcp"
                onKeyDown={(e) => { if (e.key === "Enter") void handleSaveRoot(); }}
              />
              <div className="nx-row-between">
                <Button
                  size="sm"
                  onClick={async () => {
                    const picked = await browseFolder(defaultRoot);
                    if (picked) setDefaultRoot(picked);
                  }}
                >
                  浏览目录
                </Button>
                <Button variant="primary" size="sm" disabled={savingRoot || !rootDirty} onClick={handleSaveRoot}>
                  {savingRoot ? "保存中…" : "保存根目录"}
                </Button>
              </div>
            </div>
          </Card>

          <Card>
            <CardHead
              icon={<IconFolderShield size={18} />}
              accent="var(--rail-teal)"
              title="外部授权目录"
              badge={<Badge tone="success">{allowedPaths.length} 个</Badge>}
            />

            <div className="tgt-composer">
              <div className="nx-row">
                <TextInput
                  className="nx-flex-1"
                  mono
                  value={extPath}
                  onChange={(val) => setExtPath(formatPath(val))}
                  placeholder="D:/Github/vaultora"
                  onKeyDown={(e) => { if (e.key === "Enter") void handleAddAllowed(); }}
                />
                <Button
                  size="sm"
                  onClick={async () => {
                    const picked = await browseFolder(extPath || defaultRoot);
                    if (picked) setExtPath(picked);
                  }}
                >
                  浏览
                </Button>
              </div>
              <div className="nx-row-between">
                <Segmented size="sm" value={extMode} options={EXT_MODE_OPTIONS} onChange={setExtMode} />
                <Button variant="primary" size="sm" disabled={addingExt} onClick={handleAddAllowed}>
                  <IconPlus size={14} />
                  {addingExt ? "添加中…" : "放行目录"}
                </Button>
              </div>
            </div>

            {allowedPaths.length > 0 && (
              <div className="tgt-allow-list">
                {allowedPaths.map((item) => (
                  <div key={item.path} className="tgt-allow-item">
                    <div className="tgt-allow-item__path">{formatPath(item.path)}</div>
                    <div className="tgt-allow-item__foot">
                      <Badge tone={item.readonly ? "success" : "warning"}>
                        {item.readonly ? "只读" : "可读写"}
                      </Badge>
                      <div className="nx-row">
                        <Button size="sm" variant="tonal" onClick={() => handleToggleAllowedMode(item)}>
                          切为{item.readonly ? "可读写" : "只读"}
                        </Button>
                        <Button size="sm" variant="danger" onClick={() => handleRemoveAllowed(item.path)}>
                          移除
                        </Button>
                      </div>
                    </div>
                  </div>
                ))}
              </div>
            )}
          </Card>
        </div>
      </div>

      <Modal
        open={modalOpen}
        title={editing ? `编辑目标：${editing.id}` : "新增项目目标"}
        onClose={() => setModalOpen(false)}
        footer={
          <>
            <Button size="sm" onClick={() => setModalOpen(false)}>取消</Button>
            <Button variant="primary" size="sm" disabled={savingTarget} onClick={handleSaveTarget}>
              {savingTarget ? "保存中…" : "保存目标"}
            </Button>
          </>
        }
      >
        <div className="vgo-field">
          <span className="vgo-field-label">target_id</span>
          <TextInput
            mono
            value={formId}
            disabled={Boolean(editing)}
            onChange={setFormId}
            placeholder="nexus-mcp"
          />
        </div>
        <div className="vgo-field">
          <span className="vgo-field-label">显示名称（可选）</span>
          <TextInput value={formLabel} onChange={setFormLabel} placeholder="主仓库" />
        </div>
        <div className="vgo-field">
          <span className="vgo-field-label">本地目录路径</span>
          <div className="nx-row">
            <TextInput
              className="nx-flex-1"
              mono
              value={formPath}
              onChange={(val) => setFormPath(formatPath(val))}
              placeholder="D:/Github/my-project"
            />
            <Button
              size="sm"
              onClick={async () => {
                const picked = await browseFolder(formPath || defaultRoot);
                if (picked) setFormPath(picked);
              }}
            >
              浏览
            </Button>
          </div>
        </div>
      </Modal>

      <ConfirmDialog
        open={Boolean(confirmDelete)}
        title="删除项目目标"
        message={confirmDelete ? `确认删除目标「${confirmDelete.label || confirmDelete.id}」（${formatPath(confirmDelete.path)}）？不会删除磁盘文件。` : ""}
        confirmLabel="确认删除"
        danger
        onConfirm={() => void handleConfirmDelete()}
        onCancel={() => setConfirmDelete(null)}
      />
    </div>
  );
}
