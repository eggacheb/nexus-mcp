import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { apiDelete, apiGet, apiPost, parseTimestampMs } from "../lib/api";
import { openExternalUrl } from "../lib/tauriDesktop";
import type {
  CredentialsPayload,
  OAuthClientItem,
  StatusPayload,
} from "../lib/api";
import {
  IconCheck,
  IconCopy,
  IconExternalLink,
  IconRefresh,
} from "../components/Icons";
import {
  Badge,
  Button,
  Card,
  CardHead,
  CodeTag,
  ConfirmDialog,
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

const GEMINI_WEB_URL = "https:" + "//gemini.google.com";

function formatRemainingMmSs(untilMs: number | null, nowMs: number): string | null {
  if (!untilMs || untilMs <= nowMs) return null;
  const sec = Math.max(0, Math.ceil((untilMs - nowMs) / 1000));
  const m = Math.floor(sec / 60);
  const s = sec % 60;
  return `${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
}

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
  onRefresh: (patched?: StatusPayload) => void | Promise<unknown>;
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
  const [savingUrl, setSavingUrl] = useState(false);
  const [tunnelBusy, setTunnelBusy] = useState(false);
  const [optimisticMode, setOptimisticMode] = useState<TunnelMode | null>(null);
  const modeReqSeqRef = useRef(0);
  const [pairingBusy, setPairingBusy] = useState(false);
  const [copiedJustNow, setCopiedJustNow] = useState(false);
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

  const pairingOpenUntil = status?.security?.openUntil ?? null;
  const locked = status?.security?.locked ?? true;

  useEffect(() => {
    if (!active || locked || !pairingOpenUntil) return;
    const timer = window.setInterval(() => {
      setNowMs(Date.now());
    }, 1000);
    return () => window.clearInterval(timer);
  }, [active, locked, pairingOpenUntil]);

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

  const activeClientCount = useMemo(
    () =>
      classifiedClients.filter((c) => c.state === "in_use" || c.state === "idle").length,
    [classifiedClients]
  );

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
          toast("清理失效记录失败", "error");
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
      toast(nextUrl ? "公网 URL 已保存" : "已清空公网 URL", "success");
      await load(true);
      onRefresh();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setSavingUrl(false);
    }
  };

  const handlePairing = async (open: boolean) => {
    setPairingBusy(true);
    try {
      await apiPost(open ? "/api/pairing/open" : "/api/pairing/lock");
      toast(open ? "配对窗口已开启（5 分钟）" : "配对已锁定", "success");
      await onRefresh();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setPairingBusy(false);
    }
  };

  const handleCopyEndpoint = async () => {
    if (!activeMcpUrl) return;
    try {
      await navigator.clipboard.writeText(activeMcpUrl);
      setCopiedJustNow(true);
      window.setTimeout(() => setCopiedJustNow(false), 1800);
      toast("已复制地址", "success");
    } catch {
      toast("复制失败", "error");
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

  const handleSwitchTunnelMode = async (mode: TunnelMode) => {
    const seq = ++modeReqSeqRef.current;
    setOptimisticMode(mode);
    const labels: Record<TunnelMode, string> = {
      none: "已关闭公网隧道",
      external: "已切换至外部中转",
      quick: "已切换至临时隧道",
      tailscale: "已切换至 Tailscale",
      named: "已切换至命名隧道",
    };
    try {
      const res = await apiPost<StatusPayload>("/api/tunnel", { action: "mode", mode });
      if (seq !== modeReqSeqRef.current) return;
      if (res && typeof res === "object" && "tunnel" in res) {
        await onRefresh(res);
      } else {
        await onRefresh();
      }
      if (seq !== modeReqSeqRef.current) return;
      setOptimisticMode(null);
      toast(labels[mode], "success");
      void load(true);
    } catch (err) {
      if (seq !== modeReqSeqRef.current) return;
      setOptimisticMode(null);
      toast((err as Error).message, "error");
    }
  };

  const handleTunnelAction = async (body: Record<string, unknown>, msg: string) => {
    setTunnelBusy(true);
    try {
      const res = await apiPost<
        Partial<StatusPayload> & {
          status?: StatusPayload;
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
        }
      >("/api/tunnel", body);
      const patchedStatus: StatusPayload | undefined =
        res?.status && typeof res.status === "object" && "tunnel" in res.status
          ? res.status
          : res && typeof res === "object" && "tunnel" in res && "service" in res
            ? (res as StatusPayload)
            : undefined;
      if (patchedStatus) {
        await onRefresh(patchedStatus);
      }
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
          toast("未检测到 Tailscale", "info");
        } else if (!ts.loggedIn) {
          toast("Tailscale 尚未登录", "info");
        } else if (ts.funnelActive) {
          toast(
            `Tailscale Funnel 已就绪${ts.url ? `：${ts.url}` : ts.dnsName ? `（${ts.dnsName}）` : ""}`,
            "success"
          );
        } else {
          toast("Tailscale 已登录，Funnel 尚未启用", "info");
        }
      } else if (body.action === "configure-named-route" && res?.route) {
        toast(
          res.route.dnsNote || `已写入 ${res.route.hostname || "域名"} 规则并重启隧道`,
          res.route.dnsRouted ? "success" : "info"
        );
      } else {
        toast(msg, "success");
      }
      if (!patchedStatus) {
        await onRefresh();
      }
      void load(true);
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setTunnelBusy(false);
    }
  };

  const isTenantSpace = Boolean(status?.tenantSlug);
  const isPureRelay = Boolean(status?.localExecutorDisabled);
  const hideHostTunnel = isTenantSpace || isPureRelay;
  const activeMcpUrl = creds?.publicUrl || creds?.url || "";
  const savedPublicUrl = (status?.publicUrl ?? "").trim();
  const urlDirty = publicUrlInput.trim() !== savedPublicUrl;

  const tunnelView = deriveTunnelView(status);
  const currentTunnelMode: TunnelMode = tunnelView.mode;
  const displayTunnelMode: TunnelMode = optimisticMode ?? currentTunnelMode;
  const isModeTransitioning =
    optimisticMode !== null && optimisticMode !== currentTunnelMode;
  const tunnelAssignedUrl = status?.tunnel?.publicUrl || status?.tunnel?.url || "";
  const tailscaleApprovalUrl = tunnelView.tailscaleApprovalUrl;
  const tunnelTone = tunnelView.tone;
  const tunnelShortLabel = tunnelView.shortLabel;
  const isLocalOnlyEndpoint =
    !hideHostTunnel &&
    (!activeMcpUrl ||
      /^https?:\/\/(127\.0\.0\.1|localhost)(:|\/|$)/i.test(activeMcpUrl));

  useEffect(() => {
    if (!active || hideHostTunnel || isModeTransitioning || tunnelView.state !== "connecting") {
      return;
    }
    const timer = window.setInterval(() => {
      void onRefresh();
      void load(true);
    }, 1500);
    return () => window.clearInterval(timer);
  }, [active, hideHostTunnel, isModeTransitioning, tunnelView.state, onRefresh, load]);

  const selectedModeLabel =
    TUNNEL_OPTIONS.find((o) => o.value === currentTunnelMode)?.label ?? "";
  const showTunnelStatus =
    !isModeTransitioning &&
    currentTunnelMode !== "none" &&
    (tunnelTone !== "success" ||
      (Boolean(tunnelShortLabel) && tunnelShortLabel !== selectedModeLabel));

  const pairingOpenUntilMs = parseTimestampMs(pairingOpenUntil);
  const remainingText = !locked ? formatRemainingMmSs(pairingOpenUntilMs, nowMs) : null;
  const useExternalHead = headMetaSlot !== undefined || headActionsSlot !== undefined;

  return (
    <div
      className={useExternalHead ? "st-stage-body" : "st-page-container"}
      style={!useExternalHead && !active ? { display: "none" } : undefined}
    >
      {!useExternalHead && <PageHead meta={tabSwitcher} />}

      {status?.oauthRecoveryWarning && (
        <div className="st-banner" role="alert">
          <StatusIndicator tone="warning" label="OAuth 存储异常" />
          <span className="nx-muted">{status.oauthRecoveryWarning}</span>
        </div>
      )}

      {/* 1. AI 接入卡片（本地模式在同一卡片内收敛公网隧道） */}
      <Card>
        <CardHead
          title={
            <span className="nx-row" style={{ gap: 6 }}>
              <span>AI 接入</span>
              <InfoTip
                label="接入步骤"
                items={[
                  { label: "1. 复制地址", desc: "复制下方 MCP 地址" },
                  { label: "2. 开启配对", desc: "点击开启配对临时开放 5 分钟授权窗口" },
                  { label: "3. 粘贴授权", desc: "在 Gemini 添加自定义 MCP 并在授权页点击批准" },
                ]}
              />
            </span>
          }
          trailing={
            <div className="nx-row" style={{ gap: 10 }}>
              {!locked ? (
                <StatusIndicator
                  tone="warning"
                  label={remainingText ? `配对中 · ${remainingText}` : "配对中"}
                />
              ) : activeClientCount > 0 ? (
                <StatusIndicator tone="success" label={`已连 ${activeClientCount}`} />
              ) : null}
              <Button
                size="xs"
                variant="ghost"
                onClick={() => {
                  void openExternalUrl(GEMINI_WEB_URL).then((ok) => {
                    if (!ok) toast("未能打开浏览器", "error");
                  });
                }}
              >
                Gemini
                <IconExternalLink size={12} />
              </Button>
            </div>
          }
        />

        <div className="ac-bar-wrap">
          <div className="ac-endpoint-bar">
            <div className="ac-endpoint-bar__left">
              <span className="ac-endpoint-url" title={activeMcpUrl}>
                {activeMcpUrl || "等待就绪…"}
              </span>
              {isLocalOnlyEndpoint && <Badge tone="warning">仅本机</Badge>}
            </div>

            <div className="ac-endpoint-actions">
              <Button
                size="sm"
                variant="standard"
                disabled={!activeMcpUrl}
                onClick={() => void handleCopyEndpoint()}
              >
                {copiedJustNow ? <IconCheck size={14} /> : <IconCopy size={14} />}
                {copiedJustNow ? "已复制" : "复制"}
              </Button>
              {locked ? (
                <Button
                  size="sm"
                  variant="primary"
                  disabled={pairingBusy}
                  onClick={() => void handlePairing(true)}
                >
                  {pairingBusy ? "开启中…" : "开启配对"}
                </Button>
              ) : (
                <Button
                  size="sm"
                  variant="tonal"
                  disabled={pairingBusy}
                  onClick={() => void handlePairing(false)}
                >
                  {pairingBusy ? "锁定中…" : "锁定"}
                </Button>
              )}
            </div>
          </div>
        </div>

        {!hideHostTunnel && (
          <KvList className="ac-local-kv">
            <KvRow
              label={
                <>
                  <span>公网隧道</span>
                  <InfoTip
                    label="公网隧道"
                    items={[
                      {
                        label: "外部中转",
                        desc: "复用自建 SSH 隧道或反代入口，填好公网 URL 后可点探测验活",
                      },
                      {
                        label: "临时隧道",
                        desc: "Cloudflare Quick Tunnel 随机公网域名，重启后地址会变化",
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
                !isModeTransitioning ? (
                  <div className="nx-row" style={{ gap: 6 }}>
                    {currentTunnelMode === "tailscale" && (
                      <Button
                        size="xs"
                        variant="ghost"
                        disabled={tunnelBusy}
                        onClick={() =>
                          void handleTunnelAction({ action: "detect-tailscale" }, "探测完成")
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
                        onClick={() => void handleTunnelAction({ action: "probe" }, "探测完成")}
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
                            tunnelView.running ? "已停止隧道" : "已启动隧道"
                          )
                        }
                      >
                        {tunnelBusy ? "处理中…" : tunnelView.toggleLabel}
                      </Button>
                    )}
                  </div>
                ) : undefined
              }
            >
              <Segmented
                size="sm"
                value={displayTunnelMode}
                options={TUNNEL_OPTIONS}
                onChange={(mode) => void handleSwitchTunnelMode(mode)}
              />
              {isModeTransitioning ? (
                <StatusIndicator tone="neutral" label="切换中" />
              ) : (
                <>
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
                            if (!ok) toast("无法打开浏览器", "error");
                          });
                        }}
                      >
                        启用 Funnel
                      </Button>
                      <Button
                        size="xs"
                        disabled={tunnelBusy}
                        onClick={() => void handleTunnelAction({ action: "start" }, "已重新启用")}
                      >
                        重试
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
                          toast("已复制隧道地址", "success");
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
                </>
              )}
            </KvRow>

            <KvRow
              label={
                <>
                  <span>公网 URL</span>
                  <InfoTip
                    label="公网 URL"
                    summary="外部中转或命名隧道模式下填写对外域名，留空则沿用本机或隧道分配地址"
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
          </KvList>
        )}
      </Card>

      {/* 2. 已授权客户端 */}
      <TableCard
        barLeft={
          <>
            <strong>已授权客户端</strong>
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
            <span>暂无已授权客户端</span>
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
        title="配置命名隧道域名"
        message={`将备份并更新 ${status?.tunnel?.process?.configPath || "~/.cloudflared/config.yml"} 并重启命名隧道，确定继续吗？`}
        confirmLabel="确认"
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
        title="吊销全部客户端"
        message="确认吊销所有客户端凭证？活跃会话将立即断开"
        confirmLabel="吊销"
        danger
        onConfirm={() => void handleRevokeAll()}
        onCancel={() => setConfirmRevokeAll(false)}
      />

      <ConfirmDialog
        open={Boolean(confirmActiveRevoke)}
        title="吊销活跃客户端"
        message={
          confirmActiveRevoke
            ? `客户端「${confirmActiveRevoke.raw.clientName || confirmActiveRevoke.raw.clientId}」正在通信中，吊销后当前会话将断开`
            : ""
        }
        confirmLabel="吊销"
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
