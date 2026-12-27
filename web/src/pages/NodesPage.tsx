import React, { useCallback, useEffect, useState } from "react";
import { createPortal } from "react-dom";
import { apiDelete, apiGet, apiPost, formatRelativeTime } from "../lib/api";
import type { KnockItem, NodeItem, NodesSnapshot, StatusPayload } from "../lib/api";
import {
  IconCheck,
  IconEdit,
  IconPlus,
  IconRefresh,
  IconTrash,
  IconX,
} from "../components/Icons";
import {
  Badge,
  Button,
  CodeTag,
  ConfirmDialog,
  PageHead,
  StatusIndicator,
  TableCard,
  useToast,
} from "../components/ui";
import { AddNodeModal } from "../features/nodes/AddNodeModal";
import { EditNodeGrantsModal } from "../features/nodes/EditNodeGrantsModal";

export function NodesPage({
  active = true,
  status,
  onRefresh,
  tabSwitcher,
  headMetaSlot,
  headActionsSlot,
  onFusedChange,
}: {
  active?: boolean;
  status: StatusPayload | null;
  onRefresh: () => void;
  tabSwitcher?: React.ReactNode;
  headMetaSlot?: HTMLElement | null;
  headActionsSlot?: HTMLElement | null;
  onFusedChange?: (fused: boolean) => void;
}) {
  const toast = useToast();
  const isRemoteMode = !status || Boolean(status.remoteAdminMode);
  const [snapshot, setSnapshot] = useState<NodesSnapshot>({
    nodes: [],
    knocks: [],
    hubUrl: "",
    lanUrls: [],
  });
  const [loading, setLoading] = useState(false);
  const [addOpen, setAddOpen] = useState(false);
  const [editingNode, setEditingNode] = useState<NodeItem | null>(null);
  const [deleteNode, setDeleteNode] = useState<NodeItem | null>(null);
  const [knockBusyId, setKnockBusyId] = useState<string | null>(null);

  const loadNodes = useCallback(async (silent = false) => {
    if (!silent) setLoading(true);
    try {
      const data = await apiGet<NodesSnapshot>("/api/nodes");
      setSnapshot({
        nodes: data.nodes ?? [],
        knocks: data.knocks ?? [],
        hubUrl: data.hubUrl ?? "",
        lanUrls: data.lanUrls ?? [],
      });
    } catch {
      // 轮询抖动静默忽略
    } finally {
      if (!silent) setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadNodes(false);
  }, [loadNodes]);

  useEffect(() => {
    if (!active) return;
    const timer = window.setInterval(() => {
      void loadNodes(true);
    }, 4000);
    return () => window.clearInterval(timer);
  }, [active, loadNodes]);

  const localDisabled = Boolean(status?.localExecutorDisabled);
  const hasBanners = snapshot.knocks.length > 0 || localDisabled;
  useEffect(() => {
    if (active) {
      onFusedChange?.(!hasBanners);
    }
  }, [active, hasBanners, onFusedChange]);

  const handleApproveKnock = async (k: KnockItem) => {
    setKnockBusyId(k.id);
    try {
      await apiPost(`/api/nodes/knocks/${encodeURIComponent(k.id)}/approve`, {});
      toast(`已允许「${k.requestedLabel || k.hostname}」接入`, "success");
      await loadNodes(true);
      onRefresh();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setKnockBusyId(null);
    }
  };

  const handleRejectKnock = async (k: KnockItem) => {
    setKnockBusyId(k.id);
    try {
      await apiPost(`/api/nodes/knocks/${encodeURIComponent(k.id)}/reject`, {});
      toast("已忽略该接入请求", "info");
      await loadNodes(true);
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setKnockBusyId(null);
    }
  };

  const handleDeleteNode = async () => {
    if (!deleteNode) return;
    const target = deleteNode;
    setDeleteNode(null);
    try {
      await apiDelete(`/api/nodes/${encodeURIComponent(target.id)}`);
      toast(`已移除节点「${target.label || target.id}」`, "success");
      await loadNodes(true);
      onRefresh();
    } catch (err) {
      toast((err as Error).message, "error");
    }
  };

  const execOk = status?.executor?.ok !== false && status?.executor?.state !== "offline";
  const onlineCount = snapshot.nodes.filter((n) => n.online).length;
  const totalOnline = onlineCount + (localDisabled ? 0 : execOk ? 1 : 0);
  const totalDevices = snapshot.nodes.length + (localDisabled ? 0 : 1);
  const mcpPort = status?.service?.port ?? 8787;

  const headMetaContent = (
    <span className="nx-muted">
      共 <strong>{totalDevices}</strong> 台设备（<strong>{totalOnline}</strong> 台在线）
    </span>
  );

  const headActionsContent = (
    <>
      <Button
        disabled={loading}
        onClick={() => {
          onRefresh();
          void loadNodes(false);
        }}
      >
        <IconRefresh size={15} className={loading ? "is-spinning" : ""} />
        刷新
      </Button>
      <Button variant="primary" onClick={() => setAddOpen(true)}>
        <IconPlus size={16} />
        添加设备
      </Button>
    </>
  );

  const useExternalHead = headMetaSlot !== undefined || headActionsSlot !== undefined;

  return (
    <div
      className={useExternalHead ? "st-stage-body" : "st-page-container"}
      style={!useExternalHead && !active ? { display: "none" } : undefined}
    >
      {active &&
        headMetaSlot &&
        createPortal(<div className="nx-row nx-fade-in">{headMetaContent}</div>, headMetaSlot)}
      {active &&
        headActionsSlot &&
        createPortal(
          <div className="nx-row nx-fade-in">{headActionsContent}</div>,
          headActionsSlot
        )}

      {!useExternalHead && (
        <PageHead
          fused={!hasBanners}
          meta={
            <>
              {tabSwitcher}
              {headMetaContent}
            </>
          }
          actions={headActionsContent}
        />
      )}

      {localDisabled && (
        <div className="st-banner">
          <div className="nx-row" style={{ gap: 10 }}>
            <StatusIndicator
              tone="success"
              label="纯远端中继模式：已禁用宿主机本机执行器"
            />
            {status?.tenantSlug && <CodeTag>{`/t/${status.tenantSlug}`}</CodeTag>}
            <span className="nx-muted">
              禁止读写宿主机文件或执行宿主命令；请点击右上角「添加设备」将你自己的电脑作为工作节点接入。
            </span>
          </div>
        </div>
      )}

      {snapshot.knocks.map((k) => {
        const busy = knockBusyId === k.id;
        return (
          <div key={k.id} className="st-banner">
            <div className="nx-row" style={{ gap: 10 }}>
              <StatusIndicator
                tone="warning"
                label={`局域网设备「${k.requestedLabel || k.hostname}」请求接入`}
              />
              <Badge>
                {k.os} / {k.arch}
              </Badge>
              <span className="nx-muted">
                来源 {k.remoteIp} · {formatRelativeTime(k.createdAt)}
              </span>
            </div>
            <div className="nx-row">
              <Button
                size="xs"
                variant="ghost"
                disabled={busy}
                onClick={() => void handleRejectKnock(k)}
              >
                <IconX size={14} />
                忽略
              </Button>
              <Button
                size="xs"
                variant="primary"
                disabled={busy || isRemoteMode}
                title={isRemoteMode ? "远程管理模式禁止批准局域网敲门接入，请在本机面板操作" : undefined}
                onClick={() => void handleApproveKnock(k)}
              >
                <IconCheck size={14} />
                {isRemoteMode ? "仅限本机批准" : "允许接入"}
              </Button>
            </div>
          </div>
        );
      })}

      <TableCard fusedTop={!hasBanners}>
        <div className="st-table-wrap">
          <table className="st-table">
            <thead>
              <tr>
                <th>设备节点</th>
                <th>运行状态</th>
                <th>系统 / 架构</th>
                <th>来源地址</th>
                <th>目录隔离策略</th>
                <th className="is-right">操作</th>
              </tr>
            </thead>
            <tbody>
              {!localDisabled && (
                <tr>
                  <td>
                    <div className="nx-row" style={{ gap: 8 }}>
                      <span className="nx-strong">本机主控</span>
                      <CodeTag>local</CodeTag>
                    </div>
                  </td>
                  <td>
                    <StatusIndicator
                      tone={execOk ? "success" : "error"}
                      label={execOk ? `在线 · ${status?.executor?.ms ?? 0}ms` : "执行器异常"}
                    />
                  </td>
                  <td>
                    <span className="nx-muted">宿主进程内 · v{status?.version ?? "0.7.0"}</span>
                  </td>
                  <td>
                    <CodeTag>{`127.0.0.1:${mcpPort}`}</CodeTag>
                  </td>
                  <td>
                    <Badge>按项目沙箱隔离</Badge>
                  </td>
                  <td className="is-right">
                    <span className="nx-muted">当前宿主</span>
                  </td>
                </tr>
              )}

              {snapshot.nodes.map((node) => {
                const grantCount = node.grants?.length ?? 0;
                const osLabel = node.os
                  ? `${node.os}${node.arch ? ` / ${node.arch}` : ""}`
                  : "-";
                const stateLabel = node.online
                  ? `在线${typeof node.rttMs === "number" ? ` · ${node.rttMs}ms` : ""}`
                  : `离线${node.lastSeenAt ? ` (${formatRelativeTime(node.lastSeenAt)})` : ""}`;
                const scopeLabel = node.restricted
                  ? grantCount > 0
                    ? `白名单 (${grantCount} 个目录)`
                    : "白名单未授权"
                  : "按项目沙箱隔离";

                return (
                  <tr key={node.id} className={node.online ? "" : "is-muted"}>
                    <td>
                      <div className="nx-row" style={{ gap: 8 }}>
                        <span className="nx-strong">{node.label || node.id}</span>
                        {node.label && node.label !== node.id && <CodeTag>{node.id}</CodeTag>}
                      </div>
                    </td>
                    <td>
                      <StatusIndicator
                        tone={node.online ? "success" : "neutral"}
                        label={stateLabel}
                      />
                    </td>
                    <td>
                      <span className="nx-muted">{osLabel}</span>
                    </td>
                    <td>
                      {node.remoteIp ? (
                        <CodeTag>{node.remoteIp}</CodeTag>
                      ) : (
                        <span className="nx-muted">-</span>
                      )}
                    </td>
                    <td>
                      <Badge
                        tone={
                          node.restricted
                            ? grantCount > 0
                              ? "brand"
                              : "warning"
                            : "neutral"
                        }
                      >
                        {scopeLabel}
                      </Badge>
                    </td>
                    <td className="is-right">
                      <div className="st-table-actions">
                        <Button
                          size="xs"
                          variant="ghost"
                          onClick={() => setEditingNode(node)}
                        >
                          <IconEdit size={13} />
                          设置
                        </Button>
                        <Button
                          size="xs"
                          variant="ghost"
                          className="nx-btn--hover-danger"
                          title="移除此节点"
                          onClick={() => setDeleteNode(node)}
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

        {snapshot.nodes.length === 0 && (
          <div className="st-table-foot-hint">
            <span>尚未接入其他电脑 · 支持同局域网免码自动发现，或跨网一次性配对码接入</span>
            <button type="button" className="st-cell-link" onClick={() => setAddOpen(true)}>
              添加第一台远端设备
            </button>
          </div>
        )}
      </TableCard>

      <AddNodeModal
        open={addOpen}
        mcpPort={mcpPort}
        hubUrl={snapshot.hubUrl}
        lanUrls={snapshot.lanUrls}
        onClose={() => setAddOpen(false)}
      />

      <EditNodeGrantsModal
        node={editingNode}
        remoteMode={isRemoteMode}
        onClose={() => setEditingNode(null)}
        onSaved={() => loadNodes(true)}
      />

      <ConfirmDialog
        open={Boolean(deleteNode)}
        danger
        title="移除设备节点"
        message={
          deleteNode
            ? `确定移除设备节点「${deleteNode.label || deleteNode.id}」吗？移除后该节点的连接凭证将立即失效。`
            : ""
        }
        confirmLabel="移除"
        onConfirm={() => void handleDeleteNode()}
        onCancel={() => setDeleteNode(null)}
      />
    </div>
  );
}
