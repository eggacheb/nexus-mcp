import { useState } from "react";
import { createPortal } from "react-dom";
import { apiPost, type UpstreamItem, type UpstreamsSnapshot } from "../../lib/api";
import { IconPlug, IconPlus, IconRefresh, IconTrash } from "../../components/Icons";
import {
  Button,
  CodeTag,
  EmptyState,
  Modal,
  StatusIndicator,
  Switch,
  TableCard,
  TextInput,
  useToast,
} from "../../components/ui";

const UPSTREAM_PLACEHOLDER = ["ht", "tps://mcp.example.com/mcp"].join("");

interface ExistingHeaderDraft {
  key: string;
  value: string;
  deleted: boolean;
}

interface NewHeaderDraft {
  key: string;
  value: string;
}

function parsePatternList(raw: string): string[] {
  return raw
    .split(/[\n,]+/)
    .map((s) => s.trim())
    .filter(Boolean);
}

function resolveUpstreamStateBadge(u: UpstreamItem): {
  tone: "success" | "warning" | "error" | "neutral";
  label: string;
} {
  const st = (u.state ?? "").trim().toLowerCase();
  if (!u.enabled || st === "disabled") {
    return { tone: "neutral", label: "已停用" };
  }
  if (st === "open") {
    return { tone: "error", label: u.error ? `熔断中：${u.error}` : "熔断中" };
  }
  if (st === "half-open") {
    return { tone: "warning", label: u.error ? `半开探测：${u.error}` : "半开探测" };
  }
  if (st === "ready") {
    return { tone: "success", label: "健康" };
  }
  if (st === "idle") {
    return {
      tone: u.error ? "error" : "neutral",
      label: u.error ? `待命：${u.error}` : "待命",
    };
  }
  return {
    tone: u.error ? "error" : "success",
    label: u.error || st || "健康",
  };
}

export function UpstreamsSection({
  active = true,
  loaded = true,
  upstreams,
  setUpstreams,
  headMetaSlot,
  headActionsSlot,
}: {
  active?: boolean;
  loaded?: boolean;
  upstreams: UpstreamItem[];
  setUpstreams: (items: UpstreamItem[]) => void;
  headMetaSlot?: HTMLElement | null;
  headActionsSlot?: HTMLElement | null;
}) {
  const toast = useToast();
  const [refreshingUpstreams, setRefreshingUpstreams] = useState(false);
  const [togglingUpstreamIds, setTogglingUpstreamIds] = useState<Record<string, boolean>>({});
  const [deletingUpstreamIds, setDeletingUpstreamIds] = useState<Record<string, boolean>>({});
  const [upModal, setUpModal] = useState(false);
  const [upId, setUpId] = useState("");
  const [upUrl, setUpUrl] = useState("");
  const [upPrefix, setUpPrefix] = useState("");
  const [upNoPrefix, setUpNoPrefix] = useState(false);
  const [creatingUpstream, setCreatingUpstream] = useState(false);

  const [editTarget, setEditTarget] = useState<UpstreamItem | null>(null);
  const [editUrl, setEditUrl] = useState("");
  const [editUrlOriginal, setEditUrlOriginal] = useState("");
  const [editPrefix, setEditPrefix] = useState("");
  const [editNoPrefix, setEditNoPrefix] = useState(false);
  const [editTimeoutMs, setEditTimeoutMs] = useState("");
  const [editAllow, setEditAllow] = useState("");
  const [editDeny, setEditDeny] = useState("");
  const [editDescriptionHint, setEditDescriptionHint] = useState("");
  const [editExistingHeaders, setEditExistingHeaders] = useState<ExistingHeaderDraft[]>([]);
  const [editNewHeaders, setEditNewHeaders] = useState<NewHeaderDraft[]>([]);
  const [savingEdit, setSavingEdit] = useState(false);

  const openEditModal = (u: UpstreamItem) => {
    setEditTarget(u);
    setEditUrl(u.url);
    setEditUrlOriginal(u.url);
    const isNoPrefix = u.prefix === "";
    setEditNoPrefix(isNoPrefix);
    setEditPrefix(!isNoPrefix && u.prefix && u.prefix !== u.id ? u.prefix : "");
    setEditTimeoutMs(typeof u.timeoutMs === "number" ? String(u.timeoutMs) : "");
    setEditAllow((u.allow ?? []).join(", "));
    setEditDeny((u.deny ?? []).join(", "));
    setEditDescriptionHint(u.descriptionHint ?? "");
    setEditExistingHeaders(
      (u.headerKeys ?? []).map((key) => ({ key, value: "", deleted: false }))
    );
    setEditNewHeaders([]);
  };

  const handleSaveEdit = async () => {
    if (!editTarget || savingEdit) return;
    setSavingEdit(true);
    try {
      const payload: Record<string, unknown> = { id: editTarget.id };
      const trimmedUrl = editUrl.trim();
      if (trimmedUrl && trimmedUrl !== editUrlOriginal) {
        payload.url = trimmedUrl;
      }
      payload.prefix = editNoPrefix ? "" : editPrefix.trim() || null;

      const timeoutTrim = editTimeoutMs.trim();
      if (!timeoutTrim) {
        payload.timeoutMs = null;
      } else {
        const parsed = Number(timeoutTrim);
        if (!Number.isFinite(parsed) || !Number.isInteger(parsed) || parsed < 500) {
          toast("超时时间必须为不小于 500 的整数毫秒", "error");
          setSavingEdit(false);
          return;
        }
        payload.timeoutMs = parsed;
      }

      const allowList = parsePatternList(editAllow);
      payload.allow = allowList.length > 0 ? allowList : null;

      const denyList = parsePatternList(editDeny);
      payload.deny = denyList.length > 0 ? denyList : null;

      payload.descriptionHint = editDescriptionHint.trim() || null;

      const headersPatch: Record<string, string | null> = {};
      for (const h of editExistingHeaders) {
        if (h.deleted) {
          headersPatch[h.key] = null;
        } else if (h.value.trim()) {
          headersPatch[h.key] = h.value.trim();
        }
      }
      for (const h of editNewHeaders) {
        const k = h.key.trim();
        const v = h.value.trim();
        if (!k) continue;
        if (!v) {
          toast(`新增请求头 ${k} 的值不能为空`, "error");
          setSavingEdit(false);
          return;
        }
        headersPatch[k] = v;
      }
      if (Object.keys(headersPatch).length > 0) {
        payload.headers = headersPatch;
      }

      const res = await apiPost<UpstreamsSnapshot>("/api/upstreams/update", payload);
      setUpstreams(res.upstreams ?? res.servers ?? []);
      setEditTarget(null);
      toast(`已更新上游 ${editTarget.id}`, "success");
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setSavingEdit(false);
    }
  };

  const handleCreateUpstream = async () => {
    if (creatingUpstream) return;
    if (!upId.trim() || !upUrl.trim()) {
      toast("ID 和 URL 不能为空", "error");
      return;
    }
    setCreatingUpstream(true);
    try {
      const prefixPayload = upNoPrefix
        ? { prefix: "" }
        : upPrefix.trim()
          ? { prefix: upPrefix.trim() }
          : {};
      const res = await apiPost<UpstreamsSnapshot>("/api/upstreams/create", {
        id: upId.trim(),
        url: upUrl.trim(),
        ...prefixPayload,
        enabled: true,
      });
      setUpstreams(res.upstreams ?? res.servers ?? []);
      setUpModal(false);
      setUpId("");
      setUpUrl("");
      setUpPrefix("");
      setUpNoPrefix(false);
      toast("已添加上游 MCP", "success");
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setCreatingUpstream(false);
    }
  };

  const handleToggleUpstream = async (id: string, enabled: boolean) => {
    setTogglingUpstreamIds((prev) => ({ ...prev, [id]: true }));
    try {
      const res = await apiPost<UpstreamsSnapshot>("/api/upstreams/toggle", { id, enabled });
      setUpstreams(res.upstreams ?? res.servers ?? []);
      toast(enabled ? `已启用 ${id}` : `已停用 ${id}`, "success");
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setTogglingUpstreamIds((prev) => {
        const next = { ...prev };
        delete next[id];
        return next;
      });
    }
  };

  const handleDeleteUpstream = async (id: string) => {
    if (deletingUpstreamIds[id]) return;
    setDeletingUpstreamIds((prev) => ({ ...prev, [id]: true }));
    try {
      const res = await apiPost<UpstreamsSnapshot>("/api/upstreams/delete", { id });
      setUpstreams(res.upstreams ?? res.servers ?? []);
      toast(`已删除上游 ${id}`, "success");
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setDeletingUpstreamIds((prev) => {
        const next = { ...prev };
        delete next[id];
        return next;
      });
    }
  };

  const useExternalHead = headMetaSlot !== undefined || headActionsSlot !== undefined;

  const headMetaContent =
    upstreams.length > 0 ? <span className="nx-muted">{upstreams.length}</span> : null;

  const headActionsContent = (
    <>
      {upstreams.length > 0 && (
        <Button
          size={useExternalHead ? "md" : "xs"}
          variant="ghost"
          title="刷新上游"
          aria-label="刷新上游"
          disabled={refreshingUpstreams}
          onClick={async () => {
            setRefreshingUpstreams(true);
            try {
              const res = await apiPost<UpstreamsSnapshot>("/api/upstreams/refresh", {});
              setUpstreams(res.upstreams ?? res.servers ?? []);
              toast("已刷新全部上游", "success");
            } catch (err) {
              toast((err as Error).message, "error");
            } finally {
              setRefreshingUpstreams(false);
            }
          }}
        >
          <IconRefresh size={useExternalHead ? 15 : 13} className={refreshingUpstreams ? "is-spinning" : ""} />
        </Button>
      )}
      <Button
        size={useExternalHead ? "md" : "xs"}
        variant="primary"
        onClick={() => setUpModal(true)}
      >
        <IconPlus size={useExternalHead ? 16 : 14} />
        添加上游
      </Button>
    </>
  );

  return (
    <>
      {useExternalHead &&
        active &&
        headMetaSlot &&
        headMetaContent &&
        createPortal(<div className="nx-row nx-fade-in">{headMetaContent}</div>, headMetaSlot)}
      {useExternalHead &&
        active &&
        headActionsSlot &&
        createPortal(
          <div className="nx-row nx-fade-in">{headActionsContent}</div>,
          headActionsSlot
        )}

      <TableCard
        barLeft={
          !useExternalHead ? (
            <>
              <strong>上游 MCP</strong>
              {upstreams.length > 0 && (
                <span className="nx-muted">{upstreams.length}</span>
              )}
            </>
          ) : undefined
        }
        barRight={!useExternalHead ? headActionsContent : undefined}
      >
        {upstreams.length === 0 ? (
          useExternalHead ? (
            <EmptyState
              icon={<IconPlug size={20} />}
              title={loaded ? "暂无上游 MCP" : "正在加载…"}
            />
          ) : null
        ) : (
          <div className="st-table-wrap">
            <table className="st-table">
              <thead>
                <tr>
                  <th>ID</th>
                  <th>状态</th>
                  <th>工具</th>
                  <th>URL</th>
                  <th className="is-right" aria-label="操作" />
                </tr>
              </thead>
              <tbody>
                {upstreams.map((u) => {
                  const stateMeta = resolveUpstreamStateBadge(u);
                  return (
                    <tr key={u.id} className={u.enabled ? "" : "is-muted"}>
                      <td>
                        <span className="nx-strong">{u.id}</span>
                      </td>
                      <td>
                        <StatusIndicator tone={stateMeta.tone} label={stateMeta.label} />
                      </td>
                      <td>
                        <span className="nx-muted" style={{ fontVariantNumeric: "tabular-nums" }}>
                          {u.toolCount ?? 0}
                        </span>
                      </td>
                      <td>
                        <CodeTag title={u.url}>{u.url}</CodeTag>
                      </td>
                      <td className="is-right">
                        <div className="st-table-actions" style={{ gap: 10 }}>
                          <Button
                            size="xs"
                            variant="ghost"
                            onClick={() => openEditModal(u)}
                          >
                            编辑
                          </Button>
                          <Switch
                            checked={u.enabled}
                            busy={Boolean(togglingUpstreamIds[u.id])}
                            onChange={(v) => void handleToggleUpstream(u.id, v)}
                            label={`切换 ${u.id}`}
                          />
                          <Button
                            size="xs"
                            variant="ghost"
                            className="nx-btn--hover-danger"
                            title={`删除上游 ${u.id}`}
                            disabled={Boolean(deletingUpstreamIds[u.id])}
                            onClick={() => void handleDeleteUpstream(u.id)}
                          >
                            <IconTrash size={14} />
                          </Button>
                        </div>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </TableCard>

      <Modal
        open={upModal}
        width={440}
        title="添加上游"
        onClose={() => setUpModal(false)}
        footer={
          <>
            <Button size="sm" onClick={() => setUpModal(false)}>
              取消
            </Button>
            <Button
              size="sm"
              variant="primary"
              disabled={creatingUpstream}
              onClick={() => void handleCreateUpstream()}
            >
              {creatingUpstream ? "添加中…" : "添加"}
            </Button>
          </>
        }
      >
        <form
          className="nx-stack"
          onSubmit={(e) => {
            e.preventDefault();
            void handleCreateUpstream();
          }}
        >
          <div className="nx-field">
            <label className="nx-field-label" htmlFor="up-id-input">
              ID
            </label>
            <TextInput
              id="up-id-input"
              autoFocus
              size="sm"
              mono
              value={upId}
              onChange={setUpId}
              placeholder="github"
            />
          </div>
          <div className="nx-field">
            <label className="nx-field-label" htmlFor="up-url-input">
              URL
            </label>
            <TextInput
              id="up-url-input"
              size="sm"
              mono
              value={upUrl}
              onChange={setUpUrl}
              placeholder={UPSTREAM_PLACEHOLDER}
            />
          </div>
          <div className="nx-field">
            <div className="nx-row-between">
              <label className="nx-field-label" htmlFor="up-prefix-input">
                工具前缀
              </label>
              <div className="nx-row" style={{ gap: 6 }}>
                <span className="nx-muted" style={{ fontSize: 12 }}>免前缀</span>
                <Switch checked={upNoPrefix} onChange={setUpNoPrefix} label="免前缀" />
              </div>
            </div>
            <TextInput
              id="up-prefix-input"
              size="sm"
              mono
              disabled={upNoPrefix}
              value={upNoPrefix ? "" : upPrefix}
              onChange={setUpPrefix}
              placeholder={upNoPrefix ? "原始工具名" : "默认同 ID"}
            />
          </div>
          <button type="submit" hidden aria-hidden="true" />
        </form>
      </Modal>

      <Modal
        open={Boolean(editTarget)}
        width={500}
        title={editTarget ? `编辑上游 · ${editTarget.id}` : "编辑上游"}
        onClose={() => setEditTarget(null)}
        footer={
          <>
            <Button size="sm" onClick={() => setEditTarget(null)}>
              取消
            </Button>
            <Button
              size="sm"
              variant="primary"
              disabled={savingEdit}
              onClick={() => void handleSaveEdit()}
            >
              {savingEdit ? "保存中…" : "保存"}
            </Button>
          </>
        }
      >
        <form
          className="nx-stack"
          onSubmit={(e) => {
            e.preventDefault();
            void handleSaveEdit();
          }}
        >
          <div className="nx-field">
            <label className="nx-field-label" htmlFor="up-edit-url">
              URL
            </label>
            <TextInput
              id="up-edit-url"
              size="sm"
              mono
              value={editUrl}
              onChange={setEditUrl}
              placeholder={UPSTREAM_PLACEHOLDER}
            />
          </div>

          <div style={{ display: "grid", gridTemplateColumns: "1fr 140px", gap: 10 }}>
            <div className="nx-field">
              <div className="nx-row-between">
                <label className="nx-field-label" htmlFor="up-edit-prefix">
                  工具前缀
                </label>
                <div className="nx-row" style={{ gap: 6 }}>
                  <span className="nx-muted" style={{ fontSize: 12 }}>免前缀</span>
                  <Switch checked={editNoPrefix} onChange={setEditNoPrefix} label="免前缀" />
                </div>
              </div>
              <TextInput
                id="up-edit-prefix"
                size="sm"
                mono
                disabled={editNoPrefix}
                value={editNoPrefix ? "" : editPrefix}
                onChange={setEditPrefix}
                placeholder={editNoPrefix ? "原始工具名" : "默认同 ID"}
              />
            </div>

            <div className="nx-field">
              <label className="nx-field-label" htmlFor="up-edit-timeout">
                超时 (ms)
              </label>
              <TextInput
                id="up-edit-timeout"
                size="sm"
                mono
                value={editTimeoutMs}
                onChange={setEditTimeoutMs}
                placeholder="30000"
              />
            </div>
          </div>

          <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 10 }}>
            <div className="nx-field">
              <label className="nx-field-label" htmlFor="up-edit-allow">
                工具白名单
              </label>
              <TextInput
                id="up-edit-allow"
                size="sm"
                mono
                value={editAllow}
                onChange={setEditAllow}
                placeholder="search_*, get_*"
              />
            </div>

            <div className="nx-field">
              <label className="nx-field-label" htmlFor="up-edit-deny">
                工具黑名单
              </label>
              <TextInput
                id="up-edit-deny"
                size="sm"
                mono
                value={editDeny}
                onChange={setEditDeny}
                placeholder="delete_*, force_*"
              />
            </div>
          </div>

          <div className="nx-field">
            <label className="nx-field-label" htmlFor="up-edit-desc">
              描述提示
            </label>
            <TextInput
              id="up-edit-desc"
              size="sm"
              value={editDescriptionHint}
              onChange={setEditDescriptionHint}
              placeholder="可选"
            />
          </div>

          <div className="nx-field">
            <div className="nx-row-between">
              <label className="nx-field-label">请求头</label>
              <Button
                size="xs"
                variant="ghost"
                onClick={() => setEditNewHeaders((prev) => [...prev, { key: "", value: "" }])}
              >
                <IconPlus size={12} />
                添加
              </Button>
            </div>
            {(editExistingHeaders.length > 0 || editNewHeaders.length > 0) && (
              <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                {editExistingHeaders.map((h, idx) => (
                  <div
                    key={h.key}
                    style={{ display: "flex", alignItems: "center", gap: 8, opacity: h.deleted ? 0.55 : 1 }}
                  >
                    <CodeTag>{h.key}</CodeTag>
                    <div style={{ flex: 1 }}>
                      <TextInput
                        size="sm"
                        mono
                        disabled={h.deleted}
                        value={h.value}
                        onChange={(val) =>
                          setEditExistingHeaders((prev) =>
                            prev.map((item, i) => (i === idx ? { ...item, value: val } : item))
                          )
                        }
                        placeholder={h.deleted ? "将删除" : "留空不变"}
                      />
                    </div>
                    <Button
                      size="xs"
                      variant="ghost"
                      className={h.deleted ? "" : "nx-btn--hover-danger"}
                      onClick={() =>
                        setEditExistingHeaders((prev) =>
                          prev.map((item, i) => (i === idx ? { ...item, deleted: !item.deleted } : item))
                        )
                      }
                    >
                      {h.deleted ? "撤销" : "删除"}
                    </Button>
                  </div>
                ))}
                {editNewHeaders.map((h, idx) => (
                  <div key={idx} style={{ display: "flex", alignItems: "center", gap: 8 }}>
                    <div style={{ width: 140 }}>
                      <TextInput
                        size="sm"
                        mono
                        value={h.key}
                        onChange={(val) =>
                          setEditNewHeaders((prev) =>
                            prev.map((item, i) => (i === idx ? { ...item, key: val } : item))
                          )
                        }
                        placeholder="Key"
                      />
                    </div>
                    <div style={{ flex: 1 }}>
                      <TextInput
                        size="sm"
                        mono
                        value={h.value}
                        onChange={(val) =>
                          setEditNewHeaders((prev) =>
                            prev.map((item, i) => (i === idx ? { ...item, value: val } : item))
                          )
                        }
                        placeholder="Value"
                      />
                    </div>
                    <Button
                      size="xs"
                      variant="ghost"
                      className="nx-btn--hover-danger"
                      onClick={() =>
                        setEditNewHeaders((prev) => prev.filter((_, i) => i !== idx))
                      }
                    >
                      移除
                    </Button>
                  </div>
                ))}
              </div>
            )}
          </div>

          <button type="submit" hidden aria-hidden="true" />
        </form>
      </Modal>
    </>
  );
}
