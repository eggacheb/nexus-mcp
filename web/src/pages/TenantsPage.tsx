import { useCallback, useEffect, useRef, useState } from "react";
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
  getReleaseTagUrl,
  isVersionBelow,
  normalizeReleaseVersion,
  resolveReleaseAsset,
  type LinuxPackageKind,
  type ReleaseOs,
} from "../lib/releaseLinks";
import {
  IconDownload,
  IconExternalLink,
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
  EmptyState,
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

const READABLE_PW_ALPHABET =
  "ABCDEFGHJKLMNPQRSTUVWXYZabcdefghjkmnpqrstuvwxyz23456789";

function generateReadablePassword(len = 16): string {
  const buf = new Uint8Array(len);
  if (typeof window !== "undefined" && window.crypto?.getRandomValues) {
    window.crypto.getRandomValues(buf);
  } else {
    for (let i = 0; i < len; i += 1) {
      buf[i] = Math.floor(Math.random() * 256);
    }
  }
  let out = "";
  for (let i = 0; i < len; i += 1) {
    out += READABLE_PW_ALPHABET[buf[i] % READABLE_PW_ALPHABET.length];
  }
  return out;
}

function buildOnboardingSummaryText(
  state: BundleModalState,
  nodeDistDisabled: boolean,
  fallbackServerUrl: string,
  version?: string
): string {
  const lines: string[] = [];
  const winSetup = resolveReleaseAsset("windows", version, "setup");
  const macApp = resolveReleaseAsset("macos", version);
  const linuxDesktop = resolveReleaseAsset("linux", version, "setup", "desktop");
  const linuxHeadless = resolveReleaseAsset("linux", version, "setup", "headless");
  const releasePageUrl = getReleaseTagUrl(version);

  lines.push(`【Nexus MCP · ${state.tenantLabel || state.tenantSlug}】`);
  if (state.credentials) {
    const serverUrl =
      state.credentials.serverUrl ||
      state.credentials.remoteUrl.replace(/\/t\/[^/]+$/, "") ||
      fallbackServerUrl;
    const username = state.credentials.username || state.tenantSlug;
    lines.push("");
    if (winSetup.isDirectLink) {
      lines.push("1. 下载官方客户端（GitHub 直链，Windows 默认下载 setup 安装包）：");
      lines.push(`   - Windows (x64 安装包)：${winSetup.downloadUrl}`);
      lines.push(`   - macOS (Apple Silicon)：${macApp.downloadUrl}`);
      lines.push(`   - Linux (x64 桌面端)：${linuxDesktop.downloadUrl}`);
      lines.push(`   - Linux (x64 Headless)：${linuxHeadless.downloadUrl}`);
      lines.push(`   - 全部版本：${releasePageUrl}`);
    } else {
      lines.push(`1. 下载官方客户端：${releasePageUrl}`);
    }
    lines.push(`2. 服务器地址：${serverUrl}`);
    lines.push(`3. 账号：${username}`);
    if (state.credentials.password) {
      lines.push(`4. 密码：${state.credentials.password}`);
    }
    lines.push("");
    lines.push(
      "打开客户端登录以上账号，随后在「连接与接入」开启配对并复制 MCP 地址填入 Gemini（客户端 ID 与密钥留空即可）"
    );
  }
  if (state.pairCode) {
    lines.push("");
    lines.push(
      nodeDistDisabled
        ? "无头设备手动接入（配对码 10 分钟内有效，需先从 GitHub Releases 下载客户端）："
        : "设备手动接入（配对码 10 分钟内有效）："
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
    relayMode: false,
    localExecutorDisabled: Boolean(status?.localExecutorDisabled),
    nodeDistDisabled: Boolean(status?.nodeDistDisabled),
    tenants: [],
  });
  const isRelayMode = Boolean(snapshot.relayMode);
  const nodeDistDisabled = Boolean(
    isRelayMode || snapshot.nodeDistDisabled || status?.nodeDistDisabled
  );
  const [loading, setLoading] = useState(false);
  const [busySlug, setBusySlug] = useState<string | null>(null);
  const [minVerInput, setMinVerInput] = useState("");
  const [minVerSaving, setMinVerSaving] = useState(false);
  const [minVerDirty, setMinVerDirty] = useState(false);
  const [minVerConfirmTarget, setMinVerConfirmTarget] = useState<string | null>(null);
  const minVerDirtyRef = useRef(false);
  const minVerSavingRef = useRef(false);
  const minVerConfirmOpenRef = useRef(false);
  minVerConfirmOpenRef.current = Boolean(minVerConfirmTarget);

  // 新建账号弹窗状态
  const [createOpen, setCreateOpen] = useState(false);
  const [createSlug, setCreateSlug] = useState("");
  const [createPassword, setCreatePassword] = useState("");
  const [createLabel, setCreateLabel] = useState("");
  const [createNote, setCreateNote] = useState("");
  const [createIngress, setCreateIngress] = useState<"google" | "any">("google");
  const [createPairingMinutes, setCreatePairingMinutes] = useState(15);
  const [createIssuePairCode, setCreateIssuePairCode] = useState(false);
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
  const [bundleDownloadOs, setBundleDownloadOs] = useState<ReleaseOs>("windows");
  const [bundleLinuxKind, setBundleLinuxKind] = useState<LinuxPackageKind>("desktop");

  // 重置密码弹窗
  const [resetTarget, setResetTarget] = useState<TenantSummaryItem | null>(null);
  const [resetPassword, setResetPassword] = useState("");
  const [resetRevokeOAuth, setResetRevokeOAuth] = useState(false);
  const [resetting, setResetting] = useState(false);

  // 删除确认弹窗
  const [deleteTarget, setDeleteTarget] = useState<TenantSummaryItem | null>(null);

  const loadTenants = useCallback(async (silent = false) => {
    if (!silent) setLoading(true);
    try {
      const data = await apiGet<TenantsListResponse>("/api/tenants");
      setSnapshot({
        hubBaseUrl: data.hubBaseUrl ?? "",
        relayMode: Boolean(data.relayMode),
        localExecutorDisabled: Boolean(data.localExecutorDisabled),
        nodeDistDisabled: Boolean(data.nodeDistDisabled),
        serverVersion: data.serverVersion ?? null,
        minClientVersion: data.minClientVersion ?? null,
        tenants: data.tenants ?? [],
      });
      if (
        !minVerDirtyRef.current &&
        !minVerSavingRef.current &&
        !minVerConfirmOpenRef.current
      ) {
        setMinVerInput(data.minClientVersion ?? "");
      }
    } catch (err) {
      if (!silent) {
        toast((err as Error).message || "加载账号列表失败", "error");
      }
    } finally {
      if (!silent) setLoading(false);
    }
  }, [toast]);

  const commitSaveMinClientVersion = async (nextValue: string) => {
    if (minVerSavingRef.current) return;
    minVerSavingRef.current = true;
    setMinVerSaving(true);
    try {
      const res = await apiPost<{
        ok?: boolean;
        minClientVersion?: string | null;
        kickedCount?: number;
      }>("/api/relay/policy", {
        minClientVersion: nextValue,
      });
      const saved = res?.minClientVersion ?? "";
      minVerDirtyRef.current = false;
      setMinVerDirty(false);
      setMinVerInput(saved);
      setSnapshot((prev) => ({ ...prev, minClientVersion: saved || null }));
      const kicked = res?.kickedCount ?? 0;
      toast(
        saved
          ? kicked > 0
            ? `已要求最低客户端版本 v${saved}（已断开 ${kicked} 台旧版设备）`
            : `已要求最低客户端版本 v${saved}`
          : "已取消最低客户端版本限制",
        "success"
      );
      onRefresh();
      await loadTenants(true);
    } catch (err) {
      toast((err as Error).message || "更新版本策略失败", "error");
    } finally {
      minVerSavingRef.current = false;
      setMinVerSaving(false);
    }
  };

  const handleRequestSaveMinClientVersion = () => {
    if (minVerSavingRef.current) return;
    const nextRaw = minVerInput.trim();
    if (!nextRaw) {
      void commitSaveMinClientVersion("");
      return;
    }
    const normalized = normalizeReleaseVersion(nextRaw);
    if (!normalized) {
      toast("版本号格式无效，请输入如 2.1.0 或留空取消限制", "error");
      return;
    }
    const currentVer = normalizeReleaseVersion(status?.version);
    if (currentVer && isVersionBelow(currentVer, normalized)) {
      setMinVerConfirmTarget(normalized);
      return;
    }
    void commitSaveMinClientVersion(normalized);
  };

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
    setCreatePassword("");
    setCreateLabel("");
    setCreateNote("");
    setCreateIngress(status?.security?.ingressMode === "any" ? "any" : "google");
    setCreatePairingMinutes(15);
    setCreateIssuePairCode(false);
    setCreateOpen(true);
  };

  const handleCreate = async () => {
    const cleanSlug = createSlug.trim().toLowerCase();
    if (!cleanSlug) {
      toast("请填写账号标识（例如 alice）", "error");
      return;
    }
    if (createPassword.trim() && createPassword.trim().length < 8) {
      toast("密码长度至少需要 8 位", "error");
      return;
    }
    setCreating(true);
    try {
      const res = await apiPost<TenantCreateResponse>("/api/tenants", {
        slug: cleanSlug,
        password: createPassword.trim() || undefined,
        label: createLabel.trim() || undefined,
        note: createNote.trim() || undefined,
        ingressMode: createIngress,
        openPairingMinutes: createPairingMinutes,
        issuePairCode: createIssuePairCode,
      });
      setCreateOpen(false);
      toast(`已创建账号「${res.tenant.label}」`, "success");
      setBundleModal({
        open: true,
        title: `账号凭据 · ${res.tenant.label}`,
        tenantSlug: res.tenant.slug,
        tenantLabel: res.tenant.label,
        credentials: res.credentials,
        pairCode: res.pairCode ?? null,
      });
      await loadTenants(true);
      onRefresh();
    } catch (err) {
      toast((err as Error).message || "创建账号失败", "error");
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
          ? `已启用账号「${t.label}」`
          : `已停用账号「${t.label}」（节点已断开且入口返回隐身 404）`,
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

  const handleConfirmResetPassword = async () => {
    if (!resetTarget) return;
    if (resetPassword.trim() && resetPassword.trim().length < 8) {
      toast("新密码长度至少需要 8 位", "error");
      return;
    }
    setResetting(true);
    try {
      const res = await apiPost<TenantCreateResponse>(
        `/api/tenants/${encodeURIComponent(resetTarget.slug)}/reset-password`,
        {
          password: resetPassword.trim() || undefined,
          revokeOAuth: resetRevokeOAuth,
        }
      );
      const label = resetTarget.label;
      const slug = resetTarget.slug;
      setResetTarget(null);
      setResetPassword("");
      setBundleModal({
        open: true,
        title: `新密码已生效 · ${label}`,
        tenantSlug: slug,
        tenantLabel: label,
        credentials: res.credentials,
        pairCode: null,
      });
      toast(`已重置「${label}」的登录密码，旧设备会话已自动失效`, "success");
      await loadTenants(true);
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setResetting(false);
    }
  };

  const handleConfirmDelete = async () => {
    if (!deleteTarget) return;
    const target = deleteTarget;
    setDeleteTarget(null);
    setBusySlug(target.slug);
    try {
      await apiDelete(`/api/tenants/${encodeURIComponent(target.slug)}`);
      toast(`已删除账号「${target.label}」及其隔离数据`, "success");
      await loadTenants(true);
      onRefresh();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setBusySlug(null);
    }
  };

  const enabledCount = snapshot.tenants.filter((t) => t.enabled).length;
  const totalOnlineNodes = snapshot.tenants.reduce(
    (sum, t) => sum + (isRelayMode ? (t.online ? 1 : 0) : t.onlineNodeCount || 0),
    0
  );
  const previewBase = (snapshot.hubBaseUrl || status?.publicUrl || "https://nexus.example.com").replace(/\/+$/, "");
  const previewSlug = createSlug.trim().toLowerCase() || "alice";

  const headMetaContent =
    snapshot.tenants.length > 0 ? (
      <span className="nx-muted">
        <strong>{enabledCount}</strong>/{snapshot.tenants.length} ·{" "}
        <strong>{totalOnlineNodes}</strong> 在线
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
        新建账号
      </Button>
    </>
  );

  const useExternalHead = headMetaSlot !== undefined || headActionsSlot !== undefined;

  const modalServerUrl =
    bundleModal.credentials?.serverUrl ||
    bundleModal.credentials?.remoteUrl.replace(/\/t\/[^/]+$/, "") ||
    previewBase;
  const modalUsername = bundleModal.credentials?.username || bundleModal.tenantSlug;
  const modalAsset = resolveReleaseAsset(
    bundleDownloadOs,
    status?.version,
    "setup",
    bundleLinuxKind
  );
  const modalReleaseTagUrl = getReleaseTagUrl(status?.version);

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

      <TableCard
        barLeft={
          <>
            <strong>子账号</strong>
            {snapshot.tenants.length > 0 && (
              <span className="nx-muted">{snapshot.tenants.length}</span>
            )}
            <InfoTip
              label="账号管理"
              summary={
                isRelayMode
                  ? "为朋友或团队成员分配独立云端账号，各自的数据、历史记录与 Gemini 授权完全保存在各自电脑上"
                  : "为朋友或团队成员分配独立隔离空间，各账号的设备、目录、会话与 Gemini 授权互不可见"
              }
              items={[
                {
                  label: "1. 新建账号",
                  desc: "点右上角新建账号，填好用户名即自动生成专属密码与 MCP 地址",
                },
                {
                  label: "2. 发给对方",
                  desc: "创建后点「复制全部」，对方下载官方桌面端并输入服务器地址与账号密码登录",
                },
                {
                  label: "3. 接入 AI",
                  desc: "对方登录云端服务后开启配对，在 Gemini 只填专属 MCP 地址（客户端 ID 与密钥留空）并点批准即可",
                },
                {
                  label: "关于管理员",
                  desc: "列表仅展示子账号，你自己的管理员空间直接在「连接与接入」管理",
                },
              ]}
            />
          </>
        }
        barRight={
          isRelayMode ? (
            <div className="nx-row" style={{ gap: 6, flexWrap: "nowrap" }}>
              <span className="nx-muted" style={{ fontSize: 12, whiteSpace: "nowrap" }}>
                最低客户端版本
              </span>
              <div style={{ width: 112 }}>
                <TextInput
                  size="sm"
                  mono
                  disabled={minVerSaving}
                  value={minVerInput}
                  onChange={(v) => {
                    setMinVerInput(v);
                    const dirty = v !== (snapshot.minClientVersion ?? "");
                    minVerDirtyRef.current = dirty;
                    setMinVerDirty(dirty);
                  }}
                  placeholder="不限"
                  onKeyDown={(e) => {
                    if (
                      e.key === "Enter" &&
                      !e.nativeEvent.isComposing &&
                      !minVerSaving &&
                      !minVerConfirmTarget &&
                      (minVerDirty || minVerInput.trim() !== (snapshot.minClientVersion ?? ""))
                    ) {
                      e.preventDefault();
                      handleRequestSaveMinClientVersion();
                    }
                  }}
                />
              </div>
              <Button
                size="xs"
                variant="tonal"
                disabled={minVerSaving || (!minVerDirty && minVerInput.trim() === (snapshot.minClientVersion ?? ""))}
                onClick={handleRequestSaveMinClientVersion}
              >
                {minVerSaving ? "保存中…" : "应用"}
              </Button>
            </div>
          ) : undefined
        }
      >
        {snapshot.tenants.length === 0 ? (
          <EmptyState
            icon={<IconKey size={20} />}
            title={loading ? "正在加载…" : "暂无子账号"}
            desc={
              loading
                ? undefined
                : "给朋友或同事创建独立账号，共享同一台云端服务，彼此的电脑、目录与对话完全隔离"
            }
            action={
              loading ? undefined : (
                <Button size="sm" variant="primary" onClick={handleOpenCreate}>
                  <IconPlus size={14} />
                  新建账号
                </Button>
              )
            }
          />
        ) : (
          <div className="st-table-wrap">
            <table className="st-table">
              <thead>
                <tr>
                  <th>账号</th>
                  <th>启用</th>
                  <th>{isRelayMode ? "状态" : "设备"}</th>
                  {!isRelayMode && <th>配对</th>}
                  <th>MCP 地址</th>
                  <th className="is-right" aria-label="操作" />
                </tr>
              </thead>
              <tbody>
                {snapshot.tenants.map((t) => {
                  const isBusy = busySlug === t.slug;
                  const displayUser = t.username || t.slug;
                  return (
                    <tr key={t.slug} className={t.enabled ? "" : "is-muted"}>
                      <td>
                        <div className="nx-col" style={{ gap: 2 }}>
                          <div className="nx-row" style={{ gap: 6 }}>
                            <span className="nx-strong">{t.label}</span>
                            {t.label !== displayUser && <CodeTag>{displayUser}</CodeTag>}
                            {t.ingressMode === "any" && <Badge tone="neutral">开放</Badge>}
                          </div>
                          {t.note && <span className="nx-muted" style={{ fontSize: 12 }}>{t.note}</span>}
                        </div>
                      </td>
                      <td>
                        <Switch
                          checked={t.enabled}
                          busy={isBusy}
                          label={`切换账号 ${t.label} 启停状态`}
                          onChange={(next) => void handleToggleEnabled(t, next)}
                        />
                      </td>
                      <td>
                        {isRelayMode ? (
                          <Badge tone={t.online ? "success" : "neutral"}>
                            {t.online ? "在线" : "离线"}
                          </Badge>
                        ) : (
                          <span className="nx-muted" style={{ fontVariantNumeric: "tabular-nums" }}>
                            {t.onlineNodeCount}/{t.nodeCount} · {t.activeSessions} 会话
                          </span>
                        )}
                      </td>
                      {!isRelayMode && (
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
                      )}
                      <td>
                        <div className="nx-row" style={{ gap: 6, flexWrap: "nowrap" }}>
                          <CodeTag title={t.mcpUrl}>{t.mcpUrl}</CodeTag>
                          <CopyButton text={t.mcpUrl} size="xs" variant="ghost" label="复制" />
                        </div>
                      </td>
                      <td className="is-right">
                        <div className="st-table-actions">
                          {!nodeDistDisabled && (
                            <Button
                              size="xs"
                              variant="tonal"
                              disabled={!t.enabled || isBusy}
                              onClick={() => void handleIssuePairCode(t)}
                            >
                              配对码
                            </Button>
                          )}
                          <Button
                            size="xs"
                            variant="ghost"
                            disabled={isBusy}
                            title="重置登录密码"
                            onClick={() => {
                              setResetPassword("");
                              setResetRevokeOAuth(false);
                              setResetTarget(t);
                            }}
                          >
                            <IconKey size={13} />
                            改密
                          </Button>
                          <Button
                            size="xs"
                            variant="ghost"
                            className="nx-btn--hover-danger"
                            disabled={isBusy}
                            title="删除账号"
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
        )}
      </TableCard>

      {/* 1. 新建账号弹窗 */}
      <Modal
        open={createOpen}
        title="新建账号"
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
              <span className="nx-row" style={{ gap: 5 }}>
                <label className="nx-field-label" htmlFor="tenant-slug-input">
                  账号
                </label>
                <InfoTip
                  label="账号标识"
                  summary="用于登录桌面端的用户名，同时作为专属 MCP 路径 /t/<账号>/mcp，创建后不可修改"
                />
              </span>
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

          <div className="nx-field">
            <div className="nx-row-between">
              <label className="nx-field-label" htmlFor="tenant-pw-input">
                初始密码
              </label>
              <Button
                type="button"
                size="xs"
                variant="ghost"
                disabled={creating}
                onClick={() => setCreatePassword(generateReadablePassword())}
              >
                随机生成
              </Button>
            </div>
            <TextInput
              id="tenant-pw-input"
              size="sm"
              mono
              value={createPassword}
              onChange={setCreatePassword}
              placeholder="留空则自动生成 16 位随机密码"
            />
          </div>

          <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 10 }}>
            <div className="nx-field">
              <label className="nx-field-label" htmlFor="tenant-label-input">
                显示名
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
            <SettingRow
              title={
                <>
                  <span>入口门禁</span>
                  <InfoTip
                    label="入口门禁"
                    items={[
                      {
                        label: "仅 Google",
                        desc: "仅放行 Google 云端来源（推荐 Gemini 网页版），非授权探测返回 404 隐身",
                      },
                      {
                        label: "任意客户端",
                        desc: "放行所有持有有效 OAuth 令牌的 MCP 客户端（兼容 Claude、ChatGPT 等）",
                      },
                    ]}
                  />
                </>
              }
            >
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

            {!isRelayMode && (
              <SettingRow
                title={
                  <>
                    <span>OAuth 配对窗口</span>
                    <InfoTip
                      label="OAuth 配对窗口"
                      summary="创建后自动开放 OAuth 配对的时长，设为 0 表示保持锁定，稍后再手动开放"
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
            )}

            {!nodeDistDisabled && (
              <SettingRow
                title={
                  <>
                    <span>签发节点配对码</span>
                    <InfoTip
                      label="签发节点配对码"
                      summary="同步生成 10 分钟有效的一次性节点配对命令，供命令行无头节点接入"
                    />
                  </>
                }
              >
                <Switch
                  checked={createIssuePairCode}
                  onChange={setCreateIssuePairCode}
                  label="签发节点配对码"
                />
              </SettingRow>
            )}
          </div>
          <button type="submit" hidden aria-hidden="true" />
        </form>
      </Modal>

      {/* 2. 一次性账号凭据 / 节点配对码展示弹窗 */}
      <Modal
        open={bundleModal.open}
        title={bundleModal.title}
        width={580}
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
              text={buildOnboardingSummaryText(
                bundleModal,
                nodeDistDisabled,
                previewBase,
                status?.version
              )}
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
              密码仅本次明文展示，同伴登录桌面端后可在设置中自行修改密码并查看 Gemini MCP 地址
            </span>
          )}

          {bundleModal.credentials && (
            <div className="nx-col" style={{ gap: 10 }}>
              <div className="nx-dl-card">
                <div className="nx-row-between" style={{ gap: 8 }}>
                  <div className="nx-row" style={{ gap: 8 }}>
                    <span className="nx-strong" style={{ fontSize: 13 }}>官方客户端</span>
                    <Badge tone={bundleDownloadOs === "linux" && bundleLinuxKind === "headless" ? "brand" : "neutral"}>
                      {modalAsset.archLabel}
                    </Badge>
                  </div>
                  <div className="nx-row" style={{ gap: 6 }}>
                    <Segmented
                      size="sm"
                      value={bundleDownloadOs}
                      onChange={setBundleDownloadOs}
                      options={[
                        { value: "windows", label: "Windows" },
                        { value: "macos", label: "macOS" },
                        { value: "linux", label: "Linux" },
                      ]}
                    />
                    {bundleDownloadOs === "linux" && (
                      <Segmented
                        size="sm"
                        value={bundleLinuxKind}
                        onChange={setBundleLinuxKind}
                        options={[
                          { value: "desktop", label: "桌面端" },
                          { value: "headless", label: "Headless" },
                        ]}
                      />
                    )}
                  </div>
                </div>

                <div className="nx-dl-card__meta">
                  <div className="nx-dl-card__filename">{modalAsset.fileName}</div>
                  <div className="nx-dl-card__url">{modalAsset.downloadUrl}</div>
                </div>

                <div className="nx-row-between" style={{ gap: 8 }}>
                  <Button
                    size="xs"
                    variant="ghost"
                    onClick={() => {
                      void openExternalUrl(modalReleaseTagUrl).then((ok) => {
                        if (!ok) toast("未能拉起系统浏览器，请手动访问 GitHub Releases", "error");
                      });
                    }}
                  >
                    <IconExternalLink size={13} />
                    全部版本
                  </Button>
                  <div className="nx-row" style={{ gap: 6 }}>
                    <CopyButton
                      text={modalAsset.downloadUrl}
                      size="xs"
                      variant="tonal"
                      label="复制直链"
                    />
                    <Button
                      size="xs"
                      variant="primary"
                      onClick={() => {
                        void openExternalUrl(modalAsset.downloadUrl).then((ok) => {
                          if (!ok) toast("未能拉起系统浏览器，请先复制 GitHub 直链手动打开", "error");
                        });
                      }}
                    >
                      <IconDownload size={13} />
                      GitHub 直链下载
                    </Button>
                  </div>
                </div>
              </div>

              <div className="nx-row-between">
                <span className="nx-muted" style={{ fontSize: 12 }}>服务器地址</span>
                <div className="nx-row" style={{ gap: 6 }}>
                  <CodeTag>{modalServerUrl}</CodeTag>
                  <CopyButton text={modalServerUrl} size="xs" variant="ghost" />
                </div>
              </div>

              <div className="nx-row-between">
                <span className="nx-muted" style={{ fontSize: 12 }}>账号</span>
                <div className="nx-row" style={{ gap: 6 }}>
                  <CodeTag>{modalUsername}</CodeTag>
                  <CopyButton text={modalUsername} size="xs" variant="ghost" />
                </div>
              </div>

              {bundleModal.credentials.password && (
                <div className="nx-row-between">
                  <span className="nx-muted" style={{ fontSize: 12 }}>密码</span>
                  <div className="nx-row" style={{ gap: 6 }}>
                    <CodeTag>{bundleModal.credentials.password}</CodeTag>
                    <CopyButton text={bundleModal.credentials.password} size="xs" variant="ghost" />
                  </div>
                </div>
              )}

              <div className="nx-row-between">
                <span className="nx-muted" style={{ fontSize: 12 }}>Gemini MCP</span>
                <div className="nx-row" style={{ gap: 6 }}>
                  <CodeTag>{bundleModal.credentials.mcpUrl}</CodeTag>
                  <CopyButton text={bundleModal.credentials.mcpUrl} size="xs" variant="ghost" />
                </div>
              </div>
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
                  <div className="nx-dl-code-full">{bundleModal.pairCode.installWin}</div>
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
                  <div className="nx-dl-code-full">{bundleModal.pairCode.installUnix}</div>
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
                  <div className="nx-dl-code-full">{bundleModal.pairCode.commandWin}</div>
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
                  <div className="nx-dl-code-full">{bundleModal.pairCode.commandUnix}</div>
                </div>
              )}
              <div className="nx-col" style={{ gap: 4 }}>
                <div className="nx-row-between">
                  <span className="nx-muted" style={{ fontSize: 12 }}>一次性配对码</span>
                  <CopyButton text={bundleModal.pairCode.code} size="xs" variant="ghost" label="复制" />
                </div>
                <div className="nx-dl-code-full">{bundleModal.pairCode.code}</div>
              </div>
            </div>
          )}
        </div>
      </Modal>

      {/* 3. 重置密码弹窗 */}
      <Modal
        open={Boolean(resetTarget)}
        title={resetTarget ? `重置密码 · ${resetTarget.label}` : "重置密码"}
        width={420}
        onClose={() => !resetting && setResetTarget(null)}
        footer={
          <>
            <Button size="sm" disabled={resetting} onClick={() => setResetTarget(null)}>
              取消
            </Button>
            <Button
              size="sm"
              variant="primary"
              disabled={resetting}
              onClick={() => void handleConfirmResetPassword()}
            >
              {resetting ? "重置中…" : "确认重置"}
            </Button>
          </>
        }
      >
        <form
          className="nx-stack"
          onSubmit={(e) => {
            e.preventDefault();
            if (!resetting) void handleConfirmResetPassword();
          }}
        >
          <div className="nx-field">
            <div className="nx-row-between">
              <label className="nx-field-label" htmlFor="tenant-reset-pw-input">
                新密码
              </label>
              <Button
                type="button"
                size="xs"
                variant="ghost"
                disabled={resetting}
                onClick={() => setResetPassword(generateReadablePassword())}
              >
                随机生成
              </Button>
            </div>
            <TextInput
              id="tenant-reset-pw-input"
              autoFocus
              size="sm"
              mono
              value={resetPassword}
              onChange={setResetPassword}
              placeholder="留空则自动生成 16 位随机密码"
            />
          </div>

          {!isRelayMode && (
            <div className="st-setting-list st-dlg-divider-list">
              <SettingRow
                title={
                  <>
                    <span>吊销已授权 OAuth</span>
                    <InfoTip
                      label="吊销已授权 OAuth"
                      summary="同时使该账号已绑定的 Gemini OAuth 令牌失效，需要重新配对授权"
                    />
                  </>
                }
              >
                <Switch
                  checked={resetRevokeOAuth}
                  onChange={setResetRevokeOAuth}
                  label="吊销已授权 OAuth"
                />
              </SettingRow>
            </div>
          )}
          <button type="submit" hidden aria-hidden="true" />
        </form>
      </Modal>

      {/* 4. 删除账号确认弹窗 */}
      <ConfirmDialog
        open={Boolean(deleteTarget)}
        danger
        title="删除同伴账号"
        message={
          deleteTarget
            ? isRelayMode
              ? `确定删除账号「${deleteTarget.label}」（/t/${deleteTarget.slug}）吗？其当前云端连接将立即断开且公网入口返回隐身 404，对方电脑上的本地记录不受影响`
              : `确定彻底删除账号「${deleteTarget.label}」（/t/${deleteTarget.slug}）吗？其所有节点将立即断开，独立配置、OAuth 授权与会话历史目录将被永久清除且不可恢复`
            : ""
        }
        confirmLabel="彻底删除"
        onConfirm={() => void handleConfirmDelete()}
        onCancel={() => setDeleteTarget(null)}
      />

      {/* 5. 最低客户端版本防自锁二次确认弹窗 */}
      <ConfirmDialog
        open={Boolean(minVerConfirmTarget)}
        danger
        title="确认提高最低客户端版本"
        message={
          minVerConfirmTarget
            ? `目标最低版本 v${minVerConfirmTarget} 高于本机当前版本 v${normalizeReleaseVersion(status?.version) || status?.version || "未知"}，保存后本机也会被立即断开并要求升级，确定继续吗？`
            : ""
        }
        confirmLabel="仍然保存"
        onConfirm={() => {
          const target = minVerConfirmTarget;
          setMinVerConfirmTarget(null);
          if (target) {
            void commitSaveMinClientVersion(target);
          }
        }}
        onCancel={() => setMinVerConfirmTarget(null)}
      />
    </div>
  );
}
