import { useCallback, useEffect, useState } from "react";
import { createPortal } from "react-dom";
import {
  apiDelete,
  apiGet,
  apiPost,
  type PairCodePayload,
  type StatusPayload,
  type TenantCreateResponse,
  type TenantCredentialsBundle,
  type TenantSummaryItem,
  type TenantsListResponse,
} from "../lib/api";
import { openExternalUrl } from "../lib/tauriDesktop";
import {
  IconKey,
  IconPlus,
  IconRefresh,
  IconTrash,
} from "../components/Icons";
import {
  Badge,
  Button,
  CodeTag,
  ConfirmDialog,
  CopyButton,
  InfoTip,
  Modal,
  NumberStepper,
  PageHead,
  Segmented,
  SettingRow,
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

const GITHUB_RELEASES_URL =
  "https:" + "//github.com/eggacheb/nexus-mcp/releases/latest";

function buildOnboardingSummaryText(
  state: BundleModalState,
  nodeDistDisabled: boolean
): string {
  const lines: string[] = [];
  lines.push(`【Nexus MCP 专属空间 · ${state.tenantLabel || state.tenantSlug}】`);
  if (state.credentials) {
    lines.push("");
    lines.push(`1) 下载官方客户端（GitHub Releases）：${GITHUB_RELEASES_URL}`);
    lines.push("");
    lines.push("2) 打开桌面客户端 → 远程纯客户端（开启「本机作为工作节点接入」将自动完成配对）：");
    lines.push(`   空间地址：${state.credentials.remoteUrl}`);
    if (state.credentials.remoteAdminToken) {
      lines.push(`   接入令牌：${state.credentials.remoteAdminToken}`);
    }
    lines.push("");
    lines.push("3) Gemini 自定义 MCP（连上桌面端后也可在「接入」页随时查看令牌并一键开放配对）：");
    lines.push(`   MCP 地址：${state.credentials.mcpUrl}`);
    if (state.credentials.mcpToken) {
      lines.push(`   MCP 令牌（浏览器授权页填写）：${state.credentials.mcpToken}`);
    }
  }
  if (state.pairCode) {
    lines.push("");
    lines.push(
      nodeDistDisabled
        ? "无头节点手动接入（配对码 10 分钟内有效，需先从 GitHub Releases 下载客户端）："
        : "工作节点接入（配对码 10 分钟内有效）："
    );
    if (!nodeDistDisabled && state.pairCode.installWin) {
      lines.push(`   Windows PowerShell 一键安装：${state.pairCode.installWin}`);
    }
    if (!nodeDistDisabled && state.pairCode.installUnix) {
      lines.push(`   macOS / Linux 一键安装：${state.pairCode.installUnix}`);
    }
    if (nodeDistDisabled) {
      if (state.pairCode.commandWin) {
        lines.push(`   Windows：${state.pairCode.commandWin}`);
      }
      if (state.pairCode.commandUnix) {
        lines.push(`   macOS / Linux：${state.pairCode.commandUnix}`);
      }
    }
    lines.push(`   一次性配对码：${state.pairCode.code}`);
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
    nodeDistDisabled: Boolean(status?.nodeDistDisabled),
    tenants: [],
  });
  const nodeDistDisabled = Boolean(snapshot.nodeDistDisabled || status?.nodeDistDisabled);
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
        nodeDistDisabled: Boolean(data.nodeDistDisabled),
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
    setCreateIssuePairCode(!nodeDistDisabled);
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
  const previewBase = (snapshot.hubBaseUrl || status?.publicUrl || "https://your-domain.example").replace(/\/+$/, "");
  const previewSlug = createSlug.trim().toLowerCase() || "alice";

  const headMetaContent =
    snapshot.tenants.length > 0 ? (
      <span className="nx-muted">
        <strong>{enabledCount}</strong>/{snapshot.tenants.length} ·{" "}
        <strong>{totalOnlineNodes}</strong> 节点
      </span>
    ) : null;

  const headActionsContent = (
    <>
      <Button
        variant="ghost"
        title="刷新"
        aria-label="刷新"
        disabled={loading}
        onClick={() => {
          onRefresh();
          void loadTenants(false);
        }}
      >
        <IconRefresh size={15} className={loading ? "is-spinning" : ""} />
      </Button>
      <Button variant="primary" onClick={handleOpenCreate}>
        <IconPlus size={16} />
        新建空间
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

      <TableCard>
        <div className="st-table-wrap">
          <table className="st-table">
            <thead>
              <tr>
                <th>空间</th>
                <th>启用</th>
                <th>节点</th>
                <th>配对</th>
                <th>MCP 地址</th>
                <th className="is-right" aria-label="操作" />
              </tr>
            </thead>
            <tbody>
              {snapshot.tenants.map((t) => {
                const isBusy = busySlug === t.slug;
                return (
                  <tr key={t.slug} className={t.enabled ? "" : "is-muted"}>
                    <td>
                      <div className="nx-col" style={{ gap: 2 }}>
                        <div className="nx-row" style={{ gap: 6 }}>
                          <span className="nx-strong">{t.label}</span>
                          {t.ingressMode === "any" && <Badge tone="neutral">开放</Badge>}
                        </div>
                        {t.note && <span className="nx-muted" style={{ fontSize: 12 }}>{t.note}</span>}
                      </div>
                    </td>
                    <td>
                      <Switch
                        checked={t.enabled}
                        busy={isBusy}
                        label={`切换空间 ${t.label} 启停状态`}
                        onChange={(next) => void handleToggleEnabled(t, next)}
                      />
                    </td>
                    <td>
                      <span className="nx-muted" style={{ fontVariantNumeric: "tabular-nums" }}>
                        {t.onlineNodeCount}/{t.nodeCount} · {t.activeSessions} 会话
                      </span>
                    </td>
                    <td>
                      <div className="nx-row" style={{ gap: 6 }}>
                        <Badge tone={t.pairingLocked ? "neutral" : "warning"}>
                          {t.pairingLocked ? `${t.authorizedClients} 已授权` : "配对开放"}
                        </Badge>
                        <Button
                          size="xs"
                          variant="ghost"
                          disabled={!t.enabled || isBusy}
                          onClick={() => void handleTogglePairing(t)}
                        >
                          {t.pairingLocked ? "开放" : "锁定"}
                        </Button>
                      </div>
                    </td>
                    <td>
                      <div className="nx-row" style={{ gap: 6, flexWrap: "nowrap" }}>
                        <CodeTag title={t.mcpUrl}>{t.mcpUrl}</CodeTag>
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
                          配对码
                        </Button>
                        <Button
                          size="xs"
                          variant="ghost"
                          disabled={isBusy}
                          title="轮换密钥"
                          onClick={() => {
                            setRotateMcp(true);
                            setRotateRemote(true);
                            setRotateRevokeOAuth(false);
                            setRotateTarget(t);
                          }}
                        >
                          <IconKey size={13} />
                          轮换
                        </Button>
                        <Button
                          size="xs"
                          variant="ghost"
                          className="nx-btn--hover-danger"
                          disabled={isBusy}
                          title="删除空间"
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
            <span>暂无隔离空间</span>
          </div>
        )}
      </TableCard>

      {/* 1. 新建隔离空间弹窗 */}
      <Modal
        open={createOpen}
        title="新建空间"
        width={460}
        onClose={() => !creating && setCreateOpen(false)}
        footer={
          <>
            <Button size="sm" disabled={creating} onClick={() => setCreateOpen(false)}>
              取消
            </Button>
            <Button size="sm" variant="primary" disabled={creating} onClick={() => void handleCreate()}>
              {creating ? "创建中…" : "创建"}
            </Button>
          </>
        }
      >
        <form
          className="nx-stack"
          onSubmit={(e) => {
            e.preventDefault();
            if (!creating) void handleCreate();
          }}
        >
          <div className="nx-field">
            <div className="nx-row-between">
              <label className="nx-field-label" htmlFor="tenant-slug-input">
                路径标识
              </label>
              <CodeTag title={`${previewBase}/t/${previewSlug}/mcp`}>
                {`/t/${previewSlug}/mcp`}
              </CodeTag>
            </div>
            <TextInput
              id="tenant-slug-input"
              autoFocus
              size="sm"
              mono
              value={createSlug}
              onChange={(v) => setCreateSlug(v.replace(/[^a-zA-Z0-9_-]/g, "").toLowerCase())}
              placeholder="alice"
            />
          </div>

          <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 10 }}>
            <div className="nx-field">
              <label className="nx-field-label" htmlFor="tenant-label-input">
                名称
              </label>
              <TextInput
                id="tenant-label-input"
                size="sm"
                value={createLabel}
                onChange={setCreateLabel}
                placeholder="可选"
              />
            </div>

            <div className="nx-field">
              <label className="nx-field-label" htmlFor="tenant-note-input">
                备注
              </label>
              <TextInput
                id="tenant-note-input"
                size="sm"
                value={createNote}
                onChange={setCreateNote}
                placeholder="可选"
              />
            </div>
          </div>

          <div className="st-setting-list st-dlg-divider-list">
            <SettingRow title="入口门禁">
              <Segmented
                size="sm"
                value={createIngress}
                onChange={(v) => setCreateIngress(v as "google" | "any")}
                options={[
                  { value: "google", label: "仅 Google" },
                  { value: "any", label: "任意客户端" },
                ]}
              />
            </SettingRow>

            <SettingRow
              title={
                <>
                  <span>OAuth 配对窗口</span>
                  <InfoTip
                    label="OAuth 配对窗口"
                    summary="创建后自动开放 OAuth 配对的时长，设为 0 表示创建后保持锁定，稍后再手动临时开放"
                  />
                </>
              }
            >
              <NumberStepper
                value={createPairingMinutes}
                onChange={setCreatePairingMinutes}
                min={0}
                max={120}
                step={5}
                unit="分钟"
              />
            </SettingRow>

            <SettingRow
              title={
                <>
                  <span>签发无头节点配对码</span>
                  <InfoTip
                    label="签发无头节点配对码"
                    summary={
                      nodeDistDisabled
                        ? "使用桌面客户端连接时会自动配对本机节点，仅纯命令行部署无头节点时才需签发 10 分钟一次性配对码"
                        : "创建空间时同步生成 10 分钟有效的一次性节点配对命令，同伴可直接在自己电脑接入该空间"
                    }
                  />
                </>
              }
            >
              <Switch
                checked={createIssuePairCode}
                onChange={setCreateIssuePairCode}
                label="签发无头节点配对码"
              />
            </SettingRow>
          </div>
          <button type="submit" hidden aria-hidden="true" />
        </form>
      </Modal>

      {/* 2. 一次性凭据 / 节点配对码展示弹窗 */}
      <Modal
        open={bundleModal.open}
        title={bundleModal.title}
        width={560}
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
              text={buildOnboardingSummaryText(bundleModal, nodeDistDisabled)}
              label="复制全部"
              copiedLabel="已复制"
              variant="tonal"
            />
            <Button
              size="sm"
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
              完成
            </Button>
          </>
        }
      >
        <div className="nx-col" style={{ gap: 14 }}>
          {bundleModal.credentials && (
            <span className="nx-muted" style={{ fontSize: 12 }}>
              密钥仅本次明文展示，同伴连上桌面端后可在自己「接入」页随时查看 MCP 令牌与开关配对窗口
            </span>
          )}

          {bundleModal.credentials && (
            <div className="nx-col" style={{ gap: 8 }}>
              <div className="nx-row-between">
                <span className="nx-strong" style={{ fontSize: 13 }}>
                  1. 官方客户端下载
                </span>
                <div className="nx-row" style={{ gap: 6 }}>
                  <CopyButton text={GITHUB_RELEASES_URL} size="xs" variant="ghost" label="复制" />
                  <Button
                    size="xs"
                    variant="tonal"
                    onClick={() => {
                      void openExternalUrl(GITHUB_RELEASES_URL).then((ok) => {
                        if (!ok) toast("未能拉起系统浏览器，请手动访问 GitHub Releases", "error");
                      });
                    }}
                  >
                    GitHub Releases
                  </Button>
                </div>
              </div>

              <div className="nx-strong" style={{ fontSize: 13, marginTop: 6 }}>
                2. 桌面客户端远程连接（开启「本机作为工作节点接入」即自动配对）
              </div>
              <div className="nx-row-between">
                <span className="nx-muted" style={{ fontSize: 12 }}>空间地址</span>
                <div className="nx-row" style={{ gap: 6 }}>
                  <CodeTag>{bundleModal.credentials.remoteUrl}</CodeTag>
                  <CopyButton text={bundleModal.credentials.remoteUrl} size="xs" variant="ghost" />
                </div>
              </div>
              {bundleModal.credentials.remoteAdminToken && (
                <div className="nx-row-between">
                  <span className="nx-muted" style={{ fontSize: 12 }}>接入令牌</span>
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

              <div className="nx-strong" style={{ fontSize: 13, marginTop: 6 }}>
                3. Gemini 自定义 MCP
              </div>
              <div className="nx-row-between">
                <span className="nx-muted" style={{ fontSize: 12 }}>MCP 地址</span>
                <div className="nx-row" style={{ gap: 6 }}>
                  <CodeTag>{bundleModal.credentials.mcpUrl}</CodeTag>
                  <CopyButton text={bundleModal.credentials.mcpUrl} size="xs" variant="ghost" />
                </div>
              </div>
              {bundleModal.credentials.mcpToken && (
                <div className="nx-row-between">
                  <span className="nx-muted" style={{ fontSize: 12 }}>MCP 令牌</span>
                  <div className="nx-row" style={{ gap: 6 }}>
                    <CodeTag>{bundleModal.credentials.mcpToken}</CodeTag>
                    <CopyButton text={bundleModal.credentials.mcpToken} size="xs" variant="ghost" />
                  </div>
                </div>
              )}
            </div>
          )}

          {bundleModal.pairCode && (
            <div className="nx-col" style={{ gap: 8 }}>
              <div className="nx-strong" style={{ fontSize: 13 }}>
                {nodeDistDisabled
                  ? "无头节点手动配对（10 分钟有效）"
                  : "节点接入（10 分钟有效）"}
              </div>
              {!nodeDistDisabled && bundleModal.pairCode.installWin && (
                <div className="nx-col" style={{ gap: 4 }}>
                  <div className="nx-row-between">
                    <span className="nx-muted" style={{ fontSize: 12 }}>PowerShell</span>
                    <CopyButton
                      text={bundleModal.pairCode.installWin}
                      size="xs"
                      variant="ghost"
                      label="复制"
                    />
                  </div>
                  <CodeTag>{bundleModal.pairCode.installWin}</CodeTag>
                </div>
              )}
              {!nodeDistDisabled && bundleModal.pairCode.installUnix && (
                <div className="nx-col" style={{ gap: 4 }}>
                  <div className="nx-row-between">
                    <span className="nx-muted" style={{ fontSize: 12 }}>macOS / Linux</span>
                    <CopyButton
                      text={bundleModal.pairCode.installUnix}
                      size="xs"
                      variant="ghost"
                      label="复制"
                    />
                  </div>
                  <CodeTag>{bundleModal.pairCode.installUnix}</CodeTag>
                </div>
              )}
              {nodeDistDisabled && bundleModal.pairCode.commandWin && (
                <div className="nx-col" style={{ gap: 4 }}>
                  <div className="nx-row-between">
                    <span className="nx-muted" style={{ fontSize: 12 }}>Windows</span>
                    <CopyButton
                      text={bundleModal.pairCode.commandWin}
                      size="xs"
                      variant="ghost"
                      label="复制"
                    />
                  </div>
                  <CodeTag>{bundleModal.pairCode.commandWin}</CodeTag>
                </div>
              )}
              {nodeDistDisabled && bundleModal.pairCode.commandUnix && (
                <div className="nx-col" style={{ gap: 4 }}>
                  <div className="nx-row-between">
                    <span className="nx-muted" style={{ fontSize: 12 }}>macOS / Linux</span>
                    <CopyButton
                      text={bundleModal.pairCode.commandUnix}
                      size="xs"
                      variant="ghost"
                      label="复制"
                    />
                  </div>
                  <CodeTag>{bundleModal.pairCode.commandUnix}</CodeTag>
                </div>
              )}
              <div className="nx-row-between">
                <span className="nx-muted" style={{ fontSize: 12 }}>配对码</span>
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
        width={400}
        onClose={() => !rotating && setRotateTarget(null)}
        footer={
          <>
            <Button size="sm" disabled={rotating} onClick={() => setRotateTarget(null)}>
              取消
            </Button>
            <Button
              size="sm"
              variant="primary"
              disabled={rotating || (!rotateMcp && !rotateRemote)}
              onClick={() => void handleConfirmRotate()}
            >
              {rotating ? "轮换中…" : "确认轮换"}
            </Button>
          </>
        }
      >
        <div className="st-setting-list">
          <SettingRow title="MCP 令牌">
            <Switch checked={rotateMcp} onChange={setRotateMcp} label="轮换 MCP 令牌" />
          </SettingRow>
          <SettingRow title="远程管理令牌">
            <Switch checked={rotateRemote} onChange={setRotateRemote} label="轮换远程管理令牌" />
          </SettingRow>
          <SettingRow title="吊销已授权 OAuth">
            <Switch
              checked={rotateRevokeOAuth}
              onChange={setRotateRevokeOAuth}
              label="吊销已授权 OAuth"
            />
          </SettingRow>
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
