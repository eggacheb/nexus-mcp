import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { apiDelete, apiGet, apiPost } from "../lib/api";
import { openExternalUrl } from "../lib/tauriDesktop";
import type {
  CredentialsPayload,
  OAuthClientItem,
  StatusPayload,
} from "../lib/api";
import { IconEye, IconEyeOff, IconRefresh } from "../components/Icons";
import {
  Badge,
  Button,
  Card,
  CardHead,
  CodeTag,
  ConfirmDialog,
  CopyButton,
  InfoTip,
  KvList,
  KvRow,
  PageHead,
  Segmented,
  StatusIndicator,
  TableCard,
  TextInput,
  useToast,
} from "../components/ui";
import {
  classifyOAuthClient,
  shortClientId,
  stateSortRank,
  type ClassifiedOAuthClient,
} from "../features/access/oauthClientState";
import { deriveTunnelView, type TunnelMode } from "../features/access/tunnelStatus.mjs";

const TUNNEL_OPTIONS: { value: TunnelMode; label: string }[] = [
  { value: "none", label: "关闭" },
  { value: "external", label: "外部中转" },
  { value: "quick", label: "临时隧道" },
  { value: "tailscale", label: "Tailscale" },
  { value: "named", label: "命名隧道" },
];

export function AccessPage({
  active = true,
  status,
  onRefresh,
  tabSwitcher,
  headMetaSlot,
  headActionsSlot,
}: {
  active?: boolean;
  status: StatusPayload | null;
  onRefresh: () => void | Promise<unknown>;
  tabSwitcher?: React.ReactNode;
  headMetaSlot?: HTMLElement | null;
  headActionsSlot?: HTMLElement | null;
}) {
  const toast = useToast();
  const [creds, setCreds] = useState<CredentialsPayload | null>(null);
  const [clients, setClients] = useState<OAuthClientItem[]>([]);
  const [nowMs, setNowMs] = useState<number>(() => Date.now());
  const [pruningClients, setPruningClients] = useState(false);
  const [publicUrlInput, setPublicUrlInput] = useState("");
  const [showToken, setShowToken] = useState(false);
  const [savingUrl, setSavingUrl] = useState(false);
  const [tunnelBusy, setTunnelBusy] = useState(false);
  const [confirmNamedRoute, setConfirmNamedRoute] = useState(false);
  const [confirmRevokeAll, setConfirmRevokeAll] = useState(false);
  const [confirmActiveRevoke, setConfirmActiveRevoke] = useState<ClassifiedOAuthClient | null>(
    null
  );

  const loadSeqRef = useRef(0);
  const load = useCallback(
    async (silent = false): Promise<OAuthClientItem[] | null> => {
      const seq = ++loadSeqRef.current;
      try {
        const [cRes, clRes] = await Promise.all([
          apiGet<CredentialsPayload>("/api/credentials"),
          apiGet<{ clients: OAuthClientItem[] }>("/api/oauth/clients"),
        ]);
        if (seq !== loadSeqRef.current) return null;
        const list = clRes.clients ?? [];
        setCreds(cRes);
        setClients(list);
        setNowMs(Date.now());
        return list;
      } catch (err) {
        if (seq !== loadSeqRef.current) return null;
        if (!silent) toast((err as Error).message, "error");
        return null;
      }
    },
    [toast]
  );

  useEffect(() => {
    void load(false);
  }, [load]);

  useEffect(() => {
    if (!active) return;
    const timer = setInterval(() => {
      void load(true);
    }, 5000);
    return () => clearInterval(timer);
  }, [active, load]);

  useEffect(() => {
    if (status?.publicUrl !== undefined) setPublicUrlInput(status.publicUrl);
  }, [status?.publicUrl]);

  const classifiedClients = useMemo(() => {
    return clients
      .map((c) => classifyOAuthClient(c, nowMs))
      .sort((a, b) => {
        const r = stateSortRank(a.state) - stateSortRank(b.state);
        if (r !== 0) return r;
        return (b.lastUsedAtMs || b.createdAtMs) - (a.lastUsedAtMs || a.createdAtMs);
      });
  }, [clients, nowMs]);

  const cleanableClients = useMemo(
    () => classifiedClients.filter((c) => c.state === "failed" || c.state === "expired"),
    [classifiedClients]
  );

  const handlePruneInvalid = async () => {
    if (cleanableClients.length === 0) return;
    setPruningClients(true);
    try {
      try {
        const res = await apiPost<{ pruned?: number; clients?: OAuthClientItem[] }>(
          "/api/oauth/prune",
          {}
        );
        if (res.clients) {
          loadSeqRef.current += 1;
          setClients(res.clients);
        } else await load(true);
        toast(`已清理 ${res.pruned ?? cleanableClients.length} 条失效记录`, "success");
      } catch {
        const results = await Promise.allSettled(
          cleanableClients.map((item) =>
            apiDelete(`/api/oauth/clients/${encodeURIComponent(item.raw.clientId)}`)
          )
        );
        const succeeded = results.filter((r) => r.status === "fulfilled").length;
        const failed = results.length - succeeded;
        await load(true);
        if (failed === 0) {
          toast(`已清理 ${succeeded} 条失效记录`, "success");
        } else if (succeeded > 0) {
          toast(`已清理 ${succeeded} 条，另有 ${failed} 条失败`, "error");
        } else {
          toast("清理失效记录失败，请稍后重试", "error");
        }
      }
      onRefresh();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setPruningClients(false);
    }
  };

  const handleSavePublicUrl = async (val: string) => {
    setSavingUrl(true);
    try {
      const res = await apiPost<{ publicUrl?: string }>("/api/public-url", {
        publicUrl: val.trim(),
      });
      const nextUrl = res?.publicUrl ?? val.trim();
      setPublicUrlInput(nextUrl);
      toast(nextUrl ? "自定义公网 URL 已保存" : "已清空自定义公网 URL", "success");
      await load(true);
      onRefresh();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setSavingUrl(false);
    }
  };

  const handlePairing = async (open: boolean) => {
    try {
      await apiPost(open ? "/api/pairing/open" : "/api/pairing/lock");
      toast(open ? "配对窗口已开启（5 分钟）" : "配对已锁定", "success");
      onRefresh();
    } catch (err) {
      toast((err as Error).message, "error");
    }
  };

  const handleRevokeAll = async () => {
    try {
      await apiPost("/api/oauth/revoke-all");
      setConfirmRevokeAll(false);
      toast("已吊销全部客户端", "success");
      await load(true);
      onRefresh();
    } catch (err) {
      toast((err as Error).message, "error");
    }
  };

  const handleRevokeOne = async (clientId: string) => {
    try {
      const res = await apiDelete<{ clients: OAuthClientItem[] }>(
        `/api/oauth/clients/${encodeURIComponent(clientId)}`
      );
      loadSeqRef.current += 1;
      setClients(res.clients ?? []);
      setNowMs(Date.now());
      setConfirmActiveRevoke(null);
      toast("已移除客户端", "success");
      onRefresh();
    } catch (err) {
      toast((err as Error).message, "error");
    }
  };

  const handleTunnelAction = async (body: Record<string, unknown>, msg: string) => {
    setTunnelBusy(true);
    try {
      const res = await apiPost<{
        probe?: { ok?: boolean; ms?: number; error?: string };
        route?: { hostname?: string; dnsRouted?: boolean; dnsNote?: string };
        tailscale?: {
          installed?: boolean;
          loggedIn?: boolean;
          funnelActive?: boolean;
          dnsName?: string;
          url?: string;
          error?: string;
        };
      }>("/api/tunnel", body);
      if (body.action === "probe" && res?.probe) {
        if (res.probe.ok) {
          toast(`隧道可达（${res.probe.ms ?? 0}ms）`, "success");
        } else {
          toast(`隧道不可达：${res.probe.error || "探测未通过"}`, "error");
        }
      } else if (body.action === "detect-tailscale" && res?.tailscale) {
        const ts = res.tailscale;
        if (ts.error) {
          toast(`Tailscale 探测失败：${ts.error}`, "error");
        } else if (!ts.installed) {
          toast("未检测到 Tailscale 客户端", "info");
        } else if (!ts.loggedIn) {
          toast("已安装 Tailscale，但尚未登录", "info");
        } else if (ts.funnelActive) {
          toast(
            `Tailscale Funnel 已就绪${ts.url ? `：${ts.url}` : ts.dnsName ? `（${ts.dnsName}）` : ""}`,
            "success"
          );
        } else {
          toast(
            `Tailscale 已登录${ts.dnsName ? `（${ts.dnsName}）` : ""}，Funnel 尚未启用`,
            "info"
          );
        }
      } else if (body.action === "configure-named-route" && res?.route) {
        toast(
          res.route.dnsNote || `已写入 ${res.route.hostname || "域名"} 转发规则并重启隧道`,
          res.route.dnsRouted ? "success" : "info"
        );
      } else {
        toast(msg, "success");
      }
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      try {
        await load(true);
        await onRefresh();
      } catch {
        // 刷新失败时仍释放按钮禁用态，避免界面卡死
      } finally {
        setTunnelBusy(false);
      }
    }
  };

  const locked = status?.security?.locked ?? true;
  const isTenantSpace = Boolean(status?.tenantSlug);
  const isPureRelay = Boolean(status?.localExecutorDisabled);
  const hideHostTunnel = isTenantSpace || isPureRelay;
  const hideMcpToken =
    isPureRelay ||
    Boolean(creds?.tokenHidden) ||
    (!isTenantSpace && (!status || Boolean(status.remoteAdminMode)));
  const activeMcpUrl = creds?.publicUrl || creds?.url || "";
  const savedPublicUrl = (status?.publicUrl ?? "").trim();
  const urlDirty = publicUrlInput.trim() !== savedPublicUrl;

  const tunnelView = deriveTunnelView(status);
  const currentTunnelMode: TunnelMode = tunnelView.mode;
  const tunnelAssignedUrl = status?.tunnel?.publicUrl || status?.tunnel?.url || "";
  const tailscaleApprovalUrl = tunnelView.tailscaleApprovalUrl;
  const tunnelTone = tunnelView.tone;
  const tunnelShortLabel = tunnelView.shortLabel;

  const pairingOpenUntil = status?.security?.openUntil ?? null;
  const selectedModeLabel =
    TUNNEL_OPTIONS.find((o) => o.value === currentTunnelMode)?.label ?? "";
  const showTunnelStatus =
    currentTunnelMode !== "none" &&
    (tunnelTone !== "success" ||
      (Boolean(tunnelShortLabel) && tunnelShortLabel !== selectedModeLabel));

  const headMetaContent = !locked ? (
    <StatusIndicator
      tone="warning"
      label={pairingOpenUntil ? "配对开放中" : "首次配对开放"}
    />
  ) : null;

  const headActionsContent = locked ? (
    <Button variant="primary" onClick={() => void handlePairing(true)}>
      开启配对
    </Button>
  ) : (
    <Button variant="tonal" onClick={() => void handlePairing(false)}>
      锁定配对
    </Button>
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
          meta={
            <>
              {tabSwitcher}
              {headMetaContent}
            </>
          }
          actions={headActionsContent}
        />
      )}

      {status?.oauthRecoveryWarning && (
        <div className="st-banner" role="alert">
          <StatusIndicator tone="warning" label="OAuth 存储异常已降级保护" />
          <span className="nx-muted">{status.oauthRecoveryWarning}</span>
        </div>
      )}

      {/* 统一端点、隧道与令牌键值卡 */}
      <Card>
        <CardHead title="Gemini 接入" />
        <KvList>
          <KvRow
            label="MCP 地址"
            actions={
              activeMcpUrl ? <CopyButton size="xs" text={activeMcpUrl} label="复制" /> : undefined
            }
          >
            {activeMcpUrl ? (
              <CodeTag title={activeMcpUrl}>{activeMcpUrl}</CodeTag>
            ) : (
              <span className="nx-muted">未就绪</span>
            )}
          </KvRow>

          {!hideHostTunnel && (
            <KvRow
              label={
                <>
                  <span>公网隧道</span>
                  <InfoTip
                    label="公网隧道"
                    items={[
                      {
                        label: "外部中转",
                        desc: "复用自建 SSH 隧道或反代入口，需转发 /mcp、/.well-known/、/oauth/ 与 /media/，填好公网 URL 后可点「探测」验活",
                      },
                      {
                        label: "临时隧道",
                        desc: "Cloudflare Quick Tunnel 随机公网域名，免配置即开即用，重启后地址会变化",
                      },
                      {
                        label: "Tailscale",
                        desc: "通过 Tailscale Funnel 暴露到固定 tailnet 域名",
                      },
                      {
                        label: "命名隧道",
                        desc: "绑定 Cloudflare Named Tunnel 自定义固定域名",
                      },
                    ]}
                  />
                </>
              }
              actions={
                <div className="nx-row" style={{ gap: 6 }}>
                  {currentTunnelMode === "tailscale" && (
                    <Button
                      size="xs"
                      variant="ghost"
                      disabled={tunnelBusy}
                      onClick={() =>
                        void handleTunnelAction({ action: "detect-tailscale" }, "Tailscale 探测完成")
                      }
                    >
                      探测 Tailscale
                    </Button>
                  )}
                  {currentTunnelMode !== "none" && (
                    <Button
                      size="xs"
                      variant="ghost"
                      disabled={tunnelBusy}
                      onClick={() => void handleTunnelAction({ action: "probe" }, "链路探测完成")}
                    >
                      <IconRefresh size={13} className={tunnelBusy ? "is-spinning" : ""} />
                      探测
                    </Button>
                  )}
                  {tunnelView.canToggle && !tailscaleApprovalUrl && (
                    <Button
                      size="xs"
                      variant={tunnelView.running ? "danger" : "primary"}
                      disabled={tunnelBusy}
                      onClick={() =>
                        void handleTunnelAction(
                          { action: tunnelView.nextAction },
                          tunnelView.running ? "已停止公网隧道" : "已启动公网隧道"
                        )
                      }
                    >
                      {tunnelBusy ? "处理中…" : tunnelView.toggleLabel}
                    </Button>
                  )}
                </div>
              }
            >
              <Segmented
                size="sm"
                disabled={tunnelBusy}
                value={currentTunnelMode}
                options={TUNNEL_OPTIONS}
                onChange={(mode) => {
                  const labels: Record<TunnelMode, string> = {
                    none: "已关闭公网隧道",
                    external: "已切换外部中转隧道",
                    quick: "已切换临时隧道",
                    tailscale: "已切换 Tailscale",
                    named: "已切换命名隧道",
                  };
                  void handleTunnelAction({ action: "mode", mode }, labels[mode]);
                }}
              />
              {showTunnelStatus && (
                <StatusIndicator tone={tunnelTone} label={tunnelShortLabel} />
              )}
              {currentTunnelMode === "tailscale" && tailscaleApprovalUrl && (
                <>
                  <Button
                    size="xs"
                    variant="primary"
                    onClick={() => {
                      void openExternalUrl(tailscaleApprovalUrl).then((ok) => {
                        if (!ok) toast("无法打开系统浏览器，请手动访问授权链接", "error");
                      });
                    }}
                  >
                    启用 Funnel 授权
                  </Button>
                  <Button
                    size="xs"
                    disabled={tunnelBusy}
                    onClick={() =>
                      void handleTunnelAction({ action: "start" }, "已重新检测并启用 Tailscale Funnel")
                    }
                  >
                    重新启用
                  </Button>
                </>
              )}
              {currentTunnelMode !== "none" &&
                tunnelAssignedUrl &&
                !tailscaleApprovalUrl &&
                !activeMcpUrl.startsWith(tunnelAssignedUrl.replace(/\/+$/, "")) &&
                tunnelAssignedUrl.replace(/\/+$/, "") !== savedPublicUrl.replace(/\/+$/, "") && (
                  <CodeTag
                    title={`${tunnelAssignedUrl}（点击复制）`}
                    onClick={() => {
                      void navigator.clipboard?.writeText(tunnelAssignedUrl);
                      toast("已复制隧道分配地址", "success");
                    }}
                  >
                    {tunnelAssignedUrl}
                  </CodeTag>
                )}
              {tunnelTone !== "success" && status?.tunnel?.detail && (
                <span className="nx-muted">{status.tunnel.detail}</span>
              )}
              {currentTunnelMode === "named" &&
                status?.tunnel?.ingressHint &&
                savedPublicUrl && (
                  <>
                    <span className="nx-muted">{status.tunnel.ingressHint}</span>
                    {Boolean(status && !status.remoteAdminMode) && (
                      <Button
                        size="xs"
                        variant="primary"
                        disabled={tunnelBusy}
                        onClick={() => setConfirmNamedRoute(true)}
                      >
                        写入配置并配 DNS
                      </Button>
                    )}
                  </>
                )}
            </KvRow>
          )}

          {!hideHostTunnel && (
            <KvRow
              label={
                <>
                  <span>公网 URL</span>
                  <InfoTip
                    label="公网 URL"
                    summary="对外生成 MCP 地址、OAuth 回调与临时媒体链的公网基址，外部中转或命名隧道模式下必填，留空则沿用本机或隧道自动分配的地址"
                  />
                </>
              }
              actions={
                urlDirty ? (
                  <Button
                    size="xs"
                    variant="primary"
                    disabled={savingUrl}
                    onClick={() => void handleSavePublicUrl(publicUrlInput)}
                  >
                    {savingUrl ? "保存中…" : "保存"}
                  </Button>
                ) : savedPublicUrl ? (
                  <Button
                    size="xs"
                    variant="ghost"
                    disabled={savingUrl}
                    onClick={() => void handleSavePublicUrl("")}
                  >
                    清空
                  </Button>
                ) : undefined
              }
            >
              <TextInput
                size="sm"
                mono
                className="st-url-input"
                value={publicUrlInput}
                onChange={setPublicUrlInput}
                placeholder="mcp.yourdomain.com"
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !e.nativeEvent.isComposing && urlDirty) {
                    e.preventDefault();
                    void handleSavePublicUrl(publicUrlInput);
                  }
                }}
              />
            </KvRow>
          )}

          {!isPureRelay && (
            <KvRow
              label="MCP 令牌"
              actions={
                hideMcpToken ? undefined : (
                  <>
                    <Button size="xs" variant="ghost" onClick={() => setShowToken(!showToken)}>
                      {showToken ? <IconEyeOff size={14} /> : <IconEye size={14} />}
                      {showToken ? "隐藏" : "显示"}
                    </Button>
                    <CopyButton size="xs" text={creds?.token ?? ""} label="复制" />
                  </>
                )
              }
            >
              {hideMcpToken ? (
                <span className="nx-muted">远程模式已隐藏</span>
              ) : (
                <CodeTag>
                  {creds?.token ? (showToken ? creds.token : "••••••••••••••••••••••••") : "加载中…"}
                </CodeTag>
              )}
            </KvRow>
          )}
        </KvList>
      </Card>

      {/* Nexus UI 标准数据表格展示 OAuth 授权客户端 */}
      <TableCard
        barLeft={
          <>
            <strong>OAuth 客户端</strong>
            {classifiedClients.length > 0 && (
              <span className="nx-muted">{classifiedClients.length}</span>
            )}
          </>
        }
        barRight={
          cleanableClients.length > 0 || classifiedClients.length > 1 ? (
            <div className="nx-row" style={{ gap: 6 }}>
              {cleanableClients.length > 0 && (
                <Button
                  size="xs"
                  variant="ghost"
                  disabled={pruningClients}
                  onClick={() => void handlePruneInvalid()}
                >
                  {pruningClients ? "清理中…" : `清理失效 (${cleanableClients.length})`}
                </Button>
              )}
              {classifiedClients.length > 1 && (
                <Button
                  size="xs"
                  variant="ghost"
                  className="nx-btn--hover-danger"
                  onClick={() => setConfirmRevokeAll(true)}
                >
                  全部吊销
                </Button>
              )}
            </div>
          ) : undefined
        }
      >
        {classifiedClients.length === 0 ? (
          <div className="st-table-foot-hint">
            <span>暂无已授权连接器</span>
          </div>
        ) : (
          <div className="st-table-wrap">
            <table className="st-table">
              <thead>
                <tr>
                  <th>客户端</th>
                  <th>状态</th>
                  <th>最近活跃</th>
                  <th>ID</th>
                  <th className="is-right" aria-label="操作" />
                </tr>
              </thead>
              <tbody>
                {classifiedClients.map((item) => {
                  const c = item.raw;
                  const isInvalid = item.state === "failed" || item.state === "expired";
                  return (
                    <tr key={c.clientId} className={isInvalid ? "is-muted" : ""}>
                      <td>
                        <span className="nx-strong">{c.clientName || "MCP 客户端"}</span>
                      </td>
                      <td>
                        <Badge tone={item.badgeTone}>{item.badgeLabel}</Badge>
                      </td>
                      <td>
                        <span className="nx-muted" title={item.tooltipText}>
                          {item.detailText}
                        </span>
                      </td>
                      <td>
                        <CodeTag title={c.clientId}>{shortClientId(c.clientId)}</CodeTag>
                      </td>
                      <td className="is-right">
                        <Button
                          size="xs"
                          variant="ghost"
                          className="nx-btn--hover-danger"
                          onClick={() => {
                            if (item.state === "in_use") {
                              setConfirmActiveRevoke(item);
                            } else {
                              void handleRevokeOne(c.clientId);
                            }
                          }}
                        >
                          {isInvalid ? "清理" : "吊销"}
                        </Button>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </TableCard>

      <ConfirmDialog
        open={confirmNamedRoute}
        title="一键配置命名隧道域名"
        message={`将自动备份并更新 ${status?.tunnel?.process?.configPath || "~/.cloudflared/config.yml"}（把 ${savedPublicUrl} 转发到本机端口 ${status?.service?.port ?? ""}），尝试运行 cloudflared tunnel route dns 添加 DNS CNAME，并重启命名隧道（同隧道下其他在线域名会短时重连）。是否继续？`}
        confirmLabel="确认写入并重启"
        onConfirm={() => {
          setConfirmNamedRoute(false);
          void handleTunnelAction(
            { action: "configure-named-route", publicUrl: savedPublicUrl },
            "已配置命名隧道域名"
          );
        }}
        onCancel={() => setConfirmNamedRoute(false)}
      />

      <ConfirmDialog
        open={confirmRevokeAll}
        title="吊销全部 OAuth 客户端"
        message="确认吊销所有客户端的访问凭证？当前活跃会话也将立即断开，需重新配对接入。"
        confirmLabel="确认吊销"
        danger
        onConfirm={() => void handleRevokeAll()}
        onCancel={() => setConfirmRevokeAll(false)}
      />

      <ConfirmDialog
        open={Boolean(confirmActiveRevoke)}
        title="吊销正在使用的客户端"
        message={
          confirmActiveRevoke
            ? `客户端「${confirmActiveRevoke.raw.clientName || confirmActiveRevoke.raw.clientId}」正在活跃通信中（${confirmActiveRevoke.detailText}）。吊销后当前 AI 会话将立即断开，确定继续吗？`
            : ""
        }
        confirmLabel="仍要吊销"
        danger
        onConfirm={() => {
          if (confirmActiveRevoke) {
            void handleRevokeOne(confirmActiveRevoke.raw.clientId);
          }
        }}
        onCancel={() => setConfirmActiveRevoke(null)}
      />
    </div>
  );
}
