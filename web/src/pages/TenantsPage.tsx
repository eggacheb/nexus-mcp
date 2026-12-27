import { useCallback, useEffect, useState } from "react";
import { createPortal } from "react-dom";
import {
  apiDelete,
  apiGet,
  apiPost,
  formatRelativeTime,
  type PairCodePayload,
  type StatusPayload,
  type TenantCreateResponse,
  type TenantCredentialsBundle,
  type TenantSummaryItem,
  type TenantsListResponse,
} from "../lib/api";
import {
  IconCheck,
  IconKey,
  IconPlus,
  IconRefresh,
  IconShield,
  IconTrash,
} from "../components/Icons";
import {
  Badge,
  Button,
  CodeTag,
  ConfirmDialog,
  CopyButton,
  Modal,
  NumberStepper,
  PageHead,
  Select,
  StatusIndicator,
  Switch,
  TableCard,
  TextInput,
  useToast,
} from "../components/ui";

interface BundleModalState {
  open: boolean;
  title: string;
  tenantSlug: string;
  tenantLabel: string;
  credentials?: TenantCredentialsBundle | null;
  pairCode?: PairCodePayload | null;
}

function buildOnboardingSummaryText(state: BundleModalState): string {
  const lines: string[] = [];
  lines.push(`【Nexus MCP 专属空间 · ${state.tenantLabel || state.tenantSlug}】`);
  if (state.credentials) {
    lines.push("");
    lines.push("1) Gemini 自定义 MCP 服务器配置：");
    lines.push(`   MCP 地址：${state.credentials.mcpUrl}`);
    if (state.credentials.mcpToken) {
      lines.push(`   MCP 令牌（浏览器授权页填写）：${state.credentials.mcpToken}`);
    }
    lines.push("");
    lines.push("2) Nexus MCP 桌面客户端（远程纯客户端模式，用于审批高危命令与管理自己设备）：");
    lines.push(`   远程主控地址：${state.credentials.remoteUrl}`);
    if (state.credentials.remoteAdminToken) {
      lines.push(`   远程管理令牌：${state.credentials.remoteAdminToken}`);
    }
  }
  if (state.pairCode) {
    lines.push("");
    lines.push("3) 在你自己的电脑接入工作节点（配对码 10 分钟内有效）：");
    if (state.pairCode.installWin) {
      lines.push(`   Windows PowerShell 一键安装：${state.pairCode.installWin}`);
    }
    if (state.pairCode.installUnix) {
      lines.push(`   macOS / Linux 一键安装：${state.pairCode.installUnix}`);
    }
    lines.push(`   或手动配对码：${state.pairCode.code}`);
  }
  return lines.join("\n");
}

export function TenantsPage({
  active = true,
  status,
  onRefresh,
  headMetaSlot,
  headActionsSlot,
}: {
  active?: boolean;
  status: StatusPayload | null;
  onRefresh: () => void;
  headMetaSlot?: HTMLElement | null;
  headActionsSlot?: HTMLElement | null;
}) {
  const toast = useToast();
  const [snapshot, setSnapshot] = useState<TenantsListResponse>({
    hubBaseUrl: "",
    localExecutorDisabled: Boolean(status?.localExecutorDisabled),
    tenants: [],
  });
  const [loading, setLoading] = useState(false);
  const [busySlug, setBusySlug] = useState<string | null>(null);

  // 新建租户弹窗状态
  const [createOpen, setCreateOpen] = useState(false);
  const [createSlug, setCreateSlug] = useState("");
  const [createLabel, setCreateLabel] = useState("");
  const [createNote, setCreateNote] = useState("");
  const [createIngress, setCreateIngress] = useState<"google" | "any">("google");
  const [createPairingMinutes, setCreatePairingMinutes] = useState(15);
  const [createIssuePairCode, setCreateIssuePairCode] = useState(true);
  const [creating, setCreating] = useState(false);

  // 一次性凭据 / 配对码展示弹窗
  const [bundleModal, setBundleModal] = useState<BundleModalState>({
    open: false,
    title: "",
    tenantSlug: "",
    tenantLabel: "",
    credentials: null,
    pairCode: null,
  });

  // 轮换密钥确认弹窗
  const [rotateTarget, setRotateTarget] = useState<TenantSummaryItem | null>(null);
  const [rotateMcp, setRotateMcp] = useState(true);
  const [rotateRemote, setRotateRemote] = useState(true);
  const [rotateRevokeOAuth, setRotateRevokeOAuth] = useState(false);
  const [rotating, setRotating] = useState(false);

  // 删除确认弹窗
  const [deleteTarget, setDeleteTarget] = useState<TenantSummaryItem | null>(null);

  const loadTenants = useCallback(async (silent = false) => {
    if (!silent) setLoading(true);
    try {
      const data = await apiGet<TenantsListResponse>("/api/tenants");
      setSnapshot({
        hubBaseUrl: data.hubBaseUrl ?? "",
        localExecutorDisabled: Boolean(data.localExecutorDisabled),
        tenants: data.tenants ?? [],
      });
    } catch (err) {
      if (!silent) {
        toast((err as Error).message || "加载多租户列表失败", "error");
      }
    } finally {
      if (!silent) setLoading(false);
    }
  }, [toast]);

  useEffect(() => {
    void loadTenants(false);
  }, [loadTenants]);

  useEffect(() => {
    if (!active) return;
    const timer = window.setInterval(() => {
      void loadTenants(true);
    }, 5000);
    return () => window.clearInterval(timer);
  }, [active, loadTenants]);

  const handleOpenCreate = () => {
    setCreateSlug("");
    setCreateLabel("");
    setCreateNote("");
    setCreateIngress(status?.security?.ingressMode === "any" ? "any" : "google");
    setCreatePairingMinutes(15);
    setCreateIssuePairCode(true);
    setCreateOpen(true);
  };

  const handleCreate = async () => {
    const cleanSlug = createSlug.trim().toLowerCase();
    if (!cleanSlug) {
      toast("请填写租户路径标识（例如 alice）", "error");
      return;
    }
    setCreating(true);
    try {
      const res = await apiPost<TenantCreateResponse>("/api/tenants", {
        slug: cleanSlug,
        label: createLabel.trim() || undefined,
        note: createNote.trim() || undefined,
        ingressMode: createIngress,
        openPairingMinutes: createPairingMinutes,
        issuePairCode: createIssuePairCode,
      });
      setCreateOpen(false);
      toast(`已创建同伴空间「${res.tenant.label}」`, "success");
      setBundleModal({
        open: true,
        title: `同伴接入凭据 · ${res.tenant.label}`,
        tenantSlug: res.tenant.slug,
        tenantLabel: res.tenant.label,
        credentials: res.credentials,
        pairCode: res.pairCode ?? null,
      });
      await loadTenants(true);
      onRefresh();
    } catch (err) {
      toast((err as Error).message || "创建同伴空间失败", "error");
    } finally {
      setCreating(false);
    }
  };

  const handleToggleEnabled = async (t: TenantSummaryItem, nextEnabled: boolean) => {
    setBusySlug(t.slug);
    try {
      await apiPost(`/api/tenants/${encodeURIComponent(t.slug)}`, { enabled: nextEnabled });
      toast(
        nextEnabled
          ? `已启用空间「${t.label}」`
          : `已停用空间「${t.label}」（其节点已断开，入口返回隐身 404）`,
        "success"
      );
      await loadTenants(true);
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setBusySlug(null);
    }
  };

  const handleTogglePairing = async (t: TenantSummaryItem) => {
    setBusySlug(t.slug);
    const open = t.pairingLocked;
    try {
      await apiPost(`/api/tenants/${encodeURIComponent(t.slug)}/pairing`, {
        action: open ? "open" : "lock",
        minutes: 15,
      });
      toast(
        open
          ? `已为「${t.label}」开放 15 分钟 OAuth 配对窗口`
          : `已锁定「${t.label}」的 OAuth 配对窗口`,
        "success"
      );
      await loadTenants(true);
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setBusySlug(null);
    }
  };

  const handleIssuePairCode = async (t: TenantSummaryItem) => {
    setBusySlug(t.slug);
    try {
      const pv = await apiPost<PairCodePayload>(
        `/api/tenants/${encodeURIComponent(t.slug)}/pair-code`,
        { label: t.label }
      );
      setBundleModal({
        open: true,
        title: `节点一次性配对码 · ${t.label}`,
        tenantSlug: t.slug,
        tenantLabel: t.label,
        credentials: null,
        pairCode: pv,
      });
      toast(`已为「${t.label}」生成 10 分钟节点配对码`, "success");
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setBusySlug(null);
    }
  };

  const handleConfirmRotate = async () => {
    if (!rotateTarget) return;
    if (!rotateMcp && !rotateRemote) {
      toast("请至少勾选一项要轮换的令牌", "error");
      return;
    }
    setRotating(true);
    try {
      const res = await apiPost<TenantCreateResponse>(
        `/api/tenants/${encodeURIComponent(rotateTarget.slug)}/rotate-tokens`,
        {
          rotateMcp,
          rotateRemote,
          revokeOAuth: rotateRevokeOAuth,
        }
      );
      const label = rotateTarget.label;
      const slug = rotateTarget.slug;
      setRotateTarget(null);
      setBundleModal({
        open: true,
        title: `新密钥已生效 · ${label}`,
        tenantSlug: slug,
        tenantLabel: label,
        credentials: res.credentials,
        pairCode: null,
      });
      toast(`已轮换「${label}」的访问凭据`, "success");
      await loadTenants(true);
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setRotating(false);
    }
  };

  const handleConfirmDelete = async () => {
    if (!deleteTarget) return;
    const target = deleteTarget;
    setDeleteTarget(null);
    setBusySlug(target.slug);
    try {
      await apiDelete(`/api/tenants/${encodeURIComponent(target.slug)}`);
      toast(`已删除空间「${target.label}」及其隔离数据`, "success");
      await loadTenants(true);
      onRefresh();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setBusySlug(null);
    }
  };

  const enabledCount = snapshot.tenants.filter((t) => t.enabled).length;
  const totalOnlineNodes = snapshot.tenants.reduce((sum, t) => sum + (t.onlineNodeCount || 0), 0);
  const localDisabled = Boolean(snapshot.localExecutorDisabled || status?.localExecutorDisabled);
  const previewBase = (snapshot.hubBaseUrl || status?.publicUrl || "https://your-domain.example").replace(/\/+$/, "");
  const previewSlug = createSlug.trim().toLowerCase() || "alice";

  const headMetaContent = (
    <span className="nx-muted">
      共 <strong>{snapshot.tenants.length}</strong> 个空间（<strong>{enabledCount}</strong> 个启用 ·{" "}
      <strong>{totalOnlineNodes}</strong> 台同伴节点在线）
    </span>
  );

  const headActionsContent = (
    <>
      <Button
        disabled={loading}
        onClick={() => {
          onRefresh();
          void loadTenants(false);
        }}
      >
        <IconRefresh size={15} className={loading ? "is-spinning" : ""} />
        刷新
      </Button>
      <Button variant="primary" onClick={handleOpenCreate}>
        <IconPlus size={16} />
        新建同伴空间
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
          meta={headMetaContent}
          actions={headActionsContent}
        />
      )}

      <div className="st-banner">
        <div className="nx-row" style={{ gap: 10 }}>
          <IconShield size={17} />
          <span className="nx-strong">
            {localDisabled ? "宿主机零访问隔离已开启" : "所有同伴空间强制禁用本机执行器"}
          </span>
          <Badge tone={localDisabled ? "brand" : "neutral"}>单域名路径路由 /t/&lt;slug&gt;/*</Badge>
          <span className="nx-muted">
            {localDisabled
              ? "当前主控为纯云端中继，严禁读写宿主机文件或执行宿主命令；每位同伴仅能操作自己电脑接入的远端工作节点。"
              : "每个租户空间拥有完全独立的令牌、OAuth、节点、工作目标与会话历史，且无法访问主控宿主机。Docker 部署建议同时设置 NEXUS_DISABLE_LOCAL_EXECUTOR=1。"}
          </span>
        </div>
      </div>

      <TableCard>
        <div className="st-table-wrap">
          <table className="st-table">
            <thead>
              <tr>
                <th>同伴空间</th>
                <th>启停状态</th>
                <th>在线节点 / 会话</th>
                <th>OAuth 配对</th>
                <th>单域名 MCP 入口</th>
                <th className="is-right">操作</th>
              </tr>
            </thead>
            <tbody>
              {snapshot.tenants.map((t) => {
                const isBusy = busySlug === t.slug;
                return (
                  <tr key={t.slug} className={t.enabled ? "" : "is-muted"}>
                    <td>
                      <div className="nx-col" style={{ gap: 4 }}>
                        <div className="nx-row" style={{ gap: 8 }}>
                          <span className="nx-strong">{t.label}</span>
                          <CodeTag>{`/t/${t.slug}`}</CodeTag>
                          <Badge tone={t.ingressMode === "google" ? "brand" : "neutral"}>
                            {t.ingressMode === "google" ? "仅 Google" : "开放门禁"}
                          </Badge>
                        </div>
                        {t.note && <span className="nx-muted" style={{ fontSize: 12 }}>{t.note}</span>}
                      </div>
                    </td>
                    <td>
                      <div className="nx-row" style={{ gap: 8 }}>
                        <Switch
                          checked={t.enabled}
                          busy={isBusy}
                          label={`切换空间 ${t.label} 启停状态`}
                          onChange={(next) => void handleToggleEnabled(t, next)}
                        />
                        <StatusIndicator
                          tone={t.enabled ? "success" : "neutral"}
                          label={t.enabled ? "运行中" : "已停用"}
                        />
                      </div>
                    </td>
                    <td>
                      <div className="nx-col" style={{ gap: 2 }}>
                        <span>
                          <strong>{t.onlineNodeCount}</strong> / {t.nodeCount} 台节点 ·{" "}
                          <strong>{t.targetCount}</strong> 个项目
                        </span>
                        <span className="nx-muted" style={{ fontSize: 12 }}>
                          {t.activeSessions} 活跃会话 · 创建于 {formatRelativeTime(t.createdAt)}
                        </span>
                      </div>
                    </td>
                    <td>
                      <div className="nx-row" style={{ gap: 8 }}>
                        <Badge tone={t.pairingLocked ? "neutral" : "warning"}>
                          {t.pairingLocked ? "已锁定" : "配对开放"}
                        </Badge>
                        <span className="nx-muted" style={{ fontSize: 12 }}>
                          {t.authorizedClients} 已授权
                        </span>
                        <Button
                          size="xs"
                          variant="ghost"
                          disabled={!t.enabled || isBusy}
                          onClick={() => void handleTogglePairing(t)}
                        >
                          {t.pairingLocked ? "开放 15m" : "锁定"}
                        </Button>
                      </div>
                    </td>
                    <td>
                      <div className="nx-row" style={{ gap: 6, flexWrap: "nowrap" }}>
                        <CodeTag>{t.mcpUrl}</CodeTag>
                        <CopyButton text={t.mcpUrl} size="xs" variant="ghost" label="复制" />
                      </div>
                    </td>
                    <td className="is-right">
                      <div className="st-table-actions">
                        <Button
                          size="xs"
                          variant="tonal"
                          disabled={!t.enabled || isBusy}
                          onClick={() => void handleIssuePairCode(t)}
                        >
                          节点配对码
                        </Button>
                        <Button
                          size="xs"
                          variant="ghost"
                          disabled={isBusy}
                          title="轮换该空间的 MCP 与远程管理令牌"
                          onClick={() => {
                            setRotateMcp(true);
                            setRotateRemote(true);
                            setRotateRevokeOAuth(false);
                            setRotateTarget(t);
                          }}
                        >
                          <IconKey size={13} />
                          轮换密钥
                        </Button>
                        <Button
                          size="xs"
                          variant="ghost"
                          className="nx-btn--hover-danger"
                          disabled={isBusy}
                          title="删除此租户空间"
                          onClick={() => setDeleteTarget(t)}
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

        {snapshot.tenants.length === 0 && (
          <div className="st-table-foot-hint">
            <span>
              尚未创建同伴空间 · 点击「新建同伴空间」即可一键生成专属单域名入口、独立密钥与 10 分钟节点配对码
            </span>
            <button type="button" className="st-cell-link" onClick={handleOpenCreate}>
              创建第一个同伴空间
            </button>
          </div>
        )}
      </TableCard>

      {/* 1. 新建同伴空间弹窗 */}
      <Modal
        open={createOpen}
        title="新建同伴隔离空间"
        width={520}
        onClose={() => !creating && setCreateOpen(false)}
        footer={
          <>
            <Button disabled={creating} onClick={() => setCreateOpen(false)}>
              取消
            </Button>
            <Button variant="primary" disabled={creating} onClick={() => void handleCreate()}>
              <IconCheck size={16} />
              {creating ? "创建中…" : "一键创建并生成凭据"}
            </Button>
          </>
        }
      >
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (!creating) void handleCreate();
          }}
        >
          <div className="nx-field">
            <label className="nx-field-label" htmlFor="tenant-slug-input">
              路径标识（slug，2-32 位小写字母/数字/连字符）
            </label>
            <TextInput
              id="tenant-slug-input"
              autoFocus
              mono
              value={createSlug}
              onChange={(v) => setCreateSlug(v.replace(/[^a-zA-Z0-9_-]/g, "").toLowerCase())}
              placeholder="例如：alice 或 team-dev"
            />
            <span className="nx-muted" style={{ fontSize: 12, marginTop: 4, display: "block" }}>
              生成的专属 MCP 入口：<CodeTag>{`${previewBase}/t/${previewSlug}/mcp`}</CodeTag>
            </span>
          </div>

          <div className="nx-field">
            <label className="nx-field-label" htmlFor="tenant-label-input">
              显示名称（可选）
            </label>
            <TextInput
              id="tenant-label-input"
              value={createLabel}
              onChange={setCreateLabel}
              placeholder="例如：小明的开发机"
            />
          </div>

          <div className="nx-field">
            <label className="nx-field-label" htmlFor="tenant-note-input">
              备注（可选）
            </label>
            <TextInput
              id="tenant-note-input"
              value={createNote}
              onChange={setCreateNote}
              placeholder="例如：用于前端联调"
            />
          </div>

          <div className="nx-field">
            <label className="nx-field-label">公网入口门禁策略</label>
            <Select
              value={createIngress}
              onChange={(v) => setCreateIngress(v as "google" | "any")}
              options={[
                {
                  value: "google",
                  label: "仅放行 Google 云端（推荐 Gemini 网页版）",
                  hint: "IP + UA 校验，非授权扫描回隐身 404",
                },
                {
                  value: "any",
                  label: "开放任意 MCP 客户端（需持有效令牌）",
                  hint: "兼容 Claude / ChatGPT / 自定义客户端",
                },
              ]}
            />
          </div>

          <div className="nx-row" style={{ justifyContent: "space-between", marginTop: 12 }}>
            <div>
              <div className="nx-strong" style={{ fontSize: 13 }}>
                自动开放 OAuth 配对窗口（分钟）
              </div>
              <div className="nx-muted" style={{ fontSize: 12 }}>
                设为 0 表示创建后保持锁定，稍后再手动开放
              </div>
            </div>
            <NumberStepper
              value={createPairingMinutes}
              onChange={setCreatePairingMinutes}
              min={0}
              max={120}
              step={5}
              unit="分钟"
            />
          </div>

          <div className="nx-row" style={{ justifyContent: "space-between", marginTop: 12 }}>
            <div>
              <div className="nx-strong" style={{ fontSize: 13 }}>
                同时签发 10 分钟节点配对码
              </div>
              <div className="nx-muted" style={{ fontSize: 12 }}>
                同伴可直接复制一行命令把自己的电脑接入该空间
              </div>
            </div>
            <Switch
              checked={createIssuePairCode}
              onChange={setCreateIssuePairCode}
              label="同时签发 10 分钟节点配对码"
            />
          </div>
          <button type="submit" hidden aria-hidden="true" />
        </form>
      </Modal>

      {/* 2. 一次性凭据 / 节点配对码展示弹窗 */}
      <Modal
        open={bundleModal.open}
        title={bundleModal.title}
        width={620}
        onClose={() =>
          setBundleModal((prev) => ({
            ...prev,
            open: false,
            credentials: null,
            pairCode: null,
          }))
        }
        footer={
          <>
            <CopyButton
              text={buildOnboardingSummaryText(bundleModal)}
              label="复制完整接入说明"
              copiedLabel="已复制全文"
              variant="tonal"
            />
            <Button
              variant="primary"
              onClick={() =>
                setBundleModal((prev) => ({
                  ...prev,
                  open: false,
                  credentials: null,
                  pairCode: null,
                }))
              }
            >
              我已发给同伴，关闭
            </Button>
          </>
        }
      >
        <div className="nx-col" style={{ gap: 14 }}>
          {bundleModal.credentials && (
            <div className="st-banner" style={{ margin: 0 }}>
              <span className="nx-muted" style={{ fontSize: 12 }}>
                以下独立密钥仅在本次创建或轮换时明文展示一次，关闭后后台不再明文回显；如同伴遗失，可随时点击「轮换密钥」重新签发。
              </span>
            </div>
          )}

          {bundleModal.credentials && (
            <div className="nx-col" style={{ gap: 8 }}>
              <div className="nx-strong" style={{ fontSize: 13 }}>
                1. Gemini 自定义 MCP 连接器配置
              </div>
              <div className="nx-row" style={{ justifyContent: "space-between", gap: 8 }}>
                <span className="nx-muted" style={{ fontSize: 12 }}>MCP 地址</span>
                <div className="nx-row" style={{ gap: 6 }}>
                  <CodeTag>{bundleModal.credentials.mcpUrl}</CodeTag>
                  <CopyButton text={bundleModal.credentials.mcpUrl} size="xs" variant="ghost" />
                </div>
              </div>
              {bundleModal.credentials.mcpToken && (
                <div className="nx-row" style={{ justifyContent: "space-between", gap: 8 }}>
                  <span className="nx-muted" style={{ fontSize: 12 }}>MCP 令牌</span>
                  <div className="nx-row" style={{ gap: 6 }}>
                    <CodeTag>{bundleModal.credentials.mcpToken}</CodeTag>
                    <CopyButton text={bundleModal.credentials.mcpToken} size="xs" variant="ghost" />
                  </div>
                </div>
              )}

              <div className="nx-strong" style={{ fontSize: 13, marginTop: 8 }}>
                2. 同伴桌面客户端远程连接（审批弹窗 & 管理自己的项目）
              </div>
              <div className="nx-row" style={{ justifyContent: "space-between", gap: 8 }}>
                <span className="nx-muted" style={{ fontSize: 12 }}>远程地址</span>
                <div className="nx-row" style={{ gap: 6 }}>
                  <CodeTag>{bundleModal.credentials.remoteUrl}</CodeTag>
                  <CopyButton text={bundleModal.credentials.remoteUrl} size="xs" variant="ghost" />
                </div>
              </div>
              {bundleModal.credentials.remoteAdminToken && (
                <div className="nx-row" style={{ justifyContent: "space-between", gap: 8 }}>
                  <span className="nx-muted" style={{ fontSize: 12 }}>远程管理令牌</span>
                  <div className="nx-row" style={{ gap: 6 }}>
                    <CodeTag>{bundleModal.credentials.remoteAdminToken}</CodeTag>
                    <CopyButton
                      text={bundleModal.credentials.remoteAdminToken}
                      size="xs"
                      variant="ghost"
                    />
                  </div>
                </div>
              )}
            </div>
          )}

          {bundleModal.pairCode && (
            <div className="nx-col" style={{ gap: 8 }}>
              <div className="nx-strong" style={{ fontSize: 13 }}>
                {bundleModal.credentials ? "3. " : ""}同伴电脑工作节点一键接入（10 分钟内有效）
              </div>
              {bundleModal.pairCode.installWin && (
                <div className="nx-col" style={{ gap: 4 }}>
                  <div className="nx-row" style={{ justifyContent: "space-between" }}>
                    <span className="nx-muted" style={{ fontSize: 12 }}>Windows PowerShell</span>
                    <CopyButton
                      text={bundleModal.pairCode.installWin}
                      size="xs"
                      variant="ghost"
                      label="复制命令"
                    />
                  </div>
                  <CodeTag>{bundleModal.pairCode.installWin}</CodeTag>
                </div>
              )}
              {bundleModal.pairCode.installUnix && (
                <div className="nx-col" style={{ gap: 4 }}>
                  <div className="nx-row" style={{ justifyContent: "space-between" }}>
                    <span className="nx-muted" style={{ fontSize: 12 }}>macOS / Linux</span>
                    <CopyButton
                      text={bundleModal.pairCode.installUnix}
                      size="xs"
                      variant="ghost"
                      label="复制命令"
                    />
                  </div>
                  <CodeTag>{bundleModal.pairCode.installUnix}</CodeTag>
                </div>
              )}
              <div className="nx-row" style={{ justifyContent: "space-between", gap: 8 }}>
                <span className="nx-muted" style={{ fontSize: 12 }}>一次性配对码</span>
                <div className="nx-row" style={{ gap: 6 }}>
                  <CodeTag>{bundleModal.pairCode.code}</CodeTag>
                  <CopyButton text={bundleModal.pairCode.code} size="xs" variant="ghost" />
                </div>
              </div>
            </div>
          )}
        </div>
      </Modal>

      {/* 3. 轮换密钥弹窗 */}
      <Modal
        open={Boolean(rotateTarget)}
        title={rotateTarget ? `轮换密钥 · ${rotateTarget.label}` : "轮换密钥"}
        width={460}
        onClose={() => !rotating && setRotateTarget(null)}
        footer={
          <>
            <Button disabled={rotating} onClick={() => setRotateTarget(null)}>
              取消
            </Button>
            <Button
              variant="primary"
              disabled={rotating || (!rotateMcp && !rotateRemote)}
              onClick={() => void handleConfirmRotate()}
            >
              {rotating ? "轮换中…" : "确认轮换并展示新密钥"}
            </Button>
          </>
        }
      >
        <div className="nx-col" style={{ gap: 12 }}>
          <div className="nx-row" style={{ justifyContent: "space-between" }}>
            <div>
              <div className="nx-strong" style={{ fontSize: 13 }}>轮换 MCP 令牌</div>
              <div className="nx-muted" style={{ fontSize: 12 }}>
                旧静态 Bearer 与浏览器授权密码立即失效
              </div>
            </div>
            <Switch checked={rotateMcp} onChange={setRotateMcp} label="轮换 MCP 令牌" />
          </div>
          <div className="nx-row" style={{ justifyContent: "space-between" }}>
            <div>
              <div className="nx-strong" style={{ fontSize: 13 }}>轮换远程管理令牌</div>
              <div className="nx-muted" style={{ fontSize: 12 }}>
                同伴桌面客户端需改填新令牌重新连接
              </div>
            </div>
            <Switch checked={rotateRemote} onChange={setRotateRemote} label="轮换远程管理令牌" />
          </div>
          <div className="nx-row" style={{ justifyContent: "space-between" }}>
            <div>
              <div className="nx-strong" style={{ fontSize: 13 }}>同时吊销已授权的 OAuth 连接器</div>
              <div className="nx-muted" style={{ fontSize: 12 }}>
                勾选后同伴在 Gemini 中需重新 OAuth 授权
              </div>
            </div>
            <Switch
              checked={rotateRevokeOAuth}
              onChange={setRotateRevokeOAuth}
              label="同时吊销已授权的 OAuth 连接器"
            />
          </div>
        </div>
      </Modal>

      {/* 4. 删除租户确认弹窗 */}
      <ConfirmDialog
        open={Boolean(deleteTarget)}
        danger
        title="删除同伴空间"
        message={
          deleteTarget
            ? `确定彻底删除同伴空间「${deleteTarget.label}」（/t/${deleteTarget.slug}）吗？其所有节点将立即断开，独立配置、OAuth 授权与会话历史目录将被永久清除且不可恢复。`
            : ""
        }
        confirmLabel="彻底删除"
        onConfirm={() => void handleConfirmDelete()}
        onCancel={() => setDeleteTarget(null)}
      />
    </div>
  );
}
