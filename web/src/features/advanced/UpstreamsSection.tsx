import { useState } from "react";
import { apiPost, type UpstreamItem, type UpstreamsSnapshot } from "../../lib/api";
import { IconPlus, IconRefresh, IconTrash } from "../../components/Icons";
import {
  Badge,
  Button,
  CodeTag,
  Modal,
  StatusIndicator,
  Switch,
  TableCard,
  TextInput,
  useToast,
} from "../../components/ui";

const UPSTREAM_PLACEHOLDER = ["ht", "tps://mcp.example.com/mcp"].join("");

export function UpstreamsSection({
  upstreams,
  setUpstreams,
}: {
  upstreams: UpstreamItem[];
  setUpstreams: (items: UpstreamItem[]) => void;
}) {
  const toast = useToast();
  const [refreshingUpstreams, setRefreshingUpstreams] = useState(false);
  const [togglingUpstreamIds, setTogglingUpstreamIds] = useState<Record<string, boolean>>({});
  const [upModal, setUpModal] = useState(false);
  const [upId, setUpId] = useState("");
  const [upUrl, setUpUrl] = useState("");
  const [upPrefix, setUpPrefix] = useState("");
  const [upNoPrefix, setUpNoPrefix] = useState(false);
  const [creatingUpstream, setCreatingUpstream] = useState(false);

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
    try {
      const res = await apiPost<UpstreamsSnapshot>("/api/upstreams/delete", { id });
      setUpstreams(res.upstreams ?? res.servers ?? []);
      toast(`已删除上游 ${id}`, "success");
    } catch (err) {
      toast((err as Error).message, "error");
    }
  };

  return (
    <>
      <TableCard
        barLeft={
          <>
            <strong>上游 MCP 聚合</strong>
            <span className="nx-muted">
              {upstreams.length > 0
                ? `已配置 ${upstreams.length} 个外部上游`
                : "未配置外部上游，可将其他 MCP 服务聚合至本主控统一暴露"}
            </span>
          </>
        }
        barRight={
          <>
            {upstreams.length > 0 && (
              <Button
                size="xs"
                variant="ghost"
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
                <IconRefresh size={13} className={refreshingUpstreams ? "is-spinning" : ""} />
                刷新
              </Button>
            )}
            <Button
              size="xs"
              variant={upstreams.length > 0 ? "primary" : "standard"}
              onClick={() => setUpModal(true)}
            >
              <IconPlus size={14} />
              添加上游
            </Button>
          </>
        }
      >
        {upstreams.length > 0 && (
          <div className="st-table-wrap">
            <table className="st-table">
              <thead>
                <tr>
                  <th>上游 ID</th>
                  <th>连接状态</th>
                  <th>工具数</th>
                  <th>端点 URL</th>
                  <th className="is-right">操作</th>
                </tr>
              </thead>
              <tbody>
                {upstreams.map((u) => (
                  <tr key={u.id} className={u.enabled ? "" : "is-muted"}>
                    <td>
                      <span className="nx-strong">{u.id}</span>
                    </td>
                    <td>
                      <StatusIndicator
                        tone={u.enabled ? (u.error ? "error" : "success") : "neutral"}
                        label={u.enabled ? (u.error ? u.error : "已连接") : "已停用"}
                      />
                    </td>
                    <td>
                      <Badge>{u.toolCount ?? 0} 个</Badge>
                    </td>
                    <td>
                      <CodeTag title={u.url}>{u.url}</CodeTag>
                    </td>
                    <td className="is-right">
                      <div className="st-table-actions" style={{ gap: 10 }}>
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
                          onClick={() => void handleDeleteUpstream(u.id)}
                        >
                          <IconTrash size={14} />
                        </Button>
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </TableCard>

      <Modal
        open={upModal}
        width={480}
        title="添加上游 MCP 服务器"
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
          onSubmit={(e) => {
            e.preventDefault();
            void handleCreateUpstream();
          }}
        >
          <div className="nx-field">
            <label className="nx-field-label" htmlFor="up-id-input">
              上游 ID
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
              端点 URL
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
            <label className="nx-field-label" htmlFor="up-prefix-input">
              工具名前缀（留空默认使用上游 ID）
            </label>
            <TextInput
              id="up-prefix-input"
              size="sm"
              mono
              disabled={upNoPrefix}
              value={upNoPrefix ? "" : upPrefix}
              onChange={setUpPrefix}
              placeholder={upNoPrefix ? "已启用显式免前缀（不加前缀）" : "留空则默认使用上游 ID"}
            />
            <div style={{ display: "flex", alignItems: "center", gap: 8, marginTop: 8 }}>
              <Switch
                checked={upNoPrefix}
                onChange={setUpNoPrefix}
                label="显式免前缀"
              />
              <span className="nx-muted" style={{ fontSize: 12 }}>
                显式免前缀（直接暴露上游原始工具名，仍自动避让内置工具）
              </span>
            </div>
          </div>
          <button type="submit" hidden aria-hidden="true" />
        </form>
      </Modal>
    </>
  );
}
