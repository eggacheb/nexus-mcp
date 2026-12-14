import React, { useCallback, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { apiDelete, apiGet, apiPost, formatRelativeTime } from "../lib/api";
import type {
  KnockItem,
  NodeGrantItem,
  NodeItem,
  NodesSnapshot,
  PairCodePayload,
  StatusPayload,
} from "../lib/api";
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
  CopyButton,
  Modal,
  PageHead,
  Segmented,
  SettingRow,
  StatusIndicator,
  Switch,
  TableCard,
  TextInput,
  useToast,
} from "../components/ui";
import { RemoteDirBrowserModal } from "../components/RemoteDirBrowserModal";

type PairTab = "code" | "lan";
type InstallOs = "windows" | "macos" | "linux";
type InstallArch = "x86_64" | "aarch64";

function formatPath(p: string): string {
  const s = p.replace(/\\/g, "/");
  if (/^[A-Za-z]:$/.test(s)) {
    return `${s}/`;
  }
  return s;
}

function detectClientOs(): InstallOs {
  if (typeof navigator === "undefined") return "windows";
  const ua = navigator.userAgent;
  if (/Mac/i.test(ua)) return "macos";
  if (/Linux/i.test(ua) && !/Android/i.test(ua)) return "linux";
  return "windows";
}

function detectClientArch(): InstallArch {
  if (typeof navigator === "undefined") return "x86_64";
  const ua = navigator.userAgent;
  if (/ARM64|aarch64|Apple/i.test(ua) && /Mac|ARM64|aarch64/i.test(ua)) {
    return /Mac/i.test(ua) && !/Intel/i.test(ua)
      ? "aarch64"
      : /ARM64|aarch64/i.test(ua)
        ? "aarch64"
        : "x86_64";
  }
  return "x86_64";
}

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
  const [snapshot, setSnapshot] = useState<NodesSnapshot>({
    nodes: [],
    knocks: [],
    hubUrl: "",
    lanUrls: [],
  });
  const [loading, setLoading] = useState(false);

  // 添加设备节点弹窗
  const [addOpen, setAddOpen] = useState(false);
  const [pairTab, setPairTab] = useState<PairTab>("code");
  const [installOs, setInstallOs] = useState<InstallOs>(detectClientOs);
  const [installArch, setInstallArch] = useState<InstallArch>(detectClientArch);
  const [pairLabel, setPairLabel] = useState("");
  const [pairData, setPairData] = useState<PairCodePayload | null>(null);
  const [pairLoading, setPairLoading] = useState(false);
  const lastIssuedLabelRef = useRef<string>("");

  // 编辑节点与目录白名单弹窗
  const [editNode, setEditNode] = useState<{
    node: NodeItem;
    label: string;
    restricted: boolean;
    grants: NodeGrantItem[];
    newPath: string;
    newReadonly: boolean;
    saving: boolean;
  } | null>(null);

  const [browseForEdit, setBrowseForEdit] = useState(false);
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
    const timer = setInterval(() => {
      void loadNodes(true);
    }, 4000);
    return () => clearInterval(timer);
  }, [active, loadNodes]);

  const hasKnocks = snapshot.knocks.length > 0;
  useEffect(() => {
    if (active) {
      onFusedChange?.(!hasKnocks);
    }
  }, [active, hasKnocks, onFusedChange]);

  const issuePairCode = useCallback(
    async (customLabel?: string) => {
      const normalized = customLabel?.trim() || "";
      lastIssuedLabelRef.current = normalized;
      setPairLoading(true);
      try {
        const res = await apiPost<PairCodePayload>("/api/nodes/pair-code", {
          label: normalized || undefined,
        });
        setPairData(res);
      } catch (err) {
        toast((err as Error).message, "error");
      } finally {
        setPairLoading(false);
      }
    },
    [toast]
  );

  useEffect(() => {
    if (!addOpen || pairTab !== "code") return;
    const normalized = pairLabel.trim();
    if (normalized === lastIssuedLabelRef.current) return;
    const timer = setTimeout(() => {
      void issuePairCode(normalized);
    }, 350);
    return () => clearTimeout(timer);
  }, [addOpen, pairTab, pairLabel, issuePairCode]);

  const openAddModal = () => {
    setAddOpen(true);
    setPairTab("code");
    setPairLabel("");
    lastIssuedLabelRef.current = "";
    void issuePairCode("");
  };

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

  const openEditModal = (node: NodeItem) => {
    setEditNode({
      node,
      label: node.label,
      restricted: Boolean(node.restricted),
      grants: (node.grants ?? []).map((g) => ({
        ...g,
        path: formatPath(g.path),
      })),
      newPath: "",
      newReadonly: false,
      saving: false,
    });
  };

  const handleAddGrant = () => {
    if (!editNode) return;
    const cleaned = formatPath(editNode.newPath.trim());
    if (!cleaned) {
      toast("请填写或浏览要授权的节点目录路径", "error");
      return;
    }
    if (editNode.grants.some((g) => g.path.toLowerCase() === cleaned.toLowerCase())) {
      toast("该目录已在授权列表中", "info");
      return;
    }
    setEditNode({
      ...editNode,
      grants: [...editNode.grants, { path: cleaned, readonly: editNode.newReadonly }],
      newPath: "",
    });
  };

  const handleSaveNode = async () => {
    if (!editNode || editNode.saving) return;
    setEditNode({ ...editNode, saving: true });
    try {
      await apiPost(`/api/nodes/${encodeURIComponent(editNode.node.id)}/update`, {
        label: editNode.label.trim() || editNode.node.id,
        restricted: editNode.restricted,
        grants: editNode.grants,
      });
      toast("节点设置已更新", "success");
      setEditNode(null);
      await loadNodes(true);
    } catch (err) {
      toast((err as Error).message, "error");
      setEditNode((prev) => (prev ? { ...prev, saving: false } : null));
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
  const totalOnline = onlineCount + (execOk ? 1 : 0);
  const totalDevices = snapshot.nodes.length + 1;
  const mcpPort = status?.service.port ?? 8787;
  const browserHost = typeof window !== "undefined" ? window.location.hostname : "127.0.0.1";
  const browserIsLan =
    Boolean(browserHost) &&
    browserHost !== "localhost" &&
    browserHost !== "127.0.0.1" &&
    browserHost !== "::1" &&
    browserHost !== "[::1]";
  const hubIsNonLoopback =
    Boolean(snapshot.hubUrl) &&
    !/(^https?:\/\/)(localhost|127\.0\.0\.1|\[::1\])(?::|\/|$)/i.test(snapshot.hubUrl);
  const detectedLanUrl =
    snapshot.lanUrls[0] ||
    (browserIsLan ? `http://${browserHost}:${mcpPort}` : "") ||
    (hubIsNonLoopback ? snapshot.hubUrl : "");
  const lanCmdBaseUrl = detectedLanUrl || `http://<本机局域网IP>:${mcpPort}`;
  const lanDownloadBaseUrl = detectedLanUrl || `http://127.0.0.1:${mcpPort}`;
  const maskedPairCode = pairData?.code
    ? pairData.code.length > 18
      ? `${pairData.code.slice(0, 10)}…${pairData.code.slice(-6)}`
      : pairData.code
    : "正在签发…";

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
      <Button variant="primary" onClick={openAddModal}>
        <IconPlus size={16} />
        添加设备
      </Button>
    </>
  );

  const useExternalHead = headMetaSlot !== undefined || headActionsSlot !== undefined;

  return (
    <div
      className={useExternalHead ? "st-stage-body st-stage-in" : "st-page-container"}
      style={active ? undefined : { display: "none" }}
    >
      {active && headMetaSlot && createPortal(headMetaContent, headMetaSlot)}
      {active && headActionsSlot && createPortal(headActionsContent, headActionsSlot)}

      {!useExternalHead && (
        <PageHead
          fused={!hasKnocks}
          meta={
            <>
              {tabSwitcher}
              {headMetaContent}
            </>
          }
          actions={headActionsContent}
        />
      )}

      {/* 局域网免码敲门提醒条（置于顶栏下方，永不顶飞 64px 顶栏对齐线） */}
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
                disabled={busy}
                onClick={() => void handleApproveKnock(k)}
              >
                <IconCheck size={14} />
                允许接入
              </Button>
            </div>
          </div>
        );
      })}

      {/* study 3.0 标准零边距数据表 (.st-table-card) */}
      <TableCard fusedTop={!hasKnocks}>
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
                    label={
                      execOk
                        ? `在线 · ${status?.executor?.ms ?? 0}ms`
                        : "执行器异常"
                    }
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
                        {node.label && node.label !== node.id && (
                          <CodeTag>{node.id}</CodeTag>
                        )}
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
                          onClick={() => openEditModal(node)}
                        >
                          <IconEdit size={13} />
                          设置
                        </Button>
                        <Button
                          size="xs"
                          variant="ghost"
                          className="vgo-btn--hover-danger"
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
            <button type="button" className="st-cell-link" onClick={openAddModal}>
              添加第一台远端设备
            </button>
          </div>
        )}
      </TableCard>

      {/* 添加设备节点弹窗（study 3.0 扁平无套娃弹窗结构） */}
      <Modal
        open={addOpen}
        width={560}
        title="添加设备节点"
        onClose={() => setAddOpen(false)}
      >
        <div className="nx-row-between">
          <Segmented
            size="sm"
            value={pairTab}
            onChange={setPairTab}
            options={[
              { value: "code", label: "跨网配对接入" },
              { value: "lan", label: "局域网免码接入" },
            ]}
          />
          <Segmented
            size="sm"
            value={installOs}
            onChange={(os) => {
              setInstallOs(os);
              if (os === "macos") setInstallArch("aarch64");
              else if (os === "windows") setInstallArch("x86_64");
            }}
            options={[
              { value: "windows", label: "Windows" },
              { value: "macos", label: "macOS" },
              { value: "linux", label: "Linux" },
            ]}
          />
        </div>

        {pairTab === "code" ? (
          <>
            <div className="vgo-field">
              <label className="vgo-field-label" htmlFor="pair-label-input">
                预设设备备注名（可选）
              </label>
              <div className="nx-row" style={{ flexWrap: "nowrap" }}>
                <div className="nx-flex-1">
                  <TextInput
                    id="pair-label-input"
                    autoFocus
                    size="sm"
                    value={pairLabel}
                    onChange={setPairLabel}
                    placeholder="例如：书房台式机 / MacBook Pro"
                    onKeyDown={(e) => {
                      if (e.key === "Enter" && !e.nativeEvent.isComposing) {
                        e.preventDefault();
                        void issuePairCode(pairLabel);
                      }
                    }}
                  />
                </div>
                <Button
                  size="sm"
                  disabled={pairLoading}
                  title="重新签发一次性配对码"
                  onClick={() => void issuePairCode(pairLabel)}
                >
                  <IconRefresh size={14} className={pairLoading ? "is-spinning" : ""} />
                  换码
                </Button>
              </div>
            </div>

            <div className="vgo-field">
              <div className="nx-row-between">
                <div className="nx-row" style={{ gap: 6 }}>
                  <span className="vgo-field-label">
                    {installOs === "windows" ? "PowerShell 一行安装命令" : "终端一行安装命令"}
                  </span>
                  <Badge tone="success">推荐</Badge>
                </div>
                <CopyButton
                  size="xs"
                  variant="tonal"
                  label="复制命令"
                  text={
                    installOs === "windows"
                      ? pairData?.installWin || ""
                      : pairData?.installUnix || ""
                  }
                />
              </div>
              <pre className="st-code-block">
                {pairLoading
                  ? "正在生成安装命令…"
                  : installOs === "windows"
                    ? pairData?.installWin || "-"
                    : pairData?.installUnix || "-"}
              </pre>
              <p className="st-dlg-tip">
                自动拉取客户端（SHA-256 校验）、兑换配对凭证并注册开机静默自启。
              </p>
            </div>

            <div className="st-dlg-divider-list">
              <SettingRow
                title="免命令行双击运行"
                desc="自动复制配对码并下载单文件客户端，双击即可自动识码常驻"
              >
                <Segmented
                  size="sm"
                  value={installArch}
                  onChange={setInstallArch}
                  options={[
                    { value: "x86_64", label: "x64" },
                    { value: "aarch64", label: "ARM64" },
                  ]}
                />
                {pairData?.downloadUrl && (
                  <Button
                    size="sm"
                    variant="primary"
                    onClick={() => {
                      if (pairData.code && navigator.clipboard) {
                        void navigator.clipboard.writeText(pairData.code);
                      }
                      const sep = pairData.downloadUrl!.includes("?") ? "&" : "?";
                      window.open(
                        `${pairData.downloadUrl}${sep}os=${installOs}&arch=${installArch}`,
                        "_blank",
                        "noopener"
                      );
                      toast("已复制配对码并开始下载客户端", "success");
                    }}
                  >
                    复制并下载
                  </Button>
                )}
              </SettingRow>

              <SettingRow
                title="已有客户端？"
                desc={`一次性配对码：${maskedPairCode}`}
              >
                <CopyButton size="xs" text={pairData?.code ?? ""} label="仅复制配对码" />
              </SettingRow>
            </div>
          </>
        ) : (
          <>
            <div className="vgo-field">
              <div className="nx-row-between">
                <span className="vgo-field-label">
                  {installOs === "windows" ? "PowerShell 局域网免码安装" : "终端局域网免码安装"}
                </span>
                <CopyButton
                  size="xs"
                  variant="tonal"
                  label="复制命令"
                  text={
                    installOs === "windows"
                      ? `irm "${lanCmdBaseUrl}/node/install.ps1" | iex`
                      : `curl -fsSL "${lanCmdBaseUrl}/node/install.sh" | sh`
                  }
                />
              </div>
              <pre className="st-code-block">
                {installOs === "windows"
                  ? `irm "${lanCmdBaseUrl}/node/install.ps1" | iex`
                  : `curl -fsSL "${lanCmdBaseUrl}/node/install.sh" | sh`}
              </pre>
              <p className="st-dlg-tip">
                在同局域网电脑执行后自动发现主控并敲门，随后在本页顶部点击「允许接入」即可。
              </p>
            </div>

            <div className="st-dlg-divider-list">
              <SettingRow
                title="免命令行双击运行"
                desc="下载单文件客户端放到局域网电脑双击，经 UDP 广播毫秒级自动发现主控"
              >
                <Segmented
                  size="sm"
                  value={installArch}
                  onChange={setInstallArch}
                  options={[
                    { value: "x86_64", label: "x64" },
                    { value: "aarch64", label: "ARM64" },
                  ]}
                />
                <Button
                  size="sm"
                  variant="primary"
                  onClick={() => {
                    window.open(
                      `${lanDownloadBaseUrl}/node/bin?os=${installOs}&arch=${installArch}`,
                      "_blank",
                      "noopener"
                    );
                  }}
                >
                  下载客户端
                </Button>
              </SettingRow>
            </div>
          </>
        )}
      </Modal>

      {/* 编辑节点与目录白名单弹窗 */}
      <Modal
        open={Boolean(editNode)}
        width={540}
        title={`节点设置 · ${editNode?.node.id ?? ""}`}
        onClose={() => setEditNode(null)}
        footer={
          <>
            <Button size="sm" onClick={() => setEditNode(null)}>
              取消
            </Button>
            <Button
              size="sm"
              variant="primary"
              disabled={editNode?.saving}
              onClick={() => void handleSaveNode()}
            >
              {editNode?.saving ? "保存中…" : "保存"}
            </Button>
          </>
        }
      >
        {editNode && (
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void handleSaveNode();
            }}
          >
            <div className="vgo-field">
              <label className="vgo-field-label" htmlFor="edit-node-label-input">
                设备显示名称
              </label>
              <TextInput
                id="edit-node-label-input"
                autoFocus
                selectOnFocus
                size="sm"
                value={editNode.label}
                onChange={(val) => setEditNode({ ...editNode, label: val })}
                placeholder="例如：客厅 Mac Studio"
              />
            </div>

            <SettingRow
              title="启用节点目录白名单限制"
              desc="开启后仅允许主控访问下方授权列表内的目录；关闭时按项目沙箱根隔离"
            >
              <Switch
                checked={editNode.restricted}
                label="启用节点目录白名单限制"
                onChange={(next) => setEditNode({ ...editNode, restricted: next })}
              />
            </SettingRow>

            {editNode.restricted && (
              <div className="nx-stack">
                <div className="vgo-field">
                  <label className="vgo-field-label" htmlFor="edit-node-grant-input">
                    新增授权目录
                  </label>
                  <div className="nx-row" style={{ flexWrap: "nowrap" }}>
                    <div className="nx-flex-1">
                      <TextInput
                        id="edit-node-grant-input"
                        mono
                        size="sm"
                        value={editNode.newPath}
                        onChange={(val) => setEditNode({ ...editNode, newPath: val })}
                        placeholder="D:/Workspace 或 /home/dev/projects"
                        onKeyDown={(e) => {
                          if (e.key === "Enter" && !e.nativeEvent.isComposing) {
                            e.preventDefault();
                            if (editNode.newPath.trim()) {
                              handleAddGrant();
                            } else {
                              void handleSaveNode();
                            }
                          }
                        }}
                      />
                    </div>
                    {editNode.node.online && (
                      <Button size="sm" onClick={() => setBrowseForEdit(true)}>
                        浏览
                      </Button>
                    )}
                    <Button
                      size="sm"
                      variant={editNode.newReadonly ? "tonal" : "standard"}
                      onClick={() =>
                        setEditNode({ ...editNode, newReadonly: !editNode.newReadonly })
                      }
                    >
                      {editNode.newReadonly ? "只读" : "读写"}
                    </Button>
                    <Button size="sm" variant="primary" onClick={handleAddGrant}>
                      添加
                    </Button>
                  </div>
                </div>

                {editNode.grants.length === 0 ? (
                  <p className="st-dlg-tip">
                    尚未添加授权目录（当前将拒绝一切文件与命令访问）
                  </p>
                ) : (
                  <div className="vgo-list">
                    {editNode.grants.map((g, idx) => (
                      <div key={g.path} className="vgo-list-row">
                        <CodeTag>{g.path}</CodeTag>
                        <div className="nx-row">
                          <Button
                            size="xs"
                            variant={g.readonly ? "tonal" : "standard"}
                            onClick={() => {
                              const next = [...editNode.grants];
                              next[idx] = { ...g, readonly: !g.readonly };
                              setEditNode({ ...editNode, grants: next });
                            }}
                          >
                            {g.readonly ? "只读" : "读写"}
                          </Button>
                          <Button
                            size="xs"
                            variant="ghost"
                            className="vgo-btn--hover-danger"
                            onClick={() =>
                              setEditNode({
                                ...editNode,
                                grants: editNode.grants.filter((_, i) => i !== idx),
                              })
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
            <button type="submit" hidden aria-hidden="true" />
          </form>
        )}
      </Modal>

      {editNode && (
        <RemoteDirBrowserModal
          open={browseForEdit}
          nodeId={editNode.node.id}
          nodeLabel={editNode.label || editNode.node.id}
          initialPath={editNode.newPath}
          bypassGrants
          onSelect={(picked) =>
            setEditNode((prev) => (prev ? { ...prev, newPath: picked } : null))
          }
          onClose={() => setBrowseForEdit(false)}
        />
      )}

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
